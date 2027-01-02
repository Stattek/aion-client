//! What we do for members besides healing: `Kind::Raise`, `Kind::Rebirth`, `Kind::Cleanse`, `Kind::Protect`, and the
//! heals for the whole party kept for when several are low.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_data::{Cleanse, Dispel, SkillTemplate};

use super::{Choice, Kind, SkillBook, SkillTarget, Wound, DISEASE, EMERGENCY_COOLDOWN, PARTY_HEAL_RANGE};

/// `AbnormalState` bits.
const POISON: u64 = 1 << 0;
const BLEED: u64 = 1 << 1;
const ROOT: u64 = 1 << 4;
const SILENCE: u64 = 1 << 8;
const SNARE: u64 = 1 << 17;
/// No physical skills.
const BIND: u64 = 1 << 20;
/// Paralysed, asleep, in fear, confused, stunned, turned to stone or into something: can't do a thing.
const HELPLESS: u64 = 1 << 2 | 1 << 3 | 1 << 9 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 21;

/// What ends by itself sooner isn't worth a cast.
const ENDS_SOON: Duration = Duration::from_secs(2);
/// … and for damage over time, which has done most of it by then.
const BLEEDS_ON: Duration = Duration::from_secs(4);
/// A disease only matters to whoever needs heals: below this HP percent.
const DISEASE_BELOW: u32 = 85;
/// Damage over time: below this HP percent, and with so many percent lost lately.
const BLEEDING_BELOW: u32 = 70;
const BLEEDING_LOSES: u32 = 10;
/// Cleanse is ready again at once and wears an effect down (`Effect.removePower`): so many casts at most.
pub const CLEANSE_CASTS: u32 = 3;
/// A cooldown up to this (100 ms units) counts as ready again at once.
const AT_ONCE: u32 = 10;
/// How far the cleansing around us reaches (`effective_range`).
const PARTY_CLEANSE_RANGE: f32 = 25.0;
/// Bringing someone back takes this percent of our mana (`<mp ratio="true">`), and a little is left.
const RAISE_MANA: u32 = 12;
/// So many dead: all of them at once.
const RAISE_ALL_FROM: usize = 2;
/// A shield, and our own body, for someone below this HP percent …
const SHIELD_BELOW: u32 = 60;
const STAND_IN_BELOW: u32 = 80;
/// … the latter while we have more than this: it takes all of the other's damage.
const STAND_IN_FROM: u32 = 70;
/// Noble Grace (heals give up to half as much again) for so many hurt.
const GRACE_FROM: usize = 2;
/// So many members below half: what is kept for it.
pub const RESCUE_FROM: usize = 3;

/// What a cast is paid with, and what stands in its way.
#[derive(Debug, Clone, Copy)]
pub struct Purse<'a> {
    pub mp: u32,
    pub mp_percent: u32,
    pub dp: u32,
    /// Our own `AbnormalState` bits.
    pub abnormals: u64,
    pub inventory: &'a HashMap<u32, (u32, u64)>,
}

/// What a debuff does to whoever has it, the worst first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ailment {
    /// No heal works.
    Disease,
    /// None of its skills work.
    Silence,
    /// It can't act at all.
    Helpless,
    /// Rooted or slowed down, and it has somewhere to go.
    Slowed,
    /// Losing a lot of HP by it.
    Bleeding,
}

/// Someone with debuffs: we or a member.
#[derive(Debug, Clone)]
pub struct Sufferer {
    pub id: u32,
    pub me: bool,
    /// In our group of six: what goes out around us reaches it.
    pub party: bool,
    pub distance: f32,
    pub hp: u32,
    /// Percent of its HP lost lately.
    pub losing: u32,
    /// Its skills are magical ones.
    pub casts: bool,
    /// It has to get to its target, or away.
    pub moves: bool,
    /// Its debuffs (skill, how long they still run).
    pub on: Vec<(u16, Duration)>,
}

/// A debuff to take off somebody, and with what.
#[derive(Debug, Clone)]
pub struct Relief {
    pub choice: Choice,
    pub whom: u32,
    pub ailment: Ailment,
    pub effect: u16,
}

/// Someone dead to bring back, the first to come back first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Body {
    pub id: u32,
    /// In our group of six.
    pub party: bool,
    pub distance: f32,
    /// Monsters would be on it at once.
    pub among_monsters: bool,
}

/// Someone who could get Hand of Reincarnation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heir {
    pub id: u32,
    pub me: bool,
    pub distance: f32,
    pub tank: bool,
    pub healer: bool,
    /// Has one that lasts a while.
    pub has: bool,
}

/// A member (or we) who may need protection.
#[derive(Debug, Clone)]
pub struct Ward {
    pub id: u32,
    pub me: bool,
    pub distance: f32,
    pub hp: u32,
    /// Something is hitting it.
    pub hit: bool,
    pub healer: bool,
    /// Running from something.
    pub flees: bool,
    /// The skills in effect on it.
    pub on: Vec<u16>,
}

/// The fight the members are in.
#[derive(Debug, Clone, Copy)]
pub struct Plight<'a> {
    /// Our HP percent, and the skills in effect on us.
    pub hp: u32,
    pub on_me: &'a [u16],
    /// A boss or a siege, and it has only begun.
    pub opening: bool,
    /// Members around us.
    pub near: usize,
    /// How many of us here are below 60 %.
    pub hurt: usize,
}

/// What `e` does to `s` that is worth a cast.
fn ailment_of(e: &SkillTemplate, s: &Sufferer, left: Duration) -> Option<Ailment> {
    let has = |bits: u64| e.ailments & bits != 0;
    if left < ENDS_SOON {
        return None;
    }
    if has(u64::from(DISEASE)) && s.hp < DISEASE_BELOW {
        return Some(Ailment::Disease);
    }
    if has(if s.casts { SILENCE } else { BIND }) {
        return Some(Ailment::Silence);
    }
    if has(HELPLESS) {
        return Some(Ailment::Helpless);
    }
    if has(ROOT | SNARE) && s.moves {
        return Some(Ailment::Slowed);
    }
    let drains = has(POISON | BLEED) || e.effects.iter().any(|t| t == "spellatk" || t == "spellatkdrain");
    (drains && left >= BLEEDS_ON && s.hp < BLEEDING_BELOW && s.losing >= BLEEDING_LOSES).then_some(Ailment::Bleeding)
}

/// Whether `c` takes the effect of `e` off, with so many casts (`EffectController.removeEffectByDispelCat`: the category and
/// the level have to fit, and each cast takes its power off what the effect has).
fn takes_off(c: &Cleanse, casts: u32, e: &SkillTemplate) -> bool {
    let (category, level, strength) = e.dispelled_by;
    let fits = match c.what {
        Dispel::Debuff => matches!(category, Dispel::All | Dispel::Physical | Dispel::Mental),
        Dispel::Physical => matches!(category, Dispel::All | Dispel::Physical),
        Dispel::Mental => matches!(category, Dispel::All | Dispel::Mental),
        // (by what they do, whatever takes them off otherwise: all of them at once)
        Dispel::Other => return c.ailments & e.ailments != 0,
        _ => false,
    };
    fits && level <= c.level && strength <= c.power.saturating_mul(casts)
}

fn cleans(t: &SkillTemplate, e: &SkillTemplate) -> bool {
    let casts = if t.cooldown <= AT_ONCE { CLEANSE_CASTS } else { 1 };
    t.cleanses.iter().any(|c| takes_off(c, casts, e))
}

fn for_party(t: &SkillTemplate) -> bool {
    t.first_target == "ME" && t.target_relation == "MYPARTY"
}

/// Whether a cleansing skill gets to `s`. (Healing Spirit is for the spirit: to none of us.)
fn reaches(t: &SkillTemplate, s: &Sufferer) -> bool {
    match t.first_target.as_str() {
        "TARGETORME" => s.distance <= t.range.unwrap_or(25.0),
        "ME" if for_party(t) => s.me || (s.party && s.distance <= PARTY_CLEANSE_RANGE),
        "ME" => s.me,
        _ => false,
    }
}

impl SkillBook {
    /// `can_cast` by what the cast takes alone.
    fn castable(&self, t: &SkillTemplate, m: &Purse) -> bool {
        let now = Instant::now();
        let mana = if t.resurrects { m.mp_percent >= RAISE_MANA } else { t.mp_cost <= m.mp };
        !self.busy()
            && now >= self.unable_until
            && now >= self.quiet_until
            && self.ready(t, now)
            && self.mech_ok(t)
            && self.chain_ok(t, now)
            && self.counter_ok(t, now)
            && t.works_in(m.abnormals)
            && mana
            && t.dp_cost <= m.dp
            && super::has_items(t, m.inventory)
    }

    fn at_one(&self, t: &SkillTemplate, id: u32, me: bool, distance: f32) -> Choice {
        self.choice_of(t, if me { SkillTarget::Me } else { SkillTarget::Player(id) }, distance)
    }

    /// Whether the cleansing skill `skill` works on the effect of `effect`.
    pub fn cleans_off(&self, skill: u16, effect: u16) -> bool {
        self.data.skills.get(skill).zip(self.data.skills.get(effect)).is_some_and(|(t, e)| cleans(t, e))
    }

    /// The worst debuff that we can take off somebody, with the skill that helps the most at once. `left_alone`: who
    /// keeps which effect, after casts in vain.
    pub fn choose_cleanse(&self, m: &Purse, who: &[Sufferer], left_alone: &dyn Fn(u32, u16) -> bool) -> Option<Relief> {
        // (Ripple of Purification is a heal, among the known)
        let heals = self.known().filter(|t| !t.cleanses.is_empty() && for_party(t) && t.dp_cost == 0);
        let tools: Vec<&SkillTemplate> = self.of_kind(Kind::Cleanse).chain(heals).filter(|t| self.castable(t, m)).collect();
        if tools.is_empty() {
            return None;
        }
        let mut ills: Vec<(Ailment, &Sufferer, &SkillTemplate)> = Vec::new();
        for s in who {
            for (id, left) in s.on.iter().filter(|(id, _)| !left_alone(s.id, *id)) {
                let Some(e) = self.data.skills.get(*id) else { continue };
                if let Some(a) = ailment_of(e, s, *left) {
                    ills.push((a, s, e));
                }
            }
        }
        ills.sort_by_key(|(a, s, e)| (*a, s.hp, s.id, e.id));
        ills.iter().find_map(|(ailment, s, e)| {
            // (one around us helps everybody it reaches)
            let helped = |t: &SkillTemplate| if for_party(t) { who.iter().filter(|o| reaches(t, o) && ills.iter().any(|(_, i, e)| i.id == o.id && cleans(t, e))).count() } else { 1 };
            let t = tools
                .iter()
                .copied()
                .filter(|t| reaches(t, s) && cleans(t, e))
                // (a heal with a long cooldown: only for the worst)
                .filter(|t| !t.is_self_heal() || *ailment <= Ailment::Helpless)
                .max_by_key(|t| (!t.is_self_heal(), helped(t), Reverse(t.cooldown), t.id))?;
            let choice = self.at_one(t, s.id, s.me || for_party(t), s.distance);
            Some(Relief { choice, whom: s.id, ailment: *ailment, effect: e.id })
        })
    }

    /// How far our resurrection reaches and how long it takes, whether it is ready or not.
    pub fn raise_reach(&self) -> Option<(f32, Duration)> {
        let one = self.of_kind(Kind::Raise).filter(|t| t.target_relation != "MYPARTY").min_by_key(|t| (t.cast_ms, t.id))?;
        Some((one.range.unwrap_or(15.0), Duration::from_millis(one.cast_ms as u64)))
    }

    /// Whom to bring back, out of `bodies` in the order they are to come back: all of the group at once when two are dead or
    /// one lies among monsters (Resurrection Loci takes them to us), else one that lies in peace.
    pub fn choose_raise(&self, m: &Purse, bodies: &[Body]) -> Option<(Choice, u32)> {
        let ready: Vec<&SkillTemplate> = self.of_kind(Kind::Raise).filter(|t| self.castable(t, m)).collect();
        let in_reach = |t: &SkillTemplate, b: &Body| b.distance <= t.range.unwrap_or(15.0);
        let (all, one): (Vec<&SkillTemplate>, Vec<&SkillTemplate>) = ready.into_iter().partition(|t| t.target_relation == "MYPARTY");
        if let Some(t) = all.first().copied() {
            let ours: Vec<&Body> = bodies.iter().filter(|b| b.party && in_reach(t, b)).collect();
            if ours.len() >= RAISE_ALL_FROM || ours.iter().any(|b| b.among_monsters) {
                let b = ours[0];
                return Some((self.at_one(t, b.id, false, b.distance), b.id));
            }
        }
        let t = one.into_iter().min_by_key(|t| (t.cast_ms, t.id))?;
        let b = bodies.iter().find(|b| !b.among_monsters && in_reach(t, b))?;
        Some((self.at_one(t, b.id, false, b.distance), b.id))
    }

    /// Who gets Hand of Reincarnation (every 10 min, for 30): the tank, the other healers, the rest. We get it with each of them
    /// (`penalty_skill_id`), so it goes to ourselves only when nobody else here lacks it.
    pub fn choose_rebirth(&self, m: &Purse, who: &[Heir]) -> Option<(Choice, u32)> {
        let t = self.of_kind(Kind::Rebirth).find(|t| self.castable(t, m))?;
        let lacks = who.iter().filter(|h| !h.has && (h.me || h.distance <= t.range.unwrap_or(25.0)));
        let h = lacks.min_by(|a, b| (a.me, !a.tank, !a.healer).cmp(&(b.me, !b.tank, !b.healer)).then(a.distance.total_cmp(&b.distance)).then(a.id.cmp(&b.id)))?;
        Some((self.at_one(t, h.id, h.me, h.distance), h.id))
    }

    /// Protection for a member, or for all of us: what keeps the next hits off first.
    pub fn choose_protect(&self, m: &Purse, us: &Plight, who: &[Ward]) -> Option<(Choice, u32)> {
        let mut who: Vec<&Ward> = who.iter().collect();
        who.sort_by_key(|w| (!w.healer, w.hp, w.id));
        let ready: Vec<&SkillTemplate> = self.of_kind(Kind::Protect).filter(|t| self.castable(t, m)).collect();
        let at = |t: &SkillTemplate, wants: &dyn Fn(&Ward) -> bool| {
            let w = who.iter().find(|w| w.distance <= t.range.unwrap_or(25.0) && !w.on.contains(&t.id) && wants(w))?;
            // (never `Me`: these go at whoever is selected, and that may be the enemy)
            Some((self.choice_of(t, SkillTarget::Player(w.id), w.distance), w.id))
        };
        let single = |t: &SkillTemplate| t.first_target == "TARGET";
        let changes = |t: &SkillTemplate, stat: &str| !t.changes.is_empty() && t.changes.iter().all(|(s, by, _)| s == stat && *by > 0);
        let around = |t: &SkillTemplate| (for_party(t) && !us.on_me.contains(&t.id)).then(|| (self.choice_of(t, SkillTarget::Me, 0.0), 0u32));
        // Panoply of Protection
        let shield = || ready.iter().filter(|t| single(t) && t.guard.shield.is_some() && t.protects.is_none()).find_map(|t| at(t, &|w| !w.me && w.hit && w.hp < SHIELD_BELOW));
        // Bodyguard (30 s whatever we do; it only works within 25 m of us)
        let stand_in = || ready.iter().filter(|t| t.protects.is_some() && us.hp > STAND_IN_FROM).find_map(|t| at(t, &|w| !w.me && w.healer && w.hit && w.hp < STAND_IN_BELOW));
        // Noble Grace
        let grace = || ready.iter().filter(|t| us.hurt >= GRACE_FROM && t.effects.iter().any(|e| e == "deboostheal")).find_map(|t| around(t));
        // Prayer of Victory
        let prayer = || ready.iter().filter(|t| us.opening && us.near > 0 && changes(t, "MAXHP")).find_map(|t| around(t));
        // Acceleration Cheer
        let cheer = || ready.iter().filter(|t| single(t) && changes(t, "SPEED")).find_map(|t| at(t, &|w| w.flees));
        shield().or_else(stand_in).or_else(grace).or_else(prayer).or_else(cheer)
    }

    /// A heal for the whole party that is kept for when `RESCUE_FROM` of it (`low`, of those in reach) are below half: what
    /// takes no divine power first (Ripple of Purification), then Acquittal, then Brilliant Protection. One that runs is enough.
    /// Before `choose_heal`, for the same `w`.
    pub fn party_rescue(&self, mp: u32, dp: u32, low: usize, w: &Wound, inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until || low < RESCUE_FROM || !(w.me || (w.same_team && w.distance <= PARTY_HEAL_RANGE)) {
            return None;
        }
        let kept = |t: &SkillTemplate| for_party(t) && t.is_self_heal() && !super::is_group_word(t) && (t.dp_cost > 0 || t.cooldown >= EMERGENCY_COOLDOWN);
        if w.effects.iter().filter_map(|id| self.data.skills.get(*id)).any(|t| t.dp_cost > 0 && kept(t)) {
            return None;
        }
        let t = self
            .known()
            .filter(|t| kept(t) && t.target_status == 0 && self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now))
            .filter(|t| t.mp_cost <= mp && t.dp_cost <= dp && super::has_items(t, inventory))
            .min_by_key(|t| (t.dp_cost, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, w.distance))
    }

    /// Sympathetic Heal, which heals us by as much as `w` (`penalty_skill_id`): when both of us lack that, and nobody is about
    /// to die. (`choose_heal` takes it for its first half alone.)
    pub fn heal_for_two(&self, mp: u32, we_lack: u32, w: &Wound, inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until || w.me || w.urgent {
            return None;
        }
        let lacks = w.max_hp.saturating_sub(w.hp);
        let t = self
            .known()
            .filter(|t| t.is_friend_heal() && t.dp_cost == 0 && t.mp_cost <= mp && w.distance <= t.range.unwrap_or(25.0))
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now) && super::has_items(t, inventory))
            .find(|t| {
                let ours = self.heals_us_too(t);
                ours > 0 && we_lack >= ours && lacks >= t.heal_now
            })?;
        Some(self.choice_of(t, SkillTarget::Friend, w.distance))
    }

    /// The HP a heal for somebody else gives us as well.
    fn heals_us_too(&self, t: &SkillTemplate) -> u32 {
        t.penalty.and_then(|id| self.data.skills.get(id)).filter(|p| p.target_relation != "ENEMY").map_or(0, |p| p.heal_now)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::book;
    use super::super::OffHand;
    use super::*;

    const SEC: Duration = Duration::from_secs(1);
    /// Disease (physical, 20 to take off), Plague (level 2, 50), Silence Arrow (physical, 20), Sleep (mental, 10), Root (any, 10).
    const SICK: u16 = 16557;
    const PLAGUE: u16 = 21130;
    const SILENT: u16 = 1066;
    const ASLEEP: u16 = 1337;
    const ROOTED: u16 = 1328;

    fn means(inventory: &HashMap<u32, (u32, u64)>) -> Purse<'_> {
        Purse { mp: 10_000, mp_percent: 100, dp: 0, abnormals: 0, inventory }
    }

    fn cleric(names: &[&str]) -> Option<SkillBook> {
        book(10, "MACE", OffHand::Shield, names)
    }

    fn sufferer(id: u32, effect: u16) -> Sufferer {
        Sufferer { id, me: false, party: true, distance: 10.0, hp: 60, losing: 0, casts: true, moves: false, on: vec![(effect, SEC * 10)] }
    }

    fn relief(b: &SkillBook, who: &[Sufferer]) -> Option<(String, SkillTarget, u32)> {
        let inv = HashMap::new();
        b.choose_cleanse(&means(&inv), who, &|_, _| false).map(|r| (r.choice.name, r.choice.target, r.whom))
    }

    #[test]
    fn cleanse_takes_the_worst_off_first() {
        let Some(b) = cleric(&["Cleanse"]) else { return };
        let who = [sufferer(1, ASLEEP), sufferer(2, SILENT), sufferer(3, SICK)];
        assert_eq!(relief(&b, &who), Some(("Cleanse".into(), SkillTarget::Player(3), 3)));
        assert_eq!(relief(&b, &who[..2]).unwrap().2, 2);
        assert_eq!(relief(&b, &who[..1]).unwrap().2, 1);
        // a disease on someone well, a silence on someone who casts nothing, a root on someone who stands
        assert_eq!(relief(&b, &[Sufferer { hp: 95, ..sufferer(3, SICK) }]), None);
        assert_eq!(relief(&b, &[Sufferer { casts: false, ..sufferer(2, SILENT) }]), None);
        assert_eq!(relief(&b, &[sufferer(4, ROOTED)]), None);
        assert!(relief(&b, &[Sufferer { moves: true, ..sufferer(4, ROOTED) }]).is_some());
        // it ends by itself, it is out of reach, its level is too high
        assert_eq!(relief(&b, &[Sufferer { on: vec![(SICK, SEC)], ..sufferer(3, SICK) }]), None);
        assert_eq!(relief(&b, &[Sufferer { distance: 26.0, ..sufferer(3, SICK) }]), None);
        assert_eq!(relief(&b, &[sufferer(3, PLAGUE)]), None);
        // ours, and left alone after casts in vain
        assert_eq!(relief(&b, &[Sufferer { me: true, distance: 0.0, ..sufferer(1, SICK) }]).unwrap().1, SkillTarget::Me);
        let inv = HashMap::new();
        assert!(b.choose_cleanse(&means(&inv), &who[2..], &|id, effect| (id, effect) == (3, SICK)).is_none());
        // no magic while we are silenced ourselves
        assert!(b.choose_cleanse(&Purse { abnormals: SILENCE, ..means(&inv) }, &who, &|_, _| false).is_none());
    }

    #[test]
    fn power_wears_an_effect_down() {
        let Some(b) = cleric(&["Cleanse"]) else { return };
        let data = &b.data.skills;
        let sick = data.get(SICK).unwrap();
        assert_eq!(sick.dispelled_by, (Dispel::Physical, 1, 20));
        let c = |power| Cleanse { what: Dispel::Debuff, ailments: 0, level: 1, power, count: 100 };
        assert!(takes_off(&c(10), 2, sick) && !takes_off(&c(10), 1, sick));
        assert!(!takes_off(&Cleanse { what: Dispel::Mental, ..c(30) }, 3, sick));
    }

    #[test]
    fn all_around_us_at_once() {
        let Some(b) = cleric(&["Cleanse", "Splendor of Purification"]) else { return };
        let two = [sufferer(1, SICK), sufferer(2, ASLEEP)];
        assert_eq!(relief(&b, &two).unwrap().0, "Splendor of Purification");
        assert_eq!(relief(&b, &two[..1]).unwrap().0, "Cleanse");
        // (not in our group of six)
        let other = [sufferer(1, SICK), Sufferer { party: false, ..sufferer(2, ASLEEP) }];
        assert_eq!(relief(&b, &other).unwrap().0, "Cleanse");
        let b = book(16, "HARP", OffHand::Empty, &["Purging Paean"]).unwrap();
        assert_eq!(relief(&b, &two).unwrap(), ("Purging Paean".into(), SkillTarget::Me, 1));
    }

    #[test]
    fn what_each_class_cleans() {
        // the Songweaver: physical ones only
        let Some(b) = book(16, "HARP", OffHand::Empty, &["Purifying Paean"]) else { return };
        assert!(relief(&b, &[sufferer(1, SICK)]).is_some() && relief(&b, &[sufferer(1, ASLEEP)]).is_none());
        // the Chanter: itself
        let b = book(11, "STAFF", OffHand::Empty, &["Energy Discharge"]).unwrap();
        assert!(relief(&b, &[sufferer(1, SICK)]).is_none() && relief(&b, &[Sufferer { me: true, ..sufferer(1, SICK) }]).is_some());
        // the Aethertech: its own roots and snares
        let b = book(13, "KEYBLADE", OffHand::Empty, &["Repair Protocol"]).unwrap();
        let me = |effect| Sufferer { me: true, moves: true, casts: false, ..sufferer(1, effect) };
        assert!(relief(&b, &[me(ROOTED)]).is_some() && relief(&b, &[me(SICK)]).is_none());
        // Ripple of Purification for what Cleanse can't take off
        let b = cleric(&["Cleanse", "Ripple of Purification"]).unwrap();
        assert_eq!(relief(&b, &[sufferer(1, PLAGUE)]).unwrap().0, "Ripple of Purification");
        assert_eq!(relief(&b, &[sufferer(1, SICK)]).unwrap().0, "Cleanse");
    }

    fn body(id: u32, distance: f32) -> Body {
        Body { id, party: true, distance, among_monsters: false }
    }

    #[test]
    fn bringing_back_one_or_all() {
        let Some(b) = cleric(&["Light of Resurrection", "Resurrection Loci"]) else { return };
        let inv = HashMap::new();
        let pick = |b: &SkillBook, bodies: &[Body]| b.choose_raise(&means(&inv), bodies).map(|(c, id)| (c.name, id));
        assert_eq!(pick(&b, &[body(1, 20.0)]), Some(("Light of Resurrection".into(), 1)));
        assert_eq!(pick(&b, &[body(2, 20.0), body(1, 5.0)]), Some(("Resurrection Loci".into(), 2)), "in their order");
        assert_eq!(pick(&b, &[Body { among_monsters: true, ..body(1, 20.0) }]), Some(("Resurrection Loci".into(), 1)));
        // somebody else's dead: one by one, and not among monsters
        let other = Body { party: false, ..body(3, 20.0) };
        assert_eq!(pick(&b, &[other, body(1, 5.0)]), Some(("Light of Resurrection".into(), 3)));
        assert_eq!(pick(&b, &[Body { among_monsters: true, ..other }]), None);
        assert_eq!(pick(&b, &[body(1, 31.0)]), None);
        assert!(b.choose_raise(&Purse { mp_percent: 11, ..means(&inv) }, &[body(1, 5.0)]).is_none(), "a tenth of our mana");
        assert_eq!(b.raise_reach(), Some((25.0, SEC * 6)));
        let b = book(16, "HARP", OffHand::Empty, &["Cherubim Call"]).unwrap();
        assert_eq!(pick(&b, &[body(1, 24.0)]), Some(("Cherubim Call".into(), 1)));
        assert_eq!(b.raise_reach(), Some((25.0, SEC * 3)));
    }

    #[test]
    fn a_hand_for_the_tank_first() {
        let Some(b) = cleric(&["Hand of Reincarnation"]) else { return };
        let inv = HashMap::new();
        let heir = |id, me, tank, healer, has| Heir { id, me, distance: if me { 0.0 } else { 10.0 }, tank, healer, has };
        let pick = |who: &[Heir]| b.choose_rebirth(&means(&inv), who).map(|(c, id)| (c.target, id));
        let (me, tank, bard, mage) = (heir(1, true, false, true, false), heir(2, false, true, false, false), heir(3, false, false, true, false), heir(4, false, false, false, false));
        assert_eq!(pick(&[me, mage, bard, tank]), Some((SkillTarget::Player(2), 2)));
        assert_eq!(pick(&[me, mage, bard, Heir { has: true, ..tank }]), Some((SkillTarget::Player(3), 3)));
        assert_eq!(pick(&[me, Heir { has: true, ..tank }]), Some((SkillTarget::Me, 1)));
        assert_eq!(pick(&[Heir { has: true, ..me }]), None);
        assert_eq!(pick(&[me, Heir { distance: 30.0, ..tank }]), Some((SkillTarget::Me, 1)));
    }

    #[test]
    fn who_is_protected() {
        let inv = HashMap::new();
        let calm = Plight { hp: 100, on_me: &[], opening: false, near: 3, hurt: 0 };
        let ward = |id, hp, healer| Ward { id, me: false, distance: 10.0, hp, hit: true, healer, flees: false, on: Vec::new() };
        let pick = |b: &SkillBook, us: &Plight, who: &[Ward]| b.choose_protect(&means(&inv), us, who).map(|(c, _)| c.target);
        let Some(b) = book(2, "SWORD", OffHand::Shield, &["Panoply of Protection"]) else { return };
        assert_eq!(pick(&b, &calm, &[ward(1, 30, false), ward(2, 50, true)]), Some(SkillTarget::Player(2)), "the healer first");
        assert_eq!(pick(&b, &calm, &[ward(1, 60, true)]), None);
        assert_eq!(pick(&b, &calm, &[Ward { hit: false, ..ward(1, 30, true) }]), None);
        let b = book(2, "SWORD", OffHand::Shield, &["Bodyguard"]).unwrap();
        assert_eq!(pick(&b, &calm, &[ward(1, 30, false), ward(2, 70, true)]), Some(SkillTarget::Player(2)), "only a healer");
        assert_eq!(pick(&b, &Plight { hp: 70, ..calm }, &[ward(2, 70, true)]), None);
        assert_eq!(pick(&b, &calm, &[Ward { distance: 26.0, ..ward(2, 70, true) }]), None);
        let b = book(2, "SWORD", OffHand::Shield, &["Prayer of Victory"]).unwrap();
        assert_eq!(pick(&b, &calm, &[]), None);
        assert_eq!(pick(&b, &Plight { opening: true, ..calm }, &[]), Some(SkillTarget::Me));
        assert_eq!(pick(&b, &Plight { opening: true, near: 0, ..calm }, &[]), None);
        let b = cleric(&["Noble Grace"]).unwrap();
        assert_eq!((pick(&b, &Plight { hurt: 1, ..calm }, &[]), pick(&b, &Plight { hurt: 2, ..calm }, &[])), (None, Some(SkillTarget::Me)));
        let b = book(11, "STAFF", OffHand::Empty, &["Acceleration Cheer"]).unwrap();
        assert_eq!(pick(&b, &calm, &[ward(1, 30, true), Ward { flees: true, ..ward(2, 80, false) }]), Some(SkillTarget::Player(2)));
    }

    fn low(hp: u32) -> Wound<'static> {
        Wound { distance: 10.0, hp, max_hp: 9000, me: false, same_team: true, urgent: false, lands_within: None, effects: &[], team_hurt: 3, alone: false, coming: 0, losing: 0 }
    }

    #[test]
    fn divine_power_when_three_are_low() {
        let Some(b) = cleric(&["Healing Light", "Acquittal", "Brilliant Protection"]) else { return };
        let inv = HashMap::new();
        let pick = |b: &SkillBook, dp, n, w: &Wound| b.party_rescue(10_000, dp, n, w, &inv).map(|c| (c.name, c.target));
        let acquittal = Some(("Acquittal".to_string(), SkillTarget::Me));
        assert_eq!(pick(&b, 4000, 3, &low(3000)), acquittal);
        assert_eq!(pick(&b, 2000, 3, &Wound { urgent: true, ..low(500) }), acquittal, "someone about to die is in reach of it too");
        assert_eq!(pick(&b, 4000, 2, &low(3000)), None);
        assert_eq!(pick(&b, 1999, 3, &low(3000)), None);
        assert_eq!(pick(&b, 4000, 3, &Wound { distance: 22.0, ..low(3000) }), None);
        assert_eq!(pick(&b, 4000, 3, &Wound { same_team: false, ..low(3000) }), None);
        let running = [b.known().find(|t| t.name == "Acquittal").unwrap().id];
        assert_eq!(pick(&b, 4000, 3, &Wound { effects: &running, ..low(3000) }), None, "one at a time");
        let b = cleric(&["Brilliant Protection"]).unwrap();
        assert_eq!(pick(&b, 4000, 3, &low(3000)).unwrap().0, "Brilliant Protection");
        let b = cleric(&["Ripple of Purification", "Acquittal"]).unwrap();
        assert_eq!(pick(&b, 4000, 3, &low(3000)).unwrap().0, "Ripple of Purification", "without divine power first");
    }

    #[test]
    fn sympathetic_heal_is_for_two() {
        let Some(b) = cleric(&["Healing Light", "Sympathetic Heal"]) else { return };
        let inv = HashMap::new();
        let pick = |we_lack, w: &Wound| b.heal_for_two(10_000, we_lack, w, &inv).map(|c| (c.name, c.target));
        assert_eq!(pick(5000, &low(3000)), Some(("Sympathetic Heal".to_string(), SkillTarget::Friend)));
        assert_eq!(pick(100, &low(3000)), None, "we are well");
        assert_eq!(pick(5000, &low(8900)), None);
        assert_eq!(pick(5000, &Wound { urgent: true, ..low(3000) }), None);
    }
}
