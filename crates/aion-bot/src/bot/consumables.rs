//! Potions and buff scrolls in fights: an HP potion when health runs low (sooner with several
//! monsters on us), an MP potion for casters short on mana, and the class's buff scrolls when a
//! fight looks hard. Running scrolls are for long walks instead (`run_scroll_step`), and wind serums for
//! flights that are longer than our flight time (`serum_step`).
//!
//! Using one is CM_USE_ITEM (type 0) with the item's object id; the item casts its
//! `<skilluse>` skill. Items with the same `usedelayid` share a cooldown of `usedelay` ms
//! (`ItemUseLimits`); we keep those timers ourselves.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::world::{Effect, World, DISEASE, HELD};
use aion_client::{ClientError, Session};
use aion_data::{is_magical_class, uses_mana, Buff, Consumable, SkillData};
use aion_proto::game::cm;
use tracing::{debug, info, warn};

use super::aggro::TARGETED_FRESH;
use super::bags::{buffs_for, potion_strength, Serum};
use super::{Bot, State, ATTACKED_FRESH};

/// Drink an HP potion below this (percent) with none or one, two, and more monsters on us. It was 35
/// for all: in the last two runs (to 2026-12-23) level 40+ bots that drank at 30-34 % died within 15 s in 13 of
/// 45 cases against one monster and in 9 of 16 against several; below 30 % with several, in 19 of 21.
/// Most potions heal over 20 s, so with several monsters on us they have to start well before that.
const HP_BELOW: [u32; 3] = [40, 55, 70];
const MP_BELOW: u32 = 25;
/// No mana potion with HP less than this above the HP limit: HP and mana potions share a cooldown
/// (`usedelayid` 11, 30-60 s), and the HP one is about to be needed.
const HP_FIRST: u32 = 15;
/// A buff scroll is read again no sooner than this (they last about two minutes).
const BUFF_EVERY: Duration = Duration::from_secs(120);
/// A running scroll is read with at least this much of a walk on foot left, in metres. To be tuned:
/// one lasts five minutes, about 2 000 m, so it is mostly wasted on a walk this short.
const RUN_SCROLL_WALK: f32 = 200.0;
/// A wind serum is due when the flight time left is less than this above what the way down takes (s). Less than
/// `FP_MARGIN`: a flight that goes as planned needs none.
const SERUM_MARGIN: f32 = 3.0;
/// With so little flight time left one is drunk even if part of it is wasted.
const SERUM_LAST: u32 = 8;
/// One that gave nothing after this long was refused; then we plan without them for a while.
const SERUM_WORKS: Duration = Duration::from_secs(4);
const SERUM_REFUSED_FOR: Duration = Duration::from_secs(600);

#[derive(Debug, Default)]
pub(super) struct ConsumablePlan {
    /// `usedelayid` → when items of that group may be used again.
    ready_at: HashMap<u32, Instant>,
    /// Buff kind → when it was last read.
    buffed: HashMap<Buff, Instant>,
    /// The wind serum drunk last: when, and the flight time then.
    serum: Option<(Instant, u32)>,
    /// Serums did nothing: not counted on until then.
    serums_refused: Option<Instant>,
}

/// The HP percentage below which we drink with `attackers` monsters on us.
fn hp_limit(attackers: usize) -> u32 {
    HP_BELOW[attackers.clamp(1, HP_BELOW.len()) - 1]
}

/// What to use now, given our state: the most urgent need first, each with the kinds that serve it.
fn wanted(hp: u32, mp: u32, mana: bool, magical: bool, hard_fight: bool, attackers: usize) -> Vec<Vec<Consumable>> {
    let mut out = Vec::new();
    let limit = hp_limit(attackers);
    if hp < limit {
        out.push(vec![Consumable::Hp, Consumable::HpMp]);
    }
    if mana && mp < MP_BELOW && hp >= limit + HP_FIRST {
        out.push(vec![Consumable::Mp, Consumable::HpMp]);
    }
    if hard_fight {
        out.extend(buffs_for(magical).iter().filter(|b| **b != Buff::RunSpeed).map(|b| vec![Consumable::Buff(*b)]));
    }
    out
}

/// Which of `serums` (flight time they give) to drink with `fp` of `max_fp` left and `need` seconds to fly: the weakest
/// that gets us there, else the strongest; none while part of it would be wasted, unless there is hardly any time left.
fn serum_due(serums: &[u32], fp: u32, max_fp: u32, need: f32) -> Option<usize> {
    if fp as f32 >= need + SERUM_MARGIN {
        return None;
    }
    let fits = |secs: u32| fp + secs <= max_fp || fp <= SERUM_LAST;
    let enough = |secs: u32| (fp + secs).min(max_fp) as f32 >= need + SERUM_MARGIN;
    let (mut best, all) = (None::<usize>, serums.iter().enumerate().filter(|(_, s)| fits(**s)));
    for (i, &secs) in all {
        let better = best.is_none_or(|b| match (enough(secs), enough(serums[b])) {
            (true, true) => secs < serums[b],
            (false, false) => secs > serums[b],
            (e, _) => e,
        });
        if better {
            best = Some(i);
        }
    }
    best
}

/// Flight time that one serum of each kind (`divine` or not: two cooldowns) adds to a flight.
fn serums_add(serums: impl Iterator<Item = (bool, u32)>, max_fp: u32) -> u32 {
    let mut most = [0u32; 2];
    for (divine, secs) in serums {
        // (drunk with a few seconds left at the latest)
        let m = &mut most[divine as usize];
        *m = (*m).max(secs.min(max_fp.saturating_sub(SERUM_LAST)));
    }
    most.iter().sum()
}

/// Whether this is the time for a running scroll, with `left` metres of the walk to go: on foot and
/// free to use items, with nothing after us.
fn run_scroll_due(w: &World, left: f32) -> bool {
    let attacked = w.attacked_by.is_some_and(|(_, t)| t.elapsed() < ATTACKED_FRESH) || w.targeting_me(TARGETED_FRESH).next().is_some();
    left >= RUN_SCROLL_WALK && !w.dead && !w.flying && !w.on_transport && !w.resting && !attacked && w.abnormals & HELD == 0
}

/// An effect of ours that the scroll's `skill` would end or be kept off by: another running scroll, or
/// a faster form (the server lets the newer one win at the same `basiclvl`, whatever the speeds).
fn sped_up(skills: &SkillData, skill: u16, effects: &[Effect], now: Instant) -> bool {
    let scroll = skills.get(skill);
    effects.iter().filter(|e| e.left(now).is_none_or(|l| !l.is_zero())).any(|e| {
        e.skill == skill || scroll.zip(skills.get(e.skill)).is_some_and(|(s, on)| s.replaces(on) || s.beaten_by(on))
    })
}

impl Bot<'_> {
    /// On a walk with `left` metres on foot to go: read a running scroll if one is due. Returns true
    /// if one went out. The walk goes on meanwhile: the scroll has no cast time, and the server only
    /// stops item skills with one when we move (`Skill.canUseSkill`). It does cancel a cast under way
    /// (`CM_USE_ITEM`), so none is read during one.
    pub(super) fn run_scroll_step(&mut self, s: &Session, left: f32) -> Result<bool, ClientError> {
        if !run_scroll_due(&self.world, left) || matches!(self.state, State::Attacking { .. }) || self.skills.as_ref().is_some_and(|b| b.busy()) {
            return Ok(false);
        }
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        let data = brain.data();
        let level = self.world.stats.level.max(10);
        let now = Instant::now();
        let p = &self.consumables;
        // the fastest one
        let pick = self
            .world
            .inventory
            .iter()
            .filter_map(|(obj, (item, _))| data.items.get(*item).map(|t| (*obj, t)))
            .filter(|(_, t)| t.consumable() == Some(Consumable::Buff(Buff::RunSpeed)) && t.level as u16 <= level)
            .filter(|(_, t)| p.ready_at.get(&t.use_delay_id).is_none_or(|r| now >= *r))
            .max_by_key(|(_, t)| t.level);
        let Some((object_id, t)) = pick else { return Ok(false) };
        let Some(skill) = t.use_skill.and_then(|(id, _)| u16::try_from(id).ok()) else { return Ok(false) };
        if sped_up(&data.skills, skill, &self.world.effects, now) {
            return Ok(false);
        }
        debug!(item = t.id, name = %t.name, left, "reading a running scroll");
        s.send(cm::use_item(object_id))?;
        self.consumables.ready_at.insert(t.use_delay_id, now + Duration::from_millis(t.use_delay_ms.max(1000) as u64));
        crate::stats::Stats::inc(&self.stats.consumables);
        Ok(true)
    }

    /// The wind serums in the cube that we can drink, now if `ready`, with their object ids.
    fn serums_at_hand(&self, ready: bool) -> Vec<(u32, &aion_data::ItemTemplate, Serum)> {
        let p = &self.consumables;
        let now = Instant::now();
        let Some(brain) = self.brain.as_ref().filter(|_| p.serums_refused.is_none_or(|t| now >= t)) else { return Vec::new() };
        let data = brain.data();
        let level = self.world.stats.level;
        self.cube_stacks()
            .filter_map(|(obj, item, n)| Some((obj, data.items.get(item)?, n)))
            .filter(|(_, t, _)| t.level as u16 <= level && !(ready && p.ready_at.get(&t.use_delay_id).is_some_and(|r| now < *r)))
            .filter_map(|(obj, t, n)| Some((obj, t, Serum::of(data, t, n)?)))
            .collect()
    }

    /// Seconds our wind serums add to a flight that starts now (`ready`), or at some time.
    pub(super) fn serum_extra(&self, ready: bool) -> u32 {
        let max_fp = if self.world.max_fp > 0 { self.world.max_fp } else { super::BASE_FLY_TIME };
        serums_add(self.serums_at_hand(ready).iter().map(|(.., s)| (s.divine, s.secs)), max_fp)
    }

    /// In the air: drink a wind serum when the flight time left doesn't last for the way ahead (or down, when we aren't
    /// on one). Nothing stops for it: it has no cast time. A cast under way would end (`CM_USE_ITEM`), so then only
    /// at the last moment.
    pub(super) fn serum_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let (fp, max_fp, now) = (self.world.fp, self.world.max_fp, Instant::now());
        if let Some((at, before)) = self.consumables.serum {
            if fp > before {
                info!(before, fp, max_fp, "the wind serum gave flight time");
                self.consumables.serum = None;
            } else if at.elapsed() >= SERUM_WORKS {
                warn!(before, fp, max_fp, "the wind serum did nothing: not counting on them for now");
                self.consumables.serum = None;
                self.consumables.serums_refused = Some(now + SERUM_REFUSED_FOR);
            } else {
                return Ok(());
            }
        }
        if !self.world.flying || max_fp == 0 || self.world.dead || (fp > SERUM_LAST && self.skills.as_ref().is_some_and(|b| b.busy())) {
            return Ok(());
        }
        let way = match &self.state {
            State::Moving { mover, goal: super::Goal::FlyTo { .. } } => mover.left(),
            _ => {
                let p = self.world.position;
                self.landing_spot(p).map_or(60.0, |g| g.distance(&p))
            }
        };
        let need = way / self.fly_speed();
        // (most of the time: without a look at the cube)
        if fp as f32 >= need + SERUM_MARGIN {
            return Ok(());
        }
        let serums = self.serums_at_hand(true);
        let secs: Vec<u32> = serums.iter().map(|(.., s)| s.secs).collect();
        let Some(i) = serum_due(&secs, fp, max_fp, need) else { return Ok(()) };
        let (object_id, t, _) = &serums[i];
        info!(item = t.id, name = %t.name, secs = secs[i], fp, max_fp, need, "drinking a wind serum");
        let (object_id, delay_id, delay) = (*object_id, t.use_delay_id, Duration::from_millis(t.use_delay_ms.max(1000) as u64));
        s.send(cm::use_item(object_id))?;
        self.consumables.ready_at.insert(delay_id, now + delay);
        self.consumables.serum = Some((now, fp));
        crate::stats::Stats::inc(&self.stats.consumables);
        Ok(())
    }

    /// In a fight: use a potion or scroll if one is due. Returns true if one went out.
    pub(super) fn consumable_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.skills.as_ref().is_some_and(|b| b.busy()) || self.world.dead {
            return Ok(false);
        }
        let Some(brain) = self.brain.as_ref() else { return Ok(false) };
        let items = &brain.data().items;
        let target = match self.state {
            State::Attacking { target, .. } => Some(target),
            _ => None,
        };
        let level = self.world.stats.level as i32;
        // a monster at or above our level, or already hurt when it starts
        let hard_fight = target.and_then(|t| self.world.npcs.get(&t)).is_some_and(|n| n.info.level as i32 >= level || self.world.hp_percent() < 60);
        let st = &self.world.stats;
        let mp = if st.max_mp == 0 { 100 } else { st.mp * 100 / st.max_mp };
        let now = Instant::now();
        // (waiting outside a boss's areas we want our HP back, as with several on us)
        let attackers = if self.stance.out.is_some() { 3 } else { self.world.targeting_me(TARGETED_FRESH).count() };
        let p = &self.consumables;
        // (diseased: a potion heals nothing)
        let hp = if self.world.abnormals & DISEASE as u64 != 0 { 100 } else { self.world.hp_percent() };
        for kinds in wanted(hp, mp, uses_mana(self.class_now()), is_magical_class(self.class_now()), hard_fight, attackers) {
            if let [Consumable::Buff(b)] = kinds[..] {
                if p.buffed.get(&b).is_some_and(|t| t.elapsed() < BUFF_EVERY) {
                    continue;
                }
            }
            // the strongest one we have whose cooldown group is ready (scrolls: the highest level)
            let pick = self
                .world
                .inventory
                .iter()
                .filter(|(obj, _)| !self.world.equipped.contains_key(obj))
                .filter_map(|(obj, (item, _))| items.get(*item).map(|t| (*obj, t)))
                .filter_map(|(obj, t)| t.consumable().filter(|k| kinds.contains(k)).map(|k| (obj, t, k)))
                .filter(|(_, t, _)| p.ready_at.get(&t.use_delay_id).is_none_or(|r| now >= *r))
                .max_by_key(|(_, t, k)| if matches!(k, Consumable::Buff(_)) { t.level as u32 } else { potion_strength(&t.cname, t.level) });
            let Some((object_id, t, kind)) = pick else { continue };
            debug!(item = t.id, name = %t.name, ?kind, hp = self.world.hp_percent(), mp, attackers, "using a consumable");
            s.send(cm::use_item(object_id))?;
            let (delay_id, delay) = (t.use_delay_id, Duration::from_millis(t.use_delay_ms.max(1000) as u64));
            let p = &mut self.consumables;
            p.ready_at.insert(delay_id, now + delay);
            if let Consumable::Buff(b) = kind {
                p.buffed.insert(b, now);
            }
            crate::stats::Stats::inc(&self.stats.consumables);
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use aion_proto::game::types::Position;

    use super::*;

    /// Wind serums: none for a flight that our flight time lasts for; else the weakest that gets us there, when all of it
    /// fits, and any when there is hardly time left.
    #[test]
    fn when_to_drink_a_wind_serum() {
        let all = [12, 60, 36];
        assert_eq!(serum_due(&all, 60, 110, 50.0), None);
        assert_eq!(serum_due(&all, 60, 110, 90.0), Some(2));
        assert_eq!(serum_due(&all, 50, 110, 100.0), Some(1));
        // (none gets us all the way: the strongest that fits)
        assert_eq!(serum_due(&all, 50, 110, 140.0), Some(1));
        assert_eq!(serum_due(&all, 105, 110, 140.0), None);
        assert_eq!(serum_due(&[84], 20, 60, 40.0), None);
        assert_eq!(serum_due(&[84], 8, 60, 40.0), Some(0));
        assert_eq!(serum_due(&[], 1, 60, 40.0), None);
        // one of each kind a flight, never more than fits
        assert_eq!(serums_add([(false, 12), (false, 60), (true, 30), (true, 45)].into_iter(), 110), 105);
        assert_eq!((serums_add([(false, 84)].into_iter(), 60), serums_add(std::iter::empty(), 60)), (52, 0));
    }

    #[test]
    fn what_to_use() {
        let hp = vec![Consumable::Hp, Consumable::HpMp];
        let mp = vec![Consumable::Mp, Consumable::HpMp];
        assert!(wanted(80, 80, false, false, false, 1).is_empty());
        assert_eq!(wanted(20, 80, false, false, false, 1), vec![hp.clone()]);
        // melee bots don't drink mana
        assert!(wanted(80, 10, false, false, false, 1).is_empty());
        assert_eq!(wanted(80, 10, true, true, false, 1), vec![mp]);
        assert_eq!(wanted(80, 80, false, false, true, 1)[0], vec![Consumable::Buff(Buff::AttackSpeed)]);
        assert_eq!(wanted(80, 80, true, true, true, 1)[0], vec![Consumable::Buff(Buff::CastSpeed)]);
        // the shared cooldown is kept for HP when that is low, or soon will be
        assert_eq!(wanted(20, 10, true, true, false, 1), vec![hp]);
        assert!(wanted(50, 10, true, true, false, 1).is_empty());
        assert!(wanted(80, 10, true, true, false, 3).is_empty());
    }

    #[test]
    fn running_scrolls_are_for_walks() {
        for magical in [false, true] {
            assert!(!wanted(80, 80, magical, magical, true, 1).contains(&vec![Consumable::Buff(Buff::RunSpeed)]));
        }
        let world = || World::new(1, 210010000, Position::default());
        assert!(run_scroll_due(&world(), RUN_SCROLL_WALK));
        assert!(!run_scroll_due(&world(), RUN_SCROLL_WALK - 1.0), "too short a walk");
        let but = |change: fn(&mut World)| {
            let mut w = world();
            change(&mut w);
            run_scroll_due(&w, 1000.0)
        };
        assert!(!but(|w| w.dead = true));
        assert!(!but(|w| w.flying = true));
        assert!(!but(|w| w.on_transport = true));
        assert!(!but(|w| w.resting = true));
        assert!(!but(|w| w.attacked_by = Some((7, Instant::now()))));
        assert!(!but(|w| w.abnormals = 1 << 4), "rooted");
        assert!(but(|w| w.abnormals = DISEASE as u64), "sick, but free to read");
    }

    #[test]
    fn one_running_scroll_at_a_time() {
        let now = Instant::now();
        let on = |skill, ends| Effect { skill, level: 1, effector: 1, slot: 0, ends };
        let skills = SkillData::default();
        assert!(!sped_up(&skills, 9960, &[], now));
        assert!(!sped_up(&skills, 9960, &[on(1, None)], now));
        assert!(sped_up(&skills, 9960, &[on(1, None), on(9960, Some(now + Duration::from_secs(60)))], now));
        assert!(!sped_up(&skills, 9960, &[on(9960, Some(now))], now), "run out");
    }

    #[test]
    fn drink_earlier_with_more_attackers() {
        assert_eq!([0, 1, 2, 3, 6].map(hp_limit), [40, 40, 55, 70, 70]);
        assert!(wanted(50, 80, false, false, false, 1).is_empty());
        assert!(!wanted(50, 80, false, false, false, 2).is_empty());
        assert!(wanted(65, 80, false, false, false, 2).is_empty());
        assert!(!wanted(65, 80, false, false, false, 3).is_empty());
    }
}
