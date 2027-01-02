//! When a buff or an attack is worth its cast, where "it is ready" isn't enough (TODO 85): a heal only when hurt, wings only
//! in the air, a rune burst only on runes, and divine power saved for the big skills.

use std::time::{Duration, Instant};

use aion_data::{Dispel, SkillTemplate};

use super::{Context, SkillBook};

/// `AbnormalState` bits.
const ROOT: u64 = 1 << 4;
const SNARE: u64 = 1 << 17;
const FEAR: u64 = 1 << 9;

/// All the divine power there is.
const DP_FULL: u32 = 4000;
/// A big skill (4,000) ready again within this is saved for.
const SAVE_DP_FOR: Duration = Duration::from_secs(5 * 60);
/// A rune burst does 1.5 times its damage on five runes, as much as it says on three, a fifth on one, a tenth on none.
const RUNES_BEST: u8 = 5;
const RUNES_ENOUGH: u8 = 3;
/// Below this HP percent the target won't live until more runes are on it.
const NEARLY_DEAD: u32 = 30;
/// Feeding on our debuffs (Ignite Aether) needs so many: none gives no damage at all.
const FEEDS_ON: usize = 2;
/// An area skill for 4,000 divine power outside tough fights: for so many.
const CROWD: usize = 3;

/// What a buff waits for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum When {
    /// Our HP percent is below this.
    Hurt(u32),
    /// The same, and something is hitting us.
    Pressed(u32),
    /// Pressed, with no group that counts on us.
    PressedAlone(u32),
    /// Something is hitting us.
    Hit,
    /// Our mana percent is below this.
    LowMana(u32),
    /// Enemy players.
    Players,
    Flying,
    /// Rooted or slowed down (or in the air).
    Snared,
    /// Elites, bosses, players.
    Tough,
    /// No fight.
    Calm,
    /// One enemy, and most of our HP left: it costs us defence.
    Duel,
    /// The target is this near (it takes some of our reach).
    Near(f32),
}

fn when(t: &SkillTemplate) -> Option<When> {
    use When::*;
    let by_group = match t.group.as_str() {
        // Wall of Steel, Immortal Shroud, Iron Skin, Empyrean Providence, Boon of Iron-Clad, Repulsion Field, Eternal Denial, Empyrean Shield
        "FI_PARRYFOCUS" | "PR_INVINSIBLEWALL" => Some(Pressed(60)),
        "KN_IRONBODY" | "KN_INVINSIBLEPROTECT" | "WI_PHYSICALWALL" | "WI_STONEBARRIER" | "KN_HIBERNATION" | "KN_AVATAADVENT" => Some(Pressed(40)),
        // Impervious Veil: no heals for 30 s
        "PR_INVINSIBLEVEILL" => Some(PressedAlone(30)),
        // Blessed Shield
        "PR_BLESSEDSHIELD" => Some(Hit),
        // Berserking, Reroute Power
        "FI_BERSERKSTANCE" | "KN_TURNAGGRESSIVE" => Some(Duel),
        // Spend Success, Sage's Wisdom, Daevic Fury, Break Away
        "GU_MAGICALSTRENGTH" | "PR_SAGESWISDOM" | "FI_RAMPAGEMODE" | "AS_RUNNERSSTANCE" => Some(Tough),
        // Strengthen Wings, Earthen Call
        "FI_ENERGYWING" | "EL_EARTHGUARDIANCE" => Some(Snared),
        // Nature's Favor: a 2 s cast for 5 min of recovering faster
        "GU_MAGICALBREATHING" => Some(Calm),
        // Bestial Fury: 10 m less reach
        "RA_STIGMA_TIGEREYE" => Some(Near(10.0)),
        // Salvation (and it heals), Mvt. 4: Winter, Refresh Spirit
        "BA_SANCTUARY" | "KN_PROTECTPROUD" => Some(Hurt(75)),
        _ => None,
    };
    if by_group.is_some() {
        return by_group;
    }
    if t.reveals {
        return Some(Players);
    }
    let for_wings = |(stat, ..): &(String, i32, bool)| matches!(stat.as_str(), "FLY_SPEED" | "REGEN_FP");
    if (t.flight_time > 0 || t.effects.iter().any(|e| e == "invulnerablewing") || !t.changes.is_empty()) && t.changes.iter().all(for_wings) {
        return Some(Flying);
    }
    if t.heal_now > 0 || t.heal_percent > 0 {
        return Some(Hurt(60));
    }
    // (Penance, and nothing besides: Magic Assist gives a stat too)
    if t.mana_now > 0 && t.changes.is_empty() && !t.guard.any() {
        return Some(LowMana(70));
    }
    None
}

impl SkillBook {
    /// Whether a buff of ours serves a purpose now. `candidates`: what else could go out.
    pub(super) fn serves(&self, t: &SkillTemplate, ctx: &Context, candidates: &[&SkillTemplate]) -> bool {
        let scene = &ctx.scene;
        let wanted = super::is_group_word(t)
            || match when(t) {
                None => t.dp_cost < DP_FULL || ctx.tough || scene.pvp,
                Some(When::Hurt(below)) => ctx.hp_percent < below,
                Some(When::Pressed(below)) => ctx.hit_lately && ctx.hp_percent < below,
                Some(When::PressedAlone(below)) => ctx.hit_lately && ctx.hp_percent < below && ctx.party.members == 0,
                Some(When::Hit) => ctx.hit_lately,
                Some(When::LowMana(below)) => scene.mp_percent < below,
                Some(When::Players) => scene.pvp,
                Some(When::Flying) => scene.flying,
                Some(When::Snared) => scene.flying || ctx.abnormals & (ROOT | SNARE) != 0,
                Some(When::Tough) => ctx.tough,
                Some(When::Calm) => !ctx.in_fight,
                Some(When::Duel) => ctx.hp_percent >= 60 && ctx.others.is_empty(),
                Some(When::Near(reach)) => ctx.target_distance.is_some_and(|d| d <= reach),
            };
        wanted && self.dp_to_spare(t, ctx) && !self.cuts_a_chain(t, ctx, candidates)
    }

    /// A buff that takes the place of an attack as the next step of a chain (Rage after Ferocious Strike, for Robust
    /// Blow): the attack first, but for a shield that is needed or a buff that opens an attack of its own (a Templar's Slash
    /// Artery comes after Rage).
    fn cuts_a_chain(&self, t: &SkillTemplate, ctx: &Context, candidates: &[&SkillTemplate]) -> bool {
        let Some((c, pre)) = t.chain.as_ref().and_then(|c| Some((c, c.precategory.as_ref()?))) else { return false };
        let shield = t.guard.shield.is_some() && ctx.hit_lately && ctx.hp_percent < 50;
        let now = Instant::now();
        let after = |o: &SkillTemplate, category: &String| o.is_offensive() && o.chain.as_ref().is_some_and(|c| c.precategory.as_ref() == Some(category));
        let opens = self.known().any(|o| after(o, &c.category) && self.ready(o, now) && o.mp_cost <= ctx.mp);
        let in_reach = |o: &SkillTemplate| ctx.target_distance.is_some_and(|d| d <= super::skill_reach(o, ctx.attack_range));
        !shield && !opens && candidates.iter().any(|o| after(o, pre) && in_reach(o))
    }

    /// Whether divine power may go on `t` now: the skills for 2,000 always came first, and those for 4,000 never had
    /// enough. Saved while a big one is ready or soon will be; spent when it is full and the fight isn't worth the big one. In
    /// hard fights what a heal takes (Hand of Healing) stays too.
    pub(super) fn dp_to_spare(&self, t: &SkillTemplate, ctx: &Context) -> bool {
        if t.dp_cost == 0 {
            return true;
        }
        // (Power Flux gives mana for it)
        if self.dp_kept_for_mana(t, ctx) {
            return false;
        }
        let worth_it = ctx.tough || ctx.scene.pvp;
        let all = || self.known().chain(self.special());
        if t.dp_cost < DP_FULL {
            let soon = Instant::now() + SAVE_DP_FOR;
            // (one around us, Wrathful Wave, isn't for a hard fight with one or two)
            let idle = |o: &SkillTemplate| worth_it && ctx.scene.foes.len() < CROWD && super::kind(o) == Some(super::Kind::Around);
            let saving = all().any(|o| o.dp_cost >= DP_FULL && self.ready(o, soon) && !idle(o));
            if saving && (worth_it || ctx.dp < DP_FULL) {
                return false;
            }
        }
        let heal = all().filter(|o| o.id != t.id && o.dp_cost > 0 && o.is_self_heal() && o.sub_type == "HEAL" && self.ready(o, Instant::now())).map(|o| o.dp_cost).max();
        !worth_it || t.is_self_heal() || ctx.dp >= t.dp_cost + heal.unwrap_or(0)
    }

    /// How many runes (`kind`: SIGNET1) are on the target.
    pub(super) fn runes(&self, kind: &str, on: &[u16]) -> u8 {
        on.iter().filter_map(|id| self.data.skills.get(*id)).filter(|t| t.stack == kind).map(|t| t.level).max().unwrap_or(0)
    }

    /// Whether an attack does what it can do now: runes to burst, debuffs to feed on, enough enemies for the divine power.
    pub(super) fn strikes_now(&self, t: &SkillTemplate, ctx: &Context, candidates: &[&SkillTemplate]) -> bool {
        let scene = &ctx.scene;
        if let Some((kind, most)) = t.bursts.as_ref().filter(|_| t.carves.is_none()) {
            let runes = self.runes(kind, scene.target_effects);
            let adds = |o: &&SkillTemplate| o.carves.as_ref().is_some_and(|c| c.kind == *kind && c.up_to > runes);
            let dying = scene.target_hp < NEARLY_DEAD;
            return runes >= RUNES_BEST.min(*most) || (runes >= RUNES_ENOUGH && (dying || !candidates.iter().any(adds)));
        }
        if t.effects.iter().any(|e| e == "dispelbuffcounteratk") && self.feeds_on(t, scene.target_effects) < FEEDS_ON {
            return false;
        }
        if t.dp_cost >= DP_FULL && !(ctx.tough || scene.pvp || (t.area && scene.foes.len() >= CROWD)) {
            return false;
        }
        let have = |group: &str| candidates.iter().any(|o| o.group == group);
        let fits = match t.group.as_str() {
            // Absolute Zero, Sleeping Storm, Tranquilizing Cloud: for when there are too many
            "WI_HIBERNATION" | "WI_SLEEPINGSTORM" | "WI_SLEEPINGCLOUD" => scene.pvp || scene.foes.len() >= CROWD,
            // Wing Root: players in the air
            "EL_DECAYINGWING" => scene.pvp && scene.flying,
            // Composer's Bar: no physical attacks for the target
            "BA_SONGOFBIND" => ctx.tough || scene.pvp,
            // Provoking Whispers
            "RI_PROVOKINGATTACK" => !scene.in_party,
            // Nightmare: would stop a monster that runs in fear
            "EL_NIGHTMAREROOT" => scene.pvp || ctx.target_abnormals & FEAR == 0,
            // Trunk Shot and Gunshot share their cooldown with Crosstrigger, which does more
            "GU_FOREHEADSNIPE" | "EN_DOUBLEFIRECHAIN" => !have("GU_MENTALICFIRECHAIN"),
            // Fleshcutter Arrow: Arrow Strike opens Spiral Arrow
            "RA_WOUNDINGARROW" => scene.level >= 58 || !have("RA_ARROWSTRIKE"),
            // Magic Fist lets down whom Aether's Hold lifted: after an Aether Flame (every 0.5 s, only in the air)
            "WI_MAGICFIST" => !have("WI_FIRESHOOTER") || self.went_out("WI_FIRESHOOTER", Duration::from_secs(3)),
            _ => true,
        };
        fits && self.dp_to_spare(t, ctx)
    }

    /// How many of the effects on the target `t` takes off for its damage (`calculateBuffsOrEffectorDebuffsToRemove`): its
    /// buffs, and of the debuffs only ours (the server doesn't say whose: those we have the skill for).
    fn feeds_on(&self, t: &SkillTemplate, on: &[u16]) -> usize {
        let ours = |o: &SkillTemplate| self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).any(|l| l.group == o.group);
        on.iter()
            .filter_map(|id| self.data.skills.get(*id))
            .filter(|o| match o.dispelled_by.0 {
                Dispel::Buff => true,
                Dispel::All => !t.group.is_empty() && ours(o),
                _ => false,
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::tests::{book, fight, landed};
    use super::super::*;

    const INV: fn() -> HashMap<u32, (u32, u64)> = HashMap::new;

    fn cast(b: &mut SkillBook, ctx: &Context) -> Option<u16> {
        let c = b.choose(ctx)?;
        landed(b, c.skill_id);
        Some(c.skill_id)
    }

    #[test]
    fn steps_that_repeat_or_need_two() {
        // Steady Fire up to five times, whatever its cooldown
        let Some(mut b) = book(14, "GUN", OffHand::Weapon, &["Steady Fire"]) else { return };
        let (inv, none) = (INV(), |_: u16| None);
        let ctx = Context { target_distance: Some(1.0), ..fight(&inv, &none, &[]) };
        let t = b.known().next().unwrap().clone();
        let most = t.chain.as_ref().unwrap().repeats;
        assert!(most > 1 && t.cooldown > 0, "{most}");
        let mut times = 0;
        while times < 20 && cast(&mut b, &ctx).is_some() {
            times += 1;
        }
        assert_eq!(times, most, "then it cools down");
        // a step that needs the one before twice
        let data = b.data.clone();
        let (pre, post) = data
            .skills
            .iter()
            .filter(|t| t.chain.as_ref().is_some_and(|c| c.after == 2))
            .find_map(|t| {
                let pre = t.chain.as_ref()?.precategory.clone()?;
                let before = data.skills.iter().find(|o| o.chain.as_ref().is_some_and(|c| c.category == pre && c.repeats > 1))?;
                Some((before.id, t.id))
            })
            .expect("one with precount 2");
        let mut b = SkillBook::new(data, false, false, 14);
        b.set_off_hand(OffHand::Weapon);
        b.learn(&[(pre, 1), (post, 1)]);
        let now = Instant::now();
        let after = |b: &SkillBook| b.chain_ok(b.data.skills.get(post).unwrap(), now);
        b.on_result(pre, 0, true);
        assert!(!after(&b), "once isn't enough");
        b.on_result(pre, 0, true);
        assert!(after(&b));
    }

    #[test]
    fn two_weapons_have_their_own_times() {
        let Some(mut b) = book(14, "GUN", OffHand::Weapon, &[]) else { return };
        assert_eq!(b.weapon_key, "2gun");
        b.set_off_hand(OffHand::Empty);
        assert_eq!(b.weapon_key, "1gun");
        b.set_weapon("DAGGER");
        b.set_off_hand(OffHand::Weapon);
        assert_eq!(b.weapon_key, "2weapon");
        b.set_weapon("BOW");
        assert_eq!(b.weapon_key, "bow");
    }

    #[test]
    fn bursts_wait_for_runes() {
        let Some(b) = book(4, "DAGGER", OffHand::Weapon, &["Rune Burst"]) else { return };
        let (inv, none) = (INV(), |_: u16| None);
        let at = |b: &SkillBook, runes: &[u16], target_hp| b.choose(&Context { scene: Scene { target_effects: runes, target_hp, ..Scene::default() }, target_distance: Some(1.0), ..fight(&inv, &none, &[]) }).map(|c| c.name);
        // 8303: Rune Carve I … 8307: V
        assert_eq!(at(&b, &[], 100), None);
        assert_eq!(at(&b, &[8304], 10), None, "two do half");
        assert_eq!(at(&b, &[8305], 100).as_deref(), Some("Rune Burst"), "three, and nothing that adds any");
        assert_eq!(at(&b, &[8307], 100).as_deref(), Some("Rune Burst"));
        // a skill that carves on goes first, unless the target is nearly dead
        let Some(b) = book(4, "DAGGER", OffHand::Weapon, &["Rune Burst", "Fang Strike"]) else { return };
        assert!(b.known().any(|t| t.carves.as_ref().is_some_and(|c| c.up_to == 5)));
        let burst = b.data.skills.get(b.known().find(|t| t.bursts.is_some()).unwrap().id).unwrap();
        let strike: Vec<&SkillTemplate> = b.known().filter(|t| t.carves.is_some()).collect();
        let ctx = |target_hp| Context { scene: Scene { target_effects: &[8305], target_hp, ..Scene::default() }, ..fight(&inv, &none, &[]) };
        assert!(!b.strikes_now(burst, &ctx(100), &strike));
        assert!(b.strikes_now(burst, &ctx(20), &strike));
    }

    #[test]
    fn robust_blow_before_rage() {
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Ferocious Strike", "Robust Blow", "Rage"]) else { return };
        let (inv, none) = (INV(), |_: u16| None);
        let ctx = Context { target_distance: Some(1.0), ..fight(&inv, &none, &[]) };
        let name = |b: &SkillBook, ctx: &Context| b.choose(ctx).map(|c| c.name);
        let first = b.choose(&ctx).unwrap();
        assert_eq!(first.name, "Ferocious Strike");
        landed(&mut b, first.skill_id);
        assert_eq!(name(&b, &ctx).as_deref(), Some("Robust Blow"));
        assert_eq!(name(&b, &Context { hp_percent: 49, hit_lately: true, ..ctx }).as_deref(), Some("Rage"), "for its shield");
        let robust = b.known().find(|t| t.name == "Robust Blow").unwrap().cooldown_key();
        b.cooldown_until.insert(robust, Instant::now() + Duration::from_secs(5));
        assert_eq!(name(&b, &ctx).as_deref(), Some("Rage"));
    }

    #[test]
    fn buffs_when_they_serve() {
        let (inv, none) = (INV(), |_: u16| None);
        let base = Context { target_distance: Some(1.0), ..fight(&inv, &none, &[]) };
        let goes = |b: &SkillBook, ctx: Context| b.choose(&ctx).is_some();
        let Some(b) = book(1, "GREATSWORD", OffHand::Empty, &["Second Wind"]) else { return };
        assert!(!goes(&b, base) && goes(&b, Context { hp_percent: 55, ..base }));
        let b = book(1, "GREATSWORD", OffHand::Empty, &["Wall of Steel"]).unwrap();
        assert!(!goes(&b, Context { hp_percent: 55, ..base }) && goes(&b, Context { hp_percent: 55, hit_lately: true, ..base }));
        let b = book(14, "GUN", OffHand::Weapon, &["Revealing Scope"]).unwrap();
        assert!(!goes(&b, base) && goes(&b, Context { scene: Scene { pvp: true, ..base.scene }, ..base }));
        let b = book(10, "MACE", OffHand::Shield, &["Penance"]).unwrap();
        assert!(!goes(&b, base) && goes(&b, Context { scene: Scene { mp_percent: 50, ..base.scene }, ..base }));
        let b = book(10, "MACE", OffHand::Shield, &["Splendor of Flight"]).unwrap();
        assert!(!goes(&b, base) && goes(&b, Context { scene: Scene { flying: true, ..base.scene }, ..base }));
        let b = book(1, "GREATSWORD", OffHand::Empty, &["Berserking"]).unwrap();
        let two = [Other { id: 9, distance: 3.0, hp_percent: 100 }];
        assert!(goes(&b, base) && !goes(&b, Context { others: &two, ..base }) && !goes(&b, Context { hp_percent: 50, ..base }));
    }

    #[test]
    fn divine_power_for_the_big_ones() {
        // Daevic Fury (2,000) and Empyrean Blessing (4,000)
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Daevic Fury", "Empyrean Blessing"]) else { return };
        let (inv, none) = (INV(), |_: u16| None);
        let at = |b: &SkillBook, dp, tough| b.choose(&Context { dp, tough, target_distance: Some(1.0), ..fight(&inv, &none, &[]) }).map(|c| c.name);
        assert_eq!(at(&b, 2000, true), None, "saved");
        assert_eq!(at(&b, 4000, true).as_deref(), Some("Empyrean Blessing"));
        assert_eq!(at(&b, 4000, false), None, "no fight for either");
        let big = b.known().find(|t| t.dp_cost == 4000).unwrap().cooldown_key();
        b.cooldown_until.insert(big, Instant::now() + Duration::from_secs(1500));
        assert_eq!(at(&b, 2000, true).as_deref(), Some("Daevic Fury"), "the big one is long off");
    }

    #[test]
    fn igniting_what_is_on_it() {
        let Some(b) = book(8, "ORB", OffHand::Empty, &["Ignite Aether", "Erosion", "Chain of Earth"]) else { return };
        let (inv, none) = (INV(), |_: u16| None);
        let id = |name: &str| b.learned.iter().map(|l| l.0).filter(|id| b.data.skills.get(*id).unwrap().name == name).max().unwrap();
        let ignite = b.data.skills.get(id("Ignite Aether")).unwrap();
        let ok = |on: &[u16]| b.strikes_now(ignite, &Context { scene: Scene { target_effects: on, ..Scene::default() }, ..fight(&inv, &none, &[]) }, &[]);
        assert!(!ok(&[]) && !ok(&[id("Erosion")]) && ok(&[id("Erosion"), id("Chain of Earth")]));
    }

    /// The Lava Spirit is summoned only when there is the divine power for it.
    #[test]
    fn big_spirits_take_divine_power() {
        let Some(b) = book(8, "ORB", OffHand::Empty, &["Summon: Fire Spirit", "Summon: Lava Spirit"]) else { return };
        assert!(b.spirits().contains(&Spirit::Magma));
        assert_eq!(b.spirits_now(1999), [Spirit::Fire]);
        assert!(b.spirits_now(2000).contains(&Spirit::Magma));
        assert!(b.summon_choice(Spirit::Magma, 10_000, 1999).is_none() && b.summon_choice(Spirit::Magma, 10_000, 2000).is_some());
    }
}
