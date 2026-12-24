//! Leading a monster somewhere: some quests count an attack only where a certain NPC or place is
//! (`QuestScript::lure`; 24043's ashikar assaulters within 15 m of Sinjah, the nearest 85 m away). We make one
//! turn on us, walk to the place with it behind us, and fight it there.
//!
//! The server's rules (`AttackManager.checkGiveupDistance`): it goes home when we are over 50 m away, when it is
//! over 200 m from its spawn, after 20 s without a hit either way, and over 100 m from there after 10 s without
//! one from us. So we wait when it falls behind, and hit it now and then.
//! (2026-12-24: 541 killed them where they stood for five hours.)

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, Goal, State};
use crate::quests::{Brain, Task, LURE_FAR};

/// Its next hit is due this long after the last.
const HIT_EVERY: Duration = Duration::from_secs(7);
/// A hit that doesn't land takes this long at most.
const HIT_MOST: Duration = Duration::from_secs(3);
/// Not hit any more below this much HP (percent): it has to live until it is there.
const SPARE: u8 = 35;
/// We wait for it when it is this far behind, and have lost it this far off.
const BEHIND: f32 = 15.0;
const LOST: f32 = 45.0;
/// It counts this much inside the radius.
const INSIDE: f32 = 2.0;
/// The whole way takes at most this long.
const LURE_MOST: Duration = Duration::from_secs(150);
/// Below this much HP (percent) we fight it where we are.
const FIGHT_HP: u32 = 40;

#[derive(Debug, Clone, Copy)]
pub(super) struct Lured {
    target: u32,
    since: Instant,
    /// When we last hit it, and since when we are at it again, with its HP then.
    hit_at: Instant,
    hitting: Option<(Instant, u8)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Walk,
    Wait,
    Hit,
    /// It is there.
    Fight,
    Lost,
}

/// What to do with the monster `to_go` m from the place (which counts within `radius`), `behind` m from us,
/// with `hp` percent left, last hit `since_hit` ago; `there`: we are at the place.
fn step(to_go: f32, radius: f32, behind: f32, hp: u8, since_hit: Duration, there: bool) -> Step {
    if to_go <= radius - INSIDE {
        Step::Fight
    } else if behind > LOST {
        Step::Lost
    } else if since_hit >= HIT_EVERY && hp > SPARE {
        Step::Hit
    } else if there || behind > BEHIND {
        Step::Wait
    } else {
        Step::Walk
    }
}

impl Bot<'_> {
    /// The monster nearest to where it has to go, or their spawn spots from there outwards.
    pub(super) fn lure_task(&mut self, s: &Session, brain: &mut Brain, quest: u32, npcs: &[u32], to: Position) -> Result<bool, ClientError> {
        let max_level = self.my_level().saturating_add(2);
        let target = self
            .world
            .npcs
            .values()
            .filter(|n| npcs.contains(&n.info.template_id) && n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level)
            .filter(|n| !self.blacklisted(n.info.object_id) && n.position.distance_2d(&to) <= LURE_FAR && n.position.distance_2d(&self.world.position) <= 60.0)
            .min_by(|a, b| a.position.distance(&to).total_cmp(&b.position.distance(&to)))
            .map(|n| (n.info.object_id, n.position));
        if let Some((id, pos)) = target {
            self.engage(s, id, pos)?;
            return Ok(true);
        }
        let now = Instant::now();
        self.visited_spots.retain(|(_, t)| t.elapsed() < super::SPOT_MEMORY);
        let mut spots: Vec<Position> = npcs
            .iter()
            .flat_map(|n| brain.data().quests.spots(*n, self.world.world_id))
            .map(|p| Position { x: p.x, y: p.y, z: p.z, heading: 0 })
            .filter(|p| p.distance_2d(&to) <= LURE_FAR && p.distance_2d(&self.world.position) > 10.0)
            .filter(|p| !self.visited_spots.iter().any(|(v, _)| v.distance_2d(p) < 15.0))
            .collect();
        spots.sort_by(|a, b| a.distance(&to).total_cmp(&b.distance(&to)));
        for spot in spots.into_iter().take(3) {
            self.move_to(s, spot, 3.0, Goal::Reach { quest, npc: None })?;
            if self.on_the_way() {
                return Ok(true);
            }
            self.visited_spots.push((spot, now));
        }
        if !self.dares.refused {
            self.visited_spots.clear();
        }
        Ok(false)
    }

    /// The place of the monsters we are after, when they have to be led to one, and how near.
    fn lure_place(&self) -> Option<(Vec<u32>, Position, f32)> {
        let Some(Task::Kill { quest, npcs }) = &self.quest_task else { return None };
        let (to, radius) = self.brain.as_ref()?.lure_spot(&self.world, *quest)?;
        Some((npcs.clone(), to, radius))
    }

    /// Leads the monster that is at us to its place. True when that was this turn; false: go on as usual (also
    /// fighting it, once it is there).
    pub(super) fn lure_tick(&mut self, s: &Session) -> Result<bool, ClientError> {
        let ours = matches!(self.state, State::Attacking { .. } | State::Moving { goal: Goal::Lure(_) | Goal::Attack(_), .. } | State::Idle { .. });
        let Some((npcs, to, radius)) = self.lure_place().filter(|_| ours && !self.world.flying) else {
            self.lure = None;
            return Ok(false);
        };
        let now = Instant::now();
        // one that turned on us, or that we hit: off with it
        if self.lure.is_none() {
            let State::Attacking { target, .. } = self.state else { return Ok(false) };
            let Some(n) = self.world.npcs.get(&target).filter(|n| npcs.contains(&n.info.template_id) && !n.dead) else { return Ok(false) };
            if (n.hp_percent == 100 && !self.fighting_us(target)) || n.position.distance_2d(&to) > LURE_FAR {
                return Ok(false);
            }
            if n.position.distance(&to) > radius - INSIDE {
                info!(target, from_m = n.position.distance(&to) as i32, "leading a monster to where it counts");
            }
            self.lure = Some(Lured { target, since: now, hit_at: now, hitting: None });
        }
        let Some(mut l) = self.lure else { return Ok(false) };
        let me = self.world.position;
        let Some((at, hp)) = self.world.npcs.get(&l.target).filter(|n| !n.dead && n.hp_percent > 0).map(|n| (n.position, n.hp_percent)) else {
            self.lure = None;
            return Ok(false);
        };
        if self.world.hp_percent() < FIGHT_HP {
            debug!(target = l.target, "leading a monster: too hurt, fighting it here");
            self.lure = None;
            // (or the next turn would lead it on)
            self.quest_task = None;
            return Ok(false);
        }
        if self.skills.as_ref().is_some_and(|b| b.is_casting()) {
            return Ok(true);
        }
        if let Some((since, before)) = l.hitting {
            if hp >= before && since.elapsed() < HIT_MOST {
                return Ok(false);
            }
            (l.hitting, l.hit_at) = (None, now);
        }
        let there = me.distance_2d(&to) <= 3.0;
        let mut next = step(at.distance(&to), radius, at.distance(&me), hp, l.hit_at.elapsed(), there);
        if next != Step::Fight && l.since.elapsed() > LURE_MOST {
            next = Step::Lost;
        }
        self.lure = Some(l);
        match next {
            Step::Fight | Step::Hit => {
                if next == Step::Hit {
                    self.lure = Some(Lured { hitting: Some((now, hp)), ..l });
                }
                if !matches!(self.state, State::Attacking { target, .. } if target == l.target) {
                    self.stop_moving(s)?;
                    self.start_attacking(s, l.target)?;
                }
                Ok(false)
            }
            Step::Lost => {
                debug!(target = l.target, behind = at.distance(&me) as i32, "leading a monster: lost it");
                self.blacklist.insert(l.target, now);
                self.lure = None;
                self.stop_moving(s)?;
                self.state = State::Idle { until: now };
                Ok(true)
            }
            Step::Wait => {
                if matches!(self.state, State::Moving { .. }) {
                    self.stop_moving(s)?;
                }
                self.state = State::Idle { until: now + Duration::from_secs(1) };
                Ok(true)
            }
            Step::Walk => {
                if matches!(self.state, State::Moving { goal: Goal::Lure(_), .. }) {
                    return Ok(false);
                }
                self.move_to(s, to, 0.5, Goal::Lure(l.target))?;
                if !matches!(self.state, State::Moving { goal: Goal::Lure(_), .. }) {
                    debug!(target = l.target, "leading a monster: no way there");
                    self.blacklist.insert(l.target, now);
                    self.lure = None;
                }
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leads_it_there_alive() {
        let s = Duration::from_secs;
        assert_eq!(step(85.0, 15.0, 4.0, 90, s(1), false), Step::Walk);
        assert_eq!(step(60.0, 15.0, 20.0, 90, s(5), false), Step::Wait, "it falls behind");
        assert_eq!(step(60.0, 15.0, 20.0, 90, s(8), false), Step::Hit, "or it goes home");
        assert_eq!(step(60.0, 15.0, 5.0, 30, s(8), false), Step::Walk, "it must not die on the way");
        assert_eq!(step(20.0, 15.0, 20.0, 30, s(8), true), Step::Wait);
        assert_eq!(step(12.0, 15.0, 4.0, 30, s(1), false), Step::Fight);
        assert_eq!(step(60.0, 15.0, 50.0, 90, s(1), false), Step::Lost);
    }
}
