//! Our toggles besides the mantras (`Kind::Toggle`): which are on, and when they go off again.
//!
//! What is wanted when is in the client's `combat/toggles.rs`; here is what it goes by, and turning them off. On they
//! go like any other skill (`special`), but for those for a walk: these are instant, and go out while we walk.
//!
//! One that is on isn't cast again (`World::toggles`, by SM_SKILL_ACTIVATION), and one the server ended by itself (out of
//! mana, its time over, another shield) is simply off.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::{Choice, Context, Kind, Moment, SkillBook};
use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use tracing::debug;

use super::{Bot, Goal, State, FIGHT_FRESH};
use crate::stats::Stats;

/// `quests::class_name`'s order.
const TEMPLAR: u32 = 2;
/// Walking up to a monster, this far before it the walk is over (m).
const NEAR_FOE: f32 = 25.0;
/// Just arrived on a map: no cast while walking yet.
const ARRIVED: Duration = Duration::from_secs(2);
/// Nothing goes off sooner than this after its cast, nor is the server asked again sooner than `OFF_AGAIN`.
const LEAST_ON: Duration = Duration::from_secs(3);
const OFF_AGAIN: Duration = Duration::from_secs(2);
/// One that didn't come on is tried again this much later, twice as long each time, up to `RETRY_MOST`.
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MOST: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Default)]
pub(super) struct TogglesPlan {
    /// When we last cast each, and how often in a row it hasn't come on since.
    cast: HashMap<u16, (Instant, u32)>,
    /// When we last turned each off.
    off: HashMap<u16, Instant>,
    /// The last sign of a fight.
    fought: Option<Instant>,
    /// When we last walked.
    walked: Option<Instant>,
}

impl TogglesPlan {
    fn sent(&mut self, skill: u16, now: Instant) {
        let (at, tries) = self.cast.entry(skill).or_insert((now, 0));
        *at = now;
        *tries = tries.saturating_add(1);
    }

    /// Those are on.
    fn seen(&mut self, on: &[u16]) {
        for (_, tries) in self.cast.iter_mut().filter(|(skill, _)| on.contains(skill)).map(|(_, c)| c) {
            *tries = 0;
        }
    }

    fn held_back(&self, skill: u16, now: Instant) -> bool {
        self.cast.get(&skill).is_some_and(|&(at, tries)| tries > 0 && now.saturating_duration_since(at) < (RETRY * 2u32.pow((tries - 1).min(10))).min(RETRY_MOST))
    }

    fn may_end(&self, skill: u16, now: Instant) -> bool {
        let long_ago = |at: Instant, least: Duration| now.saturating_duration_since(at) >= least;
        self.cast.get(&skill).is_none_or(|&(at, _)| long_ago(at, LEAST_ON)) && self.off.get(&skill).is_none_or(|&at| long_ago(at, OFF_AGAIN))
    }
}

impl Bot<'_> {
    /// What is left of a walk on the ground (m); 0 when we stand, or are nearly at a monster.
    fn walk_left(&self) -> f32 {
        match &self.state {
            State::Moving { mover, goal } if !self.world.flying => match goal {
                Goal::Lure(_) | Goal::Dodge { .. } => 0.0,
                Goal::Attack(_) if mover.left() <= NEAR_FOE => 0.0,
                _ => mover.left().max(0.0),
            },
            _ => 0.0,
        }
    }

    /// At an enemy, or one is at us. Not on the run from one: then faster legs are what we want.
    fn fight_near(&self) -> bool {
        if matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }) {
            return false;
        }
        let hit = self.world.attacked_by.is_some_and(|(id, at)| at.elapsed() < FIGHT_FRESH && self.world.npcs.get(&id).is_some_and(|n| !n.dead));
        matches!(self.state, State::Attacking { .. }) || hit || self.world.targeting_me(FIGHT_FRESH).next().is_some()
    }

    /// Whether we are the one to hold the monsters: a tank in a party, and a Gladiator only without a Templar.
    fn holds_the_monsters(&self) -> bool {
        let templar = |g: &aion_client::world::Group| g.members.values().any(|m| m.online && m.info.class_id as u32 == TEMPLAR);
        self.in_party() && self.is_tank(self.world.me) && (self.class_now() == TEMPLAR || !self.world.group.as_ref().is_some_and(templar))
    }

    fn toggle_moment<'a>(&self, toggles: &'a [u16], on_me: &'a [u16]) -> Moment<'a> {
        let since = |at: Option<Instant>| at.map_or(Duration::MAX, |t| t.elapsed());
        Moment {
            toggles,
            on_me,
            abnormals: self.world.abnormals,
            mp: self.world.stats.mp,
            mp_percent: self.mp_percent(),
            hp_percent: self.world.hp_percent(),
            fight: self.fight_near(),
            calm: since(self.toggles.fought),
            hit_lately: false,
            tough: false,
            target_hp: 100,
            in_party: self.in_party(),
            tanking: self.holds_the_monsters(),
            walk: self.walk_left(),
            still: since(self.toggles.walked),
            resting: self.sitting(),
        }
    }

    /// A toggle to turn on now.
    pub(super) fn toggle_on(&self, book: &SkillBook, ctx: &Context) -> Option<Choice> {
        let m = self.toggle_moment(ctx.scene.toggles, ctx.on_me);
        let m = Moment {
            fight: m.fight || ctx.target_distance.is_some(),
            hit_lately: ctx.hit_lately,
            tough: ctx.tough || ctx.scene.pvp,
            target_hp: ctx.scene.target_hp,
            ..m
        };
        let now = Instant::now();
        book.toggle_choice(&m, &|skill| self.toggles.held_back(skill, now))
    }

    pub(super) fn toggle_sent(&mut self, choice: &Choice) {
        self.toggles.sent(choice.skill_id, Instant::now());
    }

    /// Off with those whose time is over, and on with one for the walk we are on.
    pub(super) fn toggles_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        // (a death ends them all)
        if self.world.dead {
            self.toggles = TogglesPlan::default();
            return Ok(());
        }
        let now = Instant::now();
        if self.walk_left() > 0.0 {
            self.toggles.walked = Some(now);
        }
        if self.fight_near() {
            self.toggles.fought = Some(now);
        }
        let on: Vec<u16> = self.world.toggles.iter().copied().collect();
        self.toggles.seen(&on);
        let Some(book) = self.skills.as_ref().filter(|b| !b.is_casting()) else { return Ok(()) };
        let on_me: Vec<u16> = self.world.effects.iter().map(|e| e.skill).collect();
        let m = self.toggle_moment(&on, &on_me);
        let over: Vec<(u16, String)> = book.toggles_over(&m).into_iter().filter(|t| self.toggles.may_end(t.id, now)).map(|t| (t.id, t.name.clone())).collect();
        let free = !self.sitting() && !self.world.held() && !self.world.on_transport && self.arrived_at.elapsed() >= ARRIVED;
        let choice = if m.walk > 0.0 && free { book.toggle_choice(&m, &|skill| self.toggles.held_back(skill, now)) } else { None };
        for (skill, name) in over {
            debug!(skill, name, mp = m.mp_percent, fight = m.fight, party = m.in_party, walk = m.walk, "toggle off");
            s.send(cm::toggle_off(skill))?;
            self.toggles.off.insert(skill, now);
        }
        if let Some(choice) = choice {
            debug!(skill = choice.skill_id, name = choice.name, mp = m.mp, walk = m.walk, kind = ?Kind::Toggle, "cast");
            s.send(cm::cast_spell(choice.skill_id, choice.level, self.world.me, choice.hit_time_ms))?;
            if let Some(book) = self.skills.as_mut() {
                book.on_sent(&choice);
            }
            self.toggle_sent(&choice);
            Stats::inc(&self.stats.casts);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_flipping() {
        let t = Instant::now();
        let at = |secs| t + Duration::from_secs(secs);
        let mut p = TogglesPlan::default();
        assert!(!p.held_back(3372, t) && p.may_end(3372, t));
        // cast, and it came on
        p.sent(3372, t);
        assert!(p.held_back(3372, at(1)) && !p.may_end(3372, at(1)));
        p.seen(&[3372]);
        assert!(!p.held_back(3372, at(1)) && p.may_end(3372, at(3)));
        p.off.insert(3372, at(3));
        assert!(!p.may_end(3372, at(4)) && p.may_end(3372, at(5)));
        // it didn't: later and later
        p.sent(2449, t);
        assert!(p.held_back(2449, at(4)) && !p.held_back(2449, at(5)));
        p.sent(2449, at(5));
        assert!(p.held_back(2449, at(14)) && !p.held_back(2449, at(15)));
        for _ in 0..40 {
            p.sent(2449, at(15));
        }
        assert!(p.held_back(2449, at(300)) && !p.held_back(2449, at(315)));
        assert!(!p.held_back(3372, at(15)), "each by itself");
    }
}
