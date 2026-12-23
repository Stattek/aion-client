//! Getting rid of soul sickness after a revive at the bind point (TODO 43).
//!
//! Server (`PlayerController.updateSoulSickness`): skill 8291, -30 % HP and MP and -50 % speed, longer
//! with every death since the last soul healing (up to ten). Of the 61 deaths next to an obelisk of
//! Beluslan on 2026-12-23, 47 were of bots still sick.
//!
//! A soul healer ends it (`DialogService`, RECOVERY): CM_DIALOG_SELECT 35 → with XP to win back
//! SM_QUESTION_WINDOW 160011 with the price → yes; without any it is free and done at once. It
//! also gives the lost XP back and sets the death count to 0. So: to a healer when we can spare the
//! price, the way is safe and we are there before the sickness is over anyway; else we sit at the
//! obelisk until it is, `WAIT_MOST` at most. That healer is never far (it must beat the wait), so the walk
//! is no job (`jobs`) but part of getting well, like resting.

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::QuestRace;
use aion_proto::game::cm::{self, dialog_action};
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::bind::can_spare;
use super::{Bot, Goal, State};

pub(super) const HEAL_QUESTION: u32 = 160011;
const SOUL_SICKNESS: u16 = 8291;
const KINAH: u32 = 182_400_001;
/// Waiting for the sickness to end, at most.
const WAIT_MOST: Duration = Duration::from_secs(5 * 60);
/// A healer has to be this much quicker than the wait.
const QUICKER: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(super) struct SoulHealPlan {
    /// Sick since we first looked (this death).
    since: Option<Instant>,
    /// What we decided: the healer, or to wait.
    healer: Option<(u32, Position)>,
    decided: bool,
}

impl SoulHealPlan {
    pub(super) fn died(&mut self) {
        *self = Self::default();
    }
}

/// The server's price for `lost` XP.
fn price(lost: u64) -> u64 {
    let factor = if lost < 1_000_000 { 0.25 - 0.000_000_15 * lost as f64 } else { 0.1 };
    (lost as f64 * factor) as u64
}

/// Whether a healer `way` metres off is worth it at `speed` with `left` of the sickness to go.
fn worth_the_way(way: f32, speed: f32, left: Duration) -> bool {
    Duration::from_secs_f32(way / speed.max(0.5)) + QUICKER < left
}

/// Whether to go on waiting, sick since `since`.
fn keep_waiting(since: Instant, now: Instant) -> bool {
    now.duration_since(since) < WAIT_MOST
}

impl Bot<'_> {
    pub(super) fn soul_sick(&self) -> bool {
        self.world.effects.iter().any(|e| e.skill == SOUL_SICKNESS)
    }

    /// How long the sickness lasts yet (`WAIT_MOST` when the server showed no end).
    fn sick_for(&self, now: Instant) -> Duration {
        self.world.effects.iter().filter(|e| e.skill == SOUL_SICKNESS).map(|e| e.left(now).unwrap_or(WAIT_MOST)).max().unwrap_or_default()
    }

    /// Sick: to a soul healer, or wait. Returns true when it took the turn.
    pub(super) fn soul_heal_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if !self.soul_sick() {
            if let Some(since) = self.soul_heal.since {
                info!(after_s = since.elapsed().as_secs(), "over the soul sickness");
            }
            self.soul_heal = SoulHealPlan::default();
            return Ok(false);
        }
        // (with a player we stay with the player; an instance or a quest timer doesn't wait)
        let instance = self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id));
        if self.player_led() || instance {
            return Ok(false);
        }
        let now = Instant::now();
        let since = *self.soul_heal.since.get_or_insert(now);
        if !keep_waiting(since, now) {
            return Ok(false);
        }
        if !self.soul_heal.decided {
            self.soul_heal.decided = true;
            self.soul_heal.healer = self.pick_soul_healer(now);
            let left_s = self.sick_for(now).as_secs();
            match self.soul_heal.healer {
                Some((npc, _)) => info!(npc, left_s, price = price(self.world.exp_recoverable), kinah = self.world.item_count(KINAH), "soul sick: to a soul healer"),
                None => info!(left_s, price = price(self.world.exp_recoverable), "soul sick: waiting until it is over"),
            }
        }
        if let Some((npc, spot)) = self.soul_heal.healer {
            let visible = self.world.nearest_with_template(&[npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
            match visible {
                Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::SoulHeal { object_id })?,
                None => self.move_to(s, spot, 3.0, Goal::SoulHeal { object_id: 0 })?,
            }
            if self.on_the_way() {
                return Ok(true);
            }
            debug!(npc, "no way to the soul healer: waiting instead");
            self.soul_heal.healer = None;
        }
        self.sit_down(s)?;
        self.state = State::Idle { until: now + Duration::from_secs(2) };
        Ok(true)
    }

    /// The nearest soul healer that beats the wait, on a safe way, if we can spare the price.
    fn pick_soul_healer(&mut self, now: Instant) -> Option<(u32, Position)> {
        if !can_spare(self.world.item_count(KINAH), price(self.world.exp_recoverable).min(u32::MAX as u64) as u32) {
            return None;
        }
        let data = &self.travel.as_ref()?.data.quests;
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let (map, here) = (self.world.world_id, self.world.position);
        let (speed, left) = (self.run_speed(), self.sick_for(now));
        let mut near: Vec<(u32, Position)> = data
            .npcs
            .iter()
            .filter(|(_, t)| t.heals_souls() && t.serves(race))
            .flat_map(|(&npc, _)| data.spots(npc, map).map(move |p| (npc, Position { x: p.x, y: p.y, z: p.z, heading: 0 })))
            .filter(|(_, p)| worth_the_way(p.distance(&here), speed, left))
            .collect();
        near.sort_by(|a, b| a.1.distance(&here).total_cmp(&b.1.distance(&here)));
        near.into_iter().take(3).find(|(_, p)| self.safe_walk_length(*p).is_some_and(|way| worth_the_way(way, speed, left)))
    }

    /// At the healer (`object_id` 0: only at its spot, look again).
    pub(super) fn arrive_at_soul_healer(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            let there = self.soul_heal.healer.is_some_and(|(npc, _)| self.world.nearest_with_template(&[npc], 30.0, &|_| true).is_some());
            if !there {
                warn!("no soul healer at its spawn spot");
                self.soul_heal.healer = None;
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        s.send(cm::show_dialog(object_id))?;
        Ok(State::SoulHealing { object_id, asked: false, since: now })
    }

    pub(super) fn on_soul_healer_page(&mut self, s: &Session, page_object: u32, page: u16) -> Result<(), ClientError> {
        if let State::SoulHealing { object_id, asked, since } = &mut self.state {
            if !*asked && page_object == *object_id && page != 0 {
                s.send(cm::dialog_select(*object_id, dialog_action::RECOVERY, 0, page, 0))?;
                *asked = true;
                *since = Instant::now();
            }
        }
        Ok(())
    }

    pub(super) fn on_soul_heal_question(&mut self, s: &Session, sender_id: u32) -> Result<(), ClientError> {
        let yes = matches!(self.state, State::SoulHealing { .. });
        debug!(yes, price = price(self.world.exp_recoverable), "soul healer's question");
        if yes {
            s.send(cm::question_response(HEAL_QUESTION, true, sender_id))?;
        }
        Ok(())
    }

    /// Healed (`soul_heal_step` notices), or no answer: then wait it out.
    pub(super) fn soul_healing_tick(&mut self, since: Instant) {
        if !self.soul_sick() {
            info!(kinah = self.world.item_count(KINAH), "healed by the soul healer");
            self.state = State::Idle { until: Instant::now() };
        } else if since.elapsed() > ANSWER_TIMEOUT {
            warn!("the soul healer didn't heal us: waiting instead");
            self.soul_heal.healer = None;
            self.state = State::Idle { until: Instant::now() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DialogService`: a quarter of the lost XP, less for more, a tenth from a million on.
    #[test]
    fn what_it_costs() {
        assert_eq!(price(0), 0);
        assert_eq!(price(100_000), 23_500);
        assert_eq!(price(1_000_000), 100_000);
        assert!(can_spare(100_000, price(100_000) as u32) && !can_spare(90_000, price(100_000) as u32));
    }

    /// Beluslan's obelisk at (1277, 839): the nearest healer is 700 m off, too far at half speed.
    #[test]
    fn healer_or_wait() {
        let left = Duration::from_secs(200);
        assert!(!worth_the_way(700.0, 3.66, Duration::from_secs(190)));
        assert!(worth_the_way(100.0, 3.66, left) && !worth_the_way(100.0, 3.66, Duration::from_secs(30)));
        let t0 = Instant::now();
        assert!(keep_waiting(t0, t0 + Duration::from_secs(299)) && !keep_waiting(t0, t0 + WAIT_MOST));
    }
}
