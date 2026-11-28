//! Skill selection and timing driven by the server's static data.
//!
//! The rules mirror what the server enforces (`Skill.updateHitTime`, `PlayerController.useSkill`,
//! `CM_CASTSPELL` "too early" audit): hit times from motion data, no new skill before the
//! previous animation's last hit, cooldowns per cooldown id, chain follow-ups only inside the
//! previous skill's chain window and only after a successful chain.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aion_data::{weapon_key, Activation, BodyType, Counter, GameData, SkillTemplate, Spirit};
use tracing::debug;

/// Starting weapon group per class (`player_initial_data.xml`); specializations inherit it.
/// The static name of a weapon item group.
pub fn static_weapon_group(group: &str) -> Option<&'static str> {
    const GROUPS: [&str; 13] = ["SWORD", "GREATSWORD", "DAGGER", "MACE", "ORB", "SPELLBOOK", "POLEARM", "STAFF", "BOW", "HARP", "GUN", "CANNON", "KEYBLADE"];
    GROUPS.iter().copied().find(|g| *g == group)
}

/// The starting class of a class id (advanced classes are their starting class + 1 or + 2).
pub fn starting_class_of(class_id: u32) -> u32 {
    match class_id {
        0..=2 => 0,
        3..=5 => 3,
        6..=8 => 6,
        9..=11 => 9,
        12..=14 => 12,
        _ => 15,
    }
}

pub fn starting_weapon_group(class_id: u32) -> &'static str {
    match class_id {
        0..=2 => "SWORD",
        3..=5 => "DAGGER",
        6..=8 => "SPELLBOOK",
        9..=11 => "MACE",
        12..=14 => "GUN",
        _ => "HARP",
    }
}

/// Hit delay for CM_ATTACK. Retail sends the attack animation's time-to-hit (plus projectile
/// flight), read from its animation files; that data isn't in the server's static data, so
/// this is an estimate. It must stay well below the attack interval: the observers' clients
/// queue the swing to land at this time (`SM_ATTACK_Handler` → `CharacterObject` vtable +0x438).
pub fn auto_attack_hit_ms(attack_speed_ms: u16) -> u16 {
    ((attack_speed_ms as f32 * 0.35).round() as u16).clamp(200, 700)
}

/// Skill refusals the server reports with SM_SYSTEM_MESSAGE (`SM_SYSTEM_MESSAGE.STR_SKILL_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// 1300030: no line of sight.
    Obstacle,
    /// 1300013: target dead, wrong relation, …
    InvalidTarget,
    /// 1300022
    TooFar,
    /// 1300015
    NotEnoughMp,
    /// 1300021
    NotReady,
    /// 1300026, 1300066, 1300006
    CantCast,
    /// 1300023 `STR_SKILL_CANCELED`: the cast was interrupted (a hit, a move).
    Interrupted,
    /// 1300018 `STR_SKILL_NOT_ENOUGH_ITEM`: an item the skill uses up is missing.
    NotEnoughItem,
}

impl Refusal {
    pub fn from_msg_id(id: u32) -> Option<Self> {
        Some(match id {
            1300030 => Refusal::Obstacle,
            1300013 => Refusal::InvalidTarget,
            1300022 => Refusal::TooFar,
            1300015 => Refusal::NotEnoughMp,
            1300021 => Refusal::NotReady,
            1300026 | 1300066 | 1300006 => Refusal::CantCast,
            1300023 => Refusal::Interrupted,
            1300018 => Refusal::NotEnoughItem,
            _ => return None,
        })
    }
}

/// What the skill book would use a skill for (stigmas are chosen by it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillUse {
    Buff,
    FriendHeal,
    SelfHeal,
    Attack,
    /// A spirit command, or a heal or buff for the spirit (Spiritmasters).
    Spirit,
}

/// Whether a buff should go out now. `left`: how long it still runs on its target (`None`: not on,
/// or not known); `since`: since we last cast it. A long one (`SkillTemplate::is_long_buff`, 5 min
/// and more) is kept up: missing or under `BUFF_REFRESH` left. A short one only in a fight and
/// only when it isn't on (2026-11-28: bots cast 15-30 s buffs while walking about, gone before the
/// next fight). Either way not again before half its time (or 10 s) since the last cast, in case
/// it never shows as an effect.
fn buff_due(t: &SkillTemplate, left: Option<Duration>, since: Option<Duration>, in_fight: bool) -> bool {
    let guard = Duration::from_millis((t.buff_ms as u64 / 2).max(10_000));
    if since.is_some_and(|s| s < guard) {
        return false;
    }
    if t.is_long_buff() {
        left.is_none_or(|l| l < BUFF_REFRESH)
    } else {
        in_fight && left.is_none()
    }
}

/// What a chosen skill is aimed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillTarget {
    Me,
    Enemy,
    /// Another player (a group member being healed).
    Friend,
    /// Our summon (`first_target="MYPET"`: a spirit's heal or buff).
    Pet,
}

#[derive(Debug, Clone)]
pub struct Choice {
    pub skill_id: u16,
    pub level: u8,
    pub name: String,
    pub target: SkillTarget,
    pub hit_time_ms: u16,
    pub cast_ms: u32,
    pub range: f32,
}

/// How long after a dodge/parry/block/resist a counter skill is tried. The server allows 5 s
/// from when it sent the SM_ATTACK; the margin covers the way there and back.
pub const COUNTER_WINDOW: Duration = Duration::from_millis(4000);
/// How long a sent Embark waits for SM_RIDE_ROBOT before it may be cast again (a second cast
/// of the toggle would take us back out).
pub const MOUNT_WAIT: Duration = Duration::from_secs(5);

/// Situation the skill choice depends on.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub hp_percent: u32,
    pub mp: u32,
    /// Divine power: DP skills need theirs (the server ignores the cast silently otherwise).
    pub dp: u32,
    /// Distance to the enemy target, if there is one.
    pub target_distance: Option<f32>,
    /// The farthest the target can be (it may be walking somewhere): projectile flight times
    /// use it, since the server keeps a client hit time that is too long but flags a short one.
    pub target_max_distance: Option<f32>,
    /// Weapon attack range (meters) from SM_STATS_INFO.
    pub attack_range: f32,
    /// Inventory (object id → (template id, count)): skills that use up items need them.
    pub inventory: &'a HashMap<u32, (u32, u64)>,
    /// In a fight (a target engaged or something hitting us): short buffs go out only then.
    pub in_fight: bool,
    /// Our summon's HP percent, `None` without one: spirit commands need it.
    pub summon_hp: Option<u32>,
    /// How long one of our own effects (by skill id) still runs (`World.effects`; `None`: not on
    /// us, `Duration::MAX`: on with no end shown).
    pub buff_left: &'a dyn Fn(u16) -> Option<Duration>,
}

/// A long buff is cast again once it has less than this left.
pub const BUFF_REFRESH: Duration = Duration::from_secs(30);

/// Whether the inventory holds what a skill uses up.
fn has_items(t: &SkillTemplate, inventory: &HashMap<u32, (u32, u64)>) -> bool {
    t.items.iter().all(|&(item, count)| inventory.values().filter(|(tpl, _)| *tpl == item).map(|(_, n)| n).sum::<u64>() >= count as u64)
}

#[derive(Debug)]
struct Pending {
    skill_id: u16,
    sent: Instant,
    cast_ms: u32,
}

#[derive(Debug)]
pub struct SkillBook {
    data: Arc<GameData>,
    body: BodyType,
    weapon_group: &'static str,
    weapon_key: &'static str,
    /// Every skill learned (id, level), as SM_SKILL_LIST gives them.
    learned: Vec<(u16, u8)>,
    /// The usable active ones with the current weapon.
    known: Vec<(u16, u8)>,
    cooldown_until: HashMap<u32, Instant>,
    disabled_until: HashMap<u16, Instant>,
    next_skill_at: Instant,
    pending: Option<Pending>,
    last_chain: Option<(String, Instant)>,
    last_buff: HashMap<u16, Instant>,
    /// Consecutive unanswered casts per skill.
    failures: HashMap<u16, u32>,
    /// When we last dodged, parried, blocked or resisted a hit (counter skills).
    last_counter: HashMap<Counter, Instant>,
    /// In the mech (SM_RIDE_ROBOT): `ride_robot` skills work only then.
    riding: bool,
    /// When we last cast the mech's toggle (Embark): not again until the server answered, or
    /// it would take us back out.
    mount_sent: Option<Instant>,
}

impl SkillBook {
    pub fn new(data: Arc<GameData>, asmodian: bool, female: bool, class_id: u32) -> Self {
        let weapon_group = starting_weapon_group(class_id);
        Self {
            data,
            body: BodyType::new(asmodian, female),
            weapon_group,
            weapon_key: weapon_key(weapon_group),
            learned: Vec::new(),
            known: Vec::new(),
            cooldown_until: HashMap::new(),
            disabled_until: HashMap::new(),
            next_skill_at: Instant::now(),
            pending: None,
            last_chain: None,
            last_buff: HashMap::new(),
            failures: HashMap::new(),
            last_counter: HashMap::new(),
            riding: false,
            mount_sent: None,
        }
    }

    /// SM_RIDE_ROBOT for us: in the mech (`true`) or out of it.
    pub fn set_riding(&mut self, riding: bool) {
        self.riding = riding;
        self.mount_sent = None;
    }

    pub fn riding(&self) -> bool {
        self.riding
    }

    /// Whether a skill can go off now as far as the mech goes.
    fn mech_ok(&self, t: &SkillTemplate) -> bool {
        !t.ride_robot || self.riding
    }

    /// The mech's toggle (Embark) to get in, when we have it, aren't in, hold the weapon it wants
    /// (a KEYBLADE), have the MP and it is ready. Call [`Self::on_sent`] after sending it.
    pub fn mount_choice(&self, mp: u32) -> Option<Choice> {
        if self.riding || self.busy() || self.mount_sent.is_some_and(|t| t.elapsed() < MOUNT_WAIT) {
            return None;
        }
        let now = Instant::now();
        let (t, level) = self
            .learned
            .iter()
            .filter_map(|&(id, level)| self.data.skills.get(id).map(|t| (t, level)))
            .filter(|(t, _)| t.mounts_robot && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group)))
            .filter(|(t, _)| self.ready(t, now) && t.mp_cost <= mp)
            .max_by_key(|(t, _)| t.level)?;
        Some(Choice {
            skill_id: t.id,
            level,
            name: t.name.clone(),
            target: SkillTarget::Me,
            hit_time_ms: 0,
            cast_ms: t.cast_ms,
            range: 0.0,
        })
    }

    /// Whether we have a mech to get into at all (with the weapon in hand).
    pub fn has_mech(&self) -> bool {
        self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).any(|t| t.mounts_robot && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group)))
    }

    fn usable(&self, t: &SkillTemplate) -> bool {
        self.usable_with(t, self.weapon_group)
    }

    fn usable_with(&self, t: &SkillTemplate, weapon_group: &str) -> bool {
        t.activation == Activation::Active
            && t.unsupported_condition.is_none()
            && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == weapon_group))
            && (t.is_offensive() || t.is_self_heal() || t.is_self_buff() || t.is_friend_heal() || t.is_spirit_command() || t.is_pet_heal() || t.is_pet_buff())
            // (giving the spirit up for an effect, or using it up: never; summons have their own
            // way, `summon_choice`)
            && !t.unsummons
            && !t.pet_release
            && t.summon.is_none()
    }

    /// What we would cast a skill for with the weapon in hand, if anything.
    pub fn would_use(&self, t: &SkillTemplate) -> Option<SkillUse> {
        if !self.usable(t) {
            return None;
        }
        Some(if t.is_spirit_command() || t.is_pet_heal() || t.is_pet_buff() {
            SkillUse::Spirit
        } else if t.is_offensive() {
            SkillUse::Attack
        } else if t.is_self_heal() {
            SkillUse::SelfHeal
        } else if t.is_friend_heal() {
            SkillUse::FriendHeal
        } else {
            SkillUse::Buff
        })
    }

    /// SM_SKILL_REMOVE: a skill we no longer have (a stigma taken off).
    pub fn forget(&mut self, skill_id: u16) {
        self.learned.retain(|&(id, _)| id != skill_id);
        self.known.retain(|&(id, _)| id != skill_id);
        if self.pending.as_ref().is_some_and(|p| p.skill_id == skill_id) {
            self.pending = None;
        }
    }

    /// The weapon group skills are checked against (`SWORD`, `GREATSWORD`, …).
    pub fn weapon_group(&self) -> &'static str {
        self.weapon_group
    }

    /// How many learned skills work with a weapon of this group.
    pub fn skills_for_weapon(&self, group: &str) -> usize {
        self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).filter(|t| self.usable_with(t, group)).count()
    }

    /// The equipped weapon changed group: skills and hit times follow it.
    pub fn set_weapon(&mut self, group: &str) {
        let Some(g) = static_weapon_group(group) else { return };
        if g == self.weapon_group {
            return;
        }
        debug!(from = self.weapon_group, to = g, "weapon group");
        self.weapon_group = g;
        self.weapon_key = weapon_key(g);
        self.refresh_known();
    }

    fn refresh_known(&mut self) {
        let learned = std::mem::take(&mut self.learned);
        let usable: Vec<(u16, u8)> = learned.iter().copied().filter(|&(id, _)| self.data.skills.get(id).is_some_and(|t| self.usable(t))).collect();
        // only the highest rank of each skill (same name and group: Healing Light I-VI), the one
        // the retail client casts. With every rank known they tie everywhere: heals took rank I
        // (110 HP for a level-40 Chanter, 2026-11-27) and buffs went out once per rank.
        let rank = |id: u16| self.data.skills.get(id).map(|t| (t.name.as_str(), t.group.as_str(), t.level));
        self.known = usable
            .iter()
            .copied()
            .filter(|&(id, _)| {
                let Some((name, group, level)) = rank(id) else { return true };
                !usable.iter().any(|&(other, _)| other != id && rank(other).is_some_and(|(n, g, l)| n == name && g == group && (l, other) > (level, id)))
            })
            .collect();
        self.learned = learned;
    }

    /// Applies SM_SKILL_LIST (full list or additions).
    pub fn learn(&mut self, skills: &[(u16, u16)]) {
        for &(id, level) in skills {
            let level = level.min(255) as u8;
            match self.learned.iter_mut().find(|(k, _)| *k == id) {
                // a skill the server raised (same id, higher level)
                Some(entry) => entry.1 = entry.1.max(level),
                None => self.learned.push((id, level)),
            }
            let Some(t) = self.data.skills.get(id) else { continue };
            if self.usable(t) && !self.known.iter().any(|&(k, _)| k == id) {
                debug!(id, name = t.name, "usable skill");
            }
        }
        self.refresh_known();
    }

    pub fn known(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.known.iter().filter_map(|&(id, _)| self.data.skills.get(id))
    }

    /// Casting or still inside the previous skill's animation.
    pub fn busy(&self) -> bool {
        self.pending.is_some() || Instant::now() < self.next_skill_at
    }

    pub fn is_casting(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.sent.elapsed() < Duration::from_millis(p.cast_ms as u64))
    }

    /// Longest range among usable offensive skills, if the class fights at range.
    pub fn preferred_range(&self) -> Option<f32> {
        self.known().filter(|t| t.is_offensive()).filter_map(|t| t.range).filter(|&r| r >= 10.0).reduce(f32::max)
    }

    fn ready(&self, t: &SkillTemplate, now: Instant) -> bool {
        self.cooldown_until.get(&t.cooldown_key()).is_none_or(|&u| now >= u)
            && self.disabled_until.get(&t.id).is_none_or(|&u| now >= u)
    }

    /// Whether a learned skill of any kind (also ones never chosen for fights, like Return) is
    /// off cooldown and not held back after a refusal or cancel.
    pub fn ready_to_cast(&self, skill_id: u16) -> bool {
        self.learned.iter().any(|&(id, _)| id == skill_id) && self.data.skills.get(skill_id).is_some_and(|t| self.ready(t, Instant::now()))
    }

    /// A skill's cast time (ms) from its template.
    pub fn cast_ms(&self, skill_id: u16) -> Option<u32> {
        self.data.skills.get(skill_id).map(|t| t.cast_ms)
    }

    fn chain_ok(&self, t: &SkillTemplate, now: Instant) -> bool {
        match t.chain.as_ref().and_then(|c| c.precategory.as_ref().map(|p| (p, c.time_ms))) {
            None => true,
            Some((pre, window)) => self
                .last_chain
                .as_ref()
                .is_some_and(|(cat, at)| cat == pre && now.duration_since(*at) < Duration::from_millis(window as u64)),
        }
    }

    /// Counter skills only right after the matching dodge/parry/block/resist.
    fn counter_ok(&self, t: &SkillTemplate, now: Instant) -> bool {
        t.counter.is_none_or(|c| self.last_counter.get(&c).is_some_and(|at| now.duration_since(*at) < COUNTER_WINDOW))
    }

    /// We fended off a hit (SM_ATTACK counter flag on us): counter skills open up.
    pub fn on_counter(&mut self, counter: Counter) {
        self.last_counter.insert(counter, Instant::now());
    }

    /// Picks the next skill, or `None` to keep auto-attacking.
    pub fn choose(&self, ctx: &Context) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let affordable = |t: &SkillTemplate| t.mp_cost <= ctx.mp && t.dp_cost <= ctx.dp && has_items(t, ctx.inventory);
        let candidates: Vec<&SkillTemplate> =
            self.known().filter(|t| self.ready(t, now) && affordable(t) && self.mech_ok(t) && self.chain_ok(t, now) && self.counter_ok(t, now)).collect();

        let make = |t: &SkillTemplate, target: SkillTarget, distance: f32| {
            let (hit, _) = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, distance).unwrap_or((0, 0));
            let level = self.known.iter().find(|&&(id, _)| id == t.id).map(|&(_, l)| l).unwrap_or(1);
            Choice {
                skill_id: t.id,
                level,
                name: t.name.clone(),
                target,
                hit_time_ms: hit.min(u16::MAX as u32) as u16,
                cast_ms: t.cast_ms,
                range: t.range.unwrap_or(ctx.attack_range),
            }
        };

        if ctx.hp_percent < 50 {
            // a heal with a cast time is cancelled by every hit taken: only out of a fight
            let castable = |t: &&&SkillTemplate| t.cast_ms == 0 || ctx.target_distance.is_none();
            if let Some(t) = candidates.iter().filter(|t| t.is_self_heal()).find(castable) {
                return Some(make(t, SkillTarget::Me, 0.0));
            }
        }
        if let Some(t) = candidates.iter().filter(|t| t.is_self_buff()).find(|t| buff_due(t, (ctx.buff_left)(t.id), self.since_buff(t.id, now), ctx.in_fight)) {
            return Some(make(t, SkillTarget::Me, 0.0));
        }
        // the spirit: healed below half, its buffs kept up like ours (no effect list for it: by
        // the time since the last one)
        if ctx.summon_hp.is_some_and(|hp| hp < 50) {
            if let Some(t) = candidates.iter().find(|t| t.is_pet_heal()) {
                return Some(make(t, SkillTarget::Pet, 0.0));
            }
        }
        if ctx.summon_hp.is_some() {
            let since = |t: &SkillTemplate| self.since_buff(t.id, now);
            if let Some(t) = candidates.iter().filter(|t| t.is_pet_buff()).find(|t| buff_due(t, None, since(t), ctx.in_fight)) {
                return Some(make(t, SkillTarget::Pet, 0.0));
            }
        }
        let dist = ctx.target_distance?;
        let in_range = |t: &SkillTemplate| dist <= t.range.unwrap_or(ctx.attack_range) + 1.0;
        // spirit commands only with a spirit out: without one the server casts them to no
        // effect (`PetOrderUseUltraSkillEffect`)
        let attack = |t: &SkillTemplate| t.is_offensive() || (t.is_spirit_command() && ctx.summon_hp.is_some());
        // chain follow-ups first (they expire), then the skill with the longest cooldown
        let offensive = candidates.iter().filter(|t| attack(t) && in_range(t));
        let best = offensive.max_by_key(|t| (t.chain.as_ref().is_some_and(|c| c.precategory.is_some()), t.cooldown, t.id))?;
        Some(make(best, SkillTarget::Enemy, ctx.target_max_distance.unwrap_or(dist).max(dist)))
    }

    fn since_buff(&self, id: u16, now: Instant) -> Option<Duration> {
        self.last_buff.get(&id).map(|at| now.duration_since(*at))
    }

    /// The spirits we can summon (Spiritmasters), from the summon skills learned.
    pub fn spirits(&self) -> Vec<Spirit> {
        let mut v: Vec<Spirit> = self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).filter_map(|t| t.summon.map(|(_, s)| s)).collect();
        v.sort_by_key(|s| *s as u8);
        v.dedup();
        v
    }

    /// The highest rank of `spirit`'s summon, when learned, ready and paid for (4.5 s cast: out of
    /// fights). Call [`Self::on_sent`] after sending it.
    pub fn summon_choice(&self, spirit: Spirit, mp: u32) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let (t, level) = self
            .learned
            .iter()
            .filter_map(|&(id, level)| self.data.skills.get(id).map(|t| (t, level)))
            .filter(|(t, _)| t.summon.is_some_and(|(_, s)| s == spirit))
            .filter(|(t, _)| self.ready(t, now) && t.mp_cost <= mp)
            .max_by_key(|(t, _)| (t.level, t.id))?;
        Some(Choice { skill_id: t.id, level, name: t.name.clone(), target: SkillTarget::Me, hit_time_ms: 0, cast_ms: t.cast_ms, range: 0.0 })
    }

    /// A new spirit came out: its buffs aren't on it yet.
    pub fn spirit_summoned(&mut self) {
        let data = self.data.clone();
        self.last_buff.retain(|id, _| !data.skills.get(*id).is_some_and(|t| t.is_pet_buff()));
    }

    /// Whether we know a heal that can be cast on others.
    pub fn has_friend_heal(&self) -> bool {
        self.known().any(|t| t.is_friend_heal())
    }

    /// A heal for a group member `distance` meters away (`Friend`), or for ourselves (`Me`, at
    /// distance 0): instant ones first, then the strongest (longest cooldown).
    pub fn choose_heal(&self, mp: u32, distance: f32, me: bool, inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let t = self
            .known()
            .filter(|t| t.is_friend_heal() || (me && t.is_self_heal()))
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && t.mp_cost <= mp && t.dp_cost == 0 && has_items(t, inventory) && distance <= t.range.unwrap_or(25.0))
            .min_by_key(|t| (t.cast_ms, u32::MAX - t.cooldown))?;
        let (hit, _) = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, distance).unwrap_or((0, 0));
        let level = self.known.iter().find(|&&(id, _)| id == t.id).map(|&(_, l)| l).unwrap_or(1);
        Some(Choice {
            skill_id: t.id,
            level,
            name: t.name.clone(),
            target: if me { SkillTarget::Me } else { SkillTarget::Friend },
            hit_time_ms: hit.min(u16::MAX as u32) as u16,
            cast_ms: t.cast_ms,
            range: t.range.unwrap_or(25.0),
        })
    }

    /// Call right after sending the CM_CASTSPELL for `choice`.
    pub fn on_sent(&mut self, choice: &Choice) {
        let now = Instant::now();
        self.pending = Some(Pending { skill_id: choice.skill_id, sent: now, cast_ms: choice.cast_ms });
        if let Some(t) = self.data.skills.get(choice.skill_id) {
            if t.is_self_buff() || t.is_pet_buff() {
                self.last_buff.insert(t.id, now);
            }
            if t.mounts_robot {
                self.mount_sent = Some(now);
            }
        }
    }

    /// Own SM_CASTSPELL_RESULT.
    pub fn on_result(&mut self, skill_id: u16, cooldown_100ms: u32, chain_success: bool) {
        let now = Instant::now();
        if self.pending.as_ref().is_some_and(|p| p.skill_id == skill_id) {
            self.pending = None;
        }
        self.failures.remove(&skill_id);
        let Some(t) = self.data.skills.get(skill_id) else { return };
        let cd = if cooldown_100ms > 0 { cooldown_100ms } else { t.cooldown };
        self.cooldown_until.insert(t.cooldown_key(), now + Duration::from_millis(cd as u64 * 100));
        let last_hit = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, 0.0).map(|(_, l)| l).unwrap_or(500);
        self.next_skill_at = now + Duration::from_millis(last_hit as u64 + 150);
        match &t.chain {
            Some(c) if chain_success || c.precategory.is_none() => self.last_chain = Some((c.category.clone(), now)),
            _ => {}
        }
    }

    /// The server refused the pending cast with a system message. Returns the reason if the
    /// message is a skill refusal (the caller decides what to do with the target).
    pub fn on_system_message(&mut self, msg_id: u32) -> Option<Refusal> {
        let reason = Refusal::from_msg_id(msg_id)?;
        let p = self.pending.take()?;
        debug!(skill = p.skill_id, ?reason, "cast refused");
        self.next_skill_at = Instant::now() + Duration::from_millis(300);
        match reason {
            // our MP or cooldown view was off: back off this skill for a moment
            Refusal::NotEnoughMp | Refusal::NotReady => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(5));
            }
            // don't restart it under every blow
            Refusal::Interrupted => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(8));
            }
            // our inventory view was off (the choice checks the items)
            Refusal::NotEnoughItem => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(60));
            }
            _ => {}
        }
        Some(reason)
    }

    /// Own SM_SKILL_CANCEL (interrupted cast, e.g. by a hit): that skill waits a while, so a
    /// heal isn't restarted under every blow.
    pub fn on_cancel(&mut self, skill_id: u16) {
        if self.pending.as_ref().is_some_and(|p| p.skill_id == skill_id) {
            self.pending = None;
            self.next_skill_at = Instant::now() + Duration::from_millis(500);
        }
        self.disabled_until.insert(skill_id, Instant::now() + Duration::from_secs(8));
    }

    /// SM_SKILL_COOLDOWN entries `(skill id, remaining seconds)`.
    pub fn on_cooldowns(&mut self, cooldowns: &[(u16, u32)]) {
        let now = Instant::now();
        for &(id, secs) in cooldowns {
            if let Some(t) = self.data.skills.get(id) {
                self.cooldown_until.insert(t.cooldown_key(), now + Duration::from_secs(secs as u64));
            }
        }
    }

    /// Gives up on a cast the server never answered. That usually means the target is out of
    /// sight or range (the caller should drop the target); after three unanswered casts in a row
    /// the skill itself is skipped for two minutes (missing weapon, unmet condition, …).
    /// Returns the skill id of a cast that was given up.
    pub fn tick(&mut self) -> Option<u16> {
        let p = self.pending.as_ref()?;
        if p.sent.elapsed() <= Duration::from_millis(p.cast_ms as u64 + 3000) {
            return None;
        }
        let id = p.skill_id;
        self.pending = None;
        self.next_skill_at = Instant::now() + Duration::from_millis(300);
        let n = self.failures.entry(id).or_insert(0);
        *n += 1;
        if *n >= 3 {
            debug!(skill = id, "3 unanswered casts, disabling skill for 2 min");
            self.disabled_until.insert(id, Instant::now() + Duration::from_secs(120));
            self.failures.remove(&id);
        } else {
            debug!(skill = id, "no SM_CASTSPELL_RESULT");
        }
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    /// Against the server data (`AION_STATIC_DATA`): Aethertech skills want the mech, Embark gets
    /// us in, and only with a keyblade in hand and while we aren't in already.
    #[test]
    fn aethertech_gets_into_its_mech() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let cinder = data.skills.get(2807).unwrap();
        assert!(cinder.ride_robot && !cinder.mounts_robot, "Cinder Cannon");
        let embark = data.skills.get(2767).unwrap();
        assert!(embark.mounts_robot && embark.activation == Activation::Toggle, "Embark");
        assert_eq!(embark.weapons.as_deref(), Some(&["KEYBLADE".to_string()][..]));
        let mut book = SkillBook::new(data, false, false, 13);
        book.learn(&[(2767, 1), (2807, 1)]);
        assert!(book.mount_choice(10_000).is_none(), "not with the Engineer's gun");
        book.set_weapon("KEYBLADE");
        let c = book.mount_choice(10_000).expect("Embark");
        assert_eq!((c.skill_id, c.target), (2767, SkillTarget::Me));
        assert!(book.mount_choice(0).is_none(), "MP");
        book.on_sent(&c);
        book.pending = None;
        assert!(book.mount_choice(10_000).is_none(), "sent: wait for SM_RIDE_ROBOT, a second cast would take us out");
        book.set_riding(true);
        assert!(book.mount_choice(10_000).is_none(), "in already");
        assert!(book.mech_ok(data_skill(&book, 2807)));
        book.set_riding(false);
        assert!(!book.mech_ok(data_skill(&book, 2807)));
        assert!(book.mount_choice(10_000).is_some(), "out again: back in");
    }

    /// Against the server data: a Chanter knowing Healing Light I-V heals with V (290-ish HP, not
    /// I's 110), and buffs only with the highest rank of each (2026-11-27: every rank tied, so
    /// heals took rank I and Protectorate's Prayer was cast once per rank).
    #[test]
    fn highest_rank_only() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 11);
        book.learn(&[(1838, 1), (1839, 1), (1840, 1), (1841, 1), (1842, 1), (1685, 1), (1686, 1), (1687, 1)]);
        let heal = book.choose_heal(10_000, 10.0, false, &HashMap::new()).expect("a heal");
        assert_eq!((heal.skill_id, heal.name.as_str()), (1842, "Healing Light"));
        let me = book.choose_heal(10_000, 0.0, true, &HashMap::new()).expect("a heal");
        assert_eq!(me.skill_id, 1842);
        let ids: Vec<u16> = book.known().map(|t| t.id).collect();
        assert!(ids.contains(&1687) && !ids.contains(&1686) && !ids.contains(&1685) && !ids.contains(&1838), "{ids:?}");
        // a rank learned later (a level up) replaces the one before
        book.learn(&[(1843, 1)]);
        assert_eq!(book.choose_heal(10_000, 10.0, false, &HashMap::new()).map(|c| c.skill_id), Some(1843));
    }

    /// Against the server data (TODO 32): a long buff (Stone Skin, 5 min) is kept up, in fights
    /// or not, and cast again only when it is about to run out; a short one (Soaring Sonnet, 15 s)
    /// only in a fight and only when it isn't on.
    #[test]
    fn buffs_kept_up_or_saved_for_fights() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let long = data.skills.get(1155).unwrap();
        let short = data.skills.get(4580).unwrap();
        let s = Duration::from_secs;
        // long: missing or nearly out → yes; on with time left → no; just cast → no (guard)
        assert!(buff_due(long, None, None, false));
        assert!(buff_due(long, Some(s(20)), Some(s(280)), false));
        assert!(!buff_due(long, Some(s(200)), Some(s(100)), true));
        assert!(!buff_due(long, None, Some(s(30)), false), "never shows as an effect: not again at once");
        // short: only in a fight, only when it isn't on
        assert!(!buff_due(short, None, None, false));
        assert!(buff_due(short, None, None, true));
        assert!(!buff_due(short, Some(s(5)), Some(s(10)), true));
        assert!(buff_due(short, None, Some(s(16)), true));
    }

    /// Against the server data: Spirit Erosion only with a spirit out (without one the server
    /// casts it to no effect); summons and Spirit's Empowerment never from `choose`; the spirit's
    /// heal below half; the summon picked by spirit, highest rank.
    #[test]
    fn spirit_skills_need_a_spirit() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 8);
        // Spirit Erosion, Summon: Fire Spirit I/II, Summon: Earth Spirit, Spirit's Empowerment,
        // Replenish Element
        book.learn(&[(3643, 1), (3707, 1), (3709, 1), (3645, 1), (3541, 1), (3630, 1)]);
        let known: Vec<u16> = book.known().map(|t| t.id).collect();
        assert!(known.contains(&3643) && !known.contains(&3707) && !known.contains(&3541), "{known:?}");
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = |summon_hp| Context {
            hp_percent: 100,
            mp: 10_000,
            dp: 0,
            target_distance: Some(10.0),
            target_max_distance: None,
            attack_range: 2.0,
            inventory: &inv,
            in_fight: true,
            summon_hp,
            buff_left: &none,
        };
        assert!(book.choose(&ctx(None)).is_none_or(|c| c.skill_id != 3643));
        assert_eq!(book.choose(&ctx(Some(100))).map(|c| c.skill_id), Some(3643));
        let heal = book.choose(&ctx(Some(30))).unwrap();
        assert_eq!((heal.skill_id, heal.target), (3630, SkillTarget::Pet));
        assert_eq!(book.spirits(), vec![Spirit::Earth, Spirit::Fire]);
        assert_eq!(book.summon_choice(Spirit::Fire, 10_000).map(|c| c.skill_id), Some(3709));
        assert!(book.summon_choice(Spirit::Water, 10_000).is_none());
    }

    fn data_skill(book: &SkillBook, id: u16) -> &SkillTemplate {
        book.data.skills.get(id).unwrap()
    }

    use super::*;

    #[test]
    fn auto_attack_hit_time_stays_below_interval() {
        assert_eq!(auto_attack_hit_ms(1500), 525);
        assert!(auto_attack_hit_ms(5000) < 5000);
        assert_eq!(starting_weapon_group(9), "MACE");
    }
}
