//! Groups: asking for help after repeated deaths (a recruitment on the group finder board, then
//! inviting the players who applied), answering other bots' recruitments, accepting invites, and
//! playing as a member: healing whoever is tanking, fighting what the leader fights, following it.
//!
//! The board is per race (`FindGroupService`): CM_FIND_GROUP 2 posts a recruitment, 0 lists them,
//! 6 posts an application, 4 lists the applications. Joining a group takes our entries down.
//! Invites: CM_INVITE_TO_GROUP by name → SM_QUESTION_WINDOW 60000 → CM_QUESTION_RESPONSE.
//! Members' HP and positions come from SM_GROUP_MEMBER_INFO (every 2 s while they move).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::SkillTarget;
use aion_client::{ClientError, Session, WorldEvent};
use aion_proto::game::cm::{self, find_group};
use aion_proto::game::sm::{Application, Recruitment};
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, Goal, State};
use crate::quests::Location;
use crate::Behavior;

/// This many deaths within `STRUGGLE_WINDOW` while solo: ask for a group.
const STRUGGLE_DEATHS: usize = 3;
const STRUGGLE_WINDOW: Duration = Duration::from_secs(20 * 60);
/// Group size a recruiter fills up to (itself included).
const GROUP_SIZE: usize = 3;
/// Applicants and recruitments within this many levels.
const LEVEL_SPREAD: i32 = 5;
/// A recruitment nobody answered is dropped after this long.
const RECRUIT_FOR: Duration = Duration::from_secs(15 * 60);
const APPLICATIONS_EVERY: Duration = Duration::from_secs(20);
/// Solo bots look at the board this often.
const BOARD_EVERY: Duration = Duration::from_secs(60);
/// An application without an invite is withdrawn after this long.
const APPLY_FOR: Duration = Duration::from_secs(3 * 60);
const RETRY_RECRUITMENT_AFTER: Duration = Duration::from_secs(10 * 60);
/// A member keeps within this distance of the leader.
const FOLLOW_DIST: f32 = 6.0;
/// Members under this HP % get healed; under `HEAL_URGENT` the lowest goes first.
const HEAL_BELOW: u32 = 75;
const HEAL_URGENT: u32 = 35;
/// A member's target or attacker counts for this long.
const FIGHT_FRESH: Duration = Duration::from_secs(8);
/// Leave a group whose leader has been offline this long.
const LEADER_GONE: Duration = Duration::from_secs(180);

/// What a member did on its turn.
pub(super) enum FollowerTurn {
    /// Fighting, or on the way to the leader.
    Busy,
    /// Next to the leader with nothing to fight: wait.
    WithLeader,
    /// The leader is offline or somewhere we can't get to: do our own things meanwhile.
    LeaderOutOfReach,
}

#[derive(Debug)]
pub(super) struct GroupPlan {
    deaths: Vec<Instant>,
    /// Our recruitment is up since.
    recruiting: Option<Instant>,
    /// Applied to this recruitment, since.
    applied: Option<(u32, Instant)>,
    /// Recruitments already tried.
    tried: HashMap<u32, Instant>,
    /// Applicants already invited.
    invited: HashMap<String, Instant>,
    next_board: Instant,
    leader_offline_since: Option<Instant>,
}

impl GroupPlan {
    /// `recruit_now`: post a recruitment right away (testing).
    pub(super) fn new(recruit_now: bool) -> Self {
        let now = Instant::now();
        Self {
            // as if it had died enough already
            deaths: if recruit_now { vec![now; STRUGGLE_DEATHS] } else { Vec::new() },
            recruiting: None,
            applied: None,
            tried: HashMap::new(),
            invited: HashMap::new(),
            next_board: now + Duration::from_secs(if recruit_now { 5 } else { 30 }),
            leader_offline_since: None,
        }
    }

    pub(super) fn died(&mut self) {
        self.deaths.push(Instant::now());
        self.deaths.retain(|t| t.elapsed() < STRUGGLE_WINDOW);
    }
}

fn level_fits(a: i32, b: i32) -> bool {
    (a - b).abs() <= LEVEL_SPREAD
}

impl Bot<'_> {
    fn grouping_allowed(&self) -> bool {
        matches!(self.behavior, Behavior::Quest | Behavior::Hunt)
    }

    /// A member, not the leader.
    pub(super) fn is_follower(&self) -> bool {
        self.world.group.as_ref().is_some_and(|g| g.leader != self.world.me)
    }

    /// Group events from the world.
    pub(super) fn on_group_event(&mut self, s: &Session, ev: WorldEvent) -> Result<(), ClientError> {
        match ev {
            WorldEvent::GroupInvite { inviter, code, sender_id } => {
                // accept invites from anyone (bots answering our recruitment, or players)
                let yes = self.world.group.is_none() && self.grouping_allowed();
                info!(%inviter, yes, "group invite");
                s.send(cm::question_response(code, yes, sender_id))?;
            }
            WorldEvent::GroupChanged => {
                let p = &mut self.group_plan;
                match &self.world.group {
                    Some(g) => {
                        p.applied = None;
                        if g.members.len() + 1 >= GROUP_SIZE {
                            p.recruiting = None;
                        }
                        let names: Vec<String> = g.members.values().filter_map(|m| m.info.name.clone()).collect();
                        info!(leader = g.leader == self.world.me, members = ?names, "group");
                    }
                    None => {
                        info!("left the group");
                        p.leader_offline_since = None;
                        if matches!(self.state, State::Moving { goal: Goal::Follow, .. }) {
                            self.state = State::Idle { until: Instant::now() };
                        }
                    }
                }
            }
            WorldEvent::Applications(list) => self.invite_applicants(s, &list)?,
            WorldEvent::Recruitments(list) => self.answer_recruitments(s, &list)?,
            _ => {}
        }
        Ok(())
    }

    fn invite_applicants(&mut self, s: &Session, list: &[Application]) -> Result<(), ClientError> {
        if self.group_plan.recruiting.is_none() {
            return Ok(());
        }
        let size = self.world.group.as_ref().map_or(1, |g| g.members.len() + 1);
        let level = self.world.stats.level as i32;
        let p = &mut self.group_plan;
        p.invited.retain(|_, t| t.elapsed() < Duration::from_secs(120));
        let fresh: Vec<&Application> =
            list.iter().filter(|a| a.player != self.world.me && level_fits(a.level as i32, level) && !p.invited.contains_key(&a.name)).collect();
        for a in fresh.into_iter().take(GROUP_SIZE.saturating_sub(size)) {
            info!(name = %a.name, level = a.level, "inviting applicant");
            s.send(cm::invite_to_group(&a.name))?;
            p.invited.insert(a.name.clone(), Instant::now());
        }
        Ok(())
    }

    fn answer_recruitments(&mut self, s: &Session, list: &[Recruitment]) -> Result<(), ClientError> {
        let p = &mut self.group_plan;
        if self.world.group.is_some() || p.recruiting.is_some() || p.applied.is_some() {
            return Ok(());
        }
        p.tried.retain(|_, t| t.elapsed() < RETRY_RECRUITMENT_AFTER);
        let level = self.world.stats.level as i32;
        let fits = |r: &&Recruitment| {
            r.id != self.world.me
                && (r.size as usize) < 6
                && level_fits(r.min_level as i32, level)
                && level_fits(r.max_level as i32, level)
                && !p.tried.contains_key(&r.id)
        };
        if let Some(r) = list.iter().find(fits) {
            info!(recruiter = %r.name, message = %r.message, "applying to a recruitment");
            s.send(find_group::apply(self.world.me, "Can help", self.class_id, self.world.stats.level.min(255) as u8))?;
            p.applied = Some((r.id, Instant::now()));
            p.tried.insert(r.id, Instant::now());
        }
        Ok(())
    }

    /// Board and membership timers; called every step.
    pub(super) fn group_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        if !self.grouping_allowed() {
            return Ok(());
        }
        let now = Instant::now();
        let me = self.world.me;
        if let Some(g) = &self.world.group {
            // a group whose leader stays offline is no use
            let leader_online = g.leader == me || g.members.get(&g.leader).is_some_and(|m| m.online);
            let p = &mut self.group_plan;
            match (leader_online, p.leader_offline_since) {
                (true, _) => p.leader_offline_since = None,
                (false, None) => p.leader_offline_since = Some(now),
                (false, Some(t)) if t.elapsed() > LEADER_GONE => {
                    info!("leader offline: leaving the group");
                    s.send(cm::leave_group(me))?;
                    p.leader_offline_since = None;
                }
                _ => {}
            }
            if g.leader != me || g.members.len() + 1 >= GROUP_SIZE {
                return Ok(());
            }
        }
        let p = &mut self.group_plan;
        p.deaths.retain(|t| t.elapsed() < STRUGGLE_WINDOW);
        match p.recruiting {
            Some(since) if since.elapsed() > RECRUIT_FOR => {
                info!("nobody answered the recruitment");
                p.recruiting = None;
                p.deaths.clear();
            }
            Some(_) if now >= p.next_board => {
                s.send(find_group::list_applications())?;
                p.next_board = now + APPLICATIONS_EVERY;
            }
            Some(_) => {}
            None if self.world.group.is_none() && p.deaths.len() >= STRUGGLE_DEATHS && self.behavior == Behavior::Quest => {
                let what = self.quest_task.as_ref().and_then(|t| self.brain.as_ref().map(|b| b.name(t.quest()).to_string()));
                let message = match what {
                    Some(q) => format!("Need help with {q}"),
                    None => "Need a group".to_string(),
                };
                info!(deaths = p.deaths.len(), %message, "dying too often: recruiting");
                if let Some((_, _)) = p.applied.take() {
                    s.send(find_group::withdraw(me))?;
                }
                s.send(find_group::recruit(me, &message))?;
                p.recruiting = Some(now);
                p.next_board = now + Duration::from_secs(10);
            }
            None if self.world.group.is_none() => {
                if let Some((_, since)) = p.applied {
                    if since.elapsed() > APPLY_FOR {
                        debug!("no invite: withdrawing the application");
                        s.send(find_group::withdraw(me))?;
                        p.applied = None;
                    }
                } else if now >= p.next_board {
                    s.send(find_group::list_recruitments())?;
                    p.next_board = now + BOARD_EVERY;
                }
            }
            None => {}
        }
        Ok(())
    }

    /// Heals the member taking the most damage (or anyone in danger), ourselves included.
    /// Returns true if a heal went out.
    pub(super) fn try_heal_group(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(g) = &self.world.group else { return Ok(false) };
        let Some(book) = self.skills.as_ref() else { return Ok(false) };
        if book.busy() || !book.has_friend_heal() {
            return Ok(false);
        }
        let here = self.world.position;
        // (object id, hp %, recent damage, distance)
        let mut wounded: Vec<(u32, u32, u32, f32)> = g
            .members
            .values()
            .filter(|m| m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id && m.hp_percent() < HEAL_BELOW)
            .map(|m| (m.info.object_id, m.hp_percent(), m.recent_damage(), m.info.position.distance(&here)))
            .filter(|w| w.3 < 40.0)
            .collect();
        if self.world.hp_percent() < HEAL_BELOW && !self.world.dead {
            wounded.push((self.world.me, self.world.hp_percent(), self.world.recent_damage(), 0.0));
        }
        let pick = if wounded.iter().any(|w| w.1 < HEAL_URGENT) {
            wounded.iter().min_by_key(|w| w.1)
        } else {
            // the tank: whoever lost the most HP lately
            wounded.iter().max_by_key(|w| (w.2, 100 - w.1))
        };
        let Some(&(target, hp, damage, distance)) = pick else { return Ok(false) };
        let me = target == self.world.me;
        let Some(choice) = book.choose_heal(self.world.stats.mp, distance, me) else { return Ok(false) };
        if choice.cast_ms > 0 {
            // moving cancels a cast
            self.stop_moving(s)?;
            if matches!(self.state, State::Moving { .. }) {
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(choice.cast_ms as u64 + 300) };
            }
        }
        let target_id = if choice.target == SkillTarget::Me { self.world.me } else { target };
        // the server casts at our selected target, not the id in CM_CASTSPELL (`useSkill` uses
        // `player.getTarget()`; TARGETORME falls back to us on an enemy): select the member first,
        // and the enemy again after the heal
        let enemy = match self.state {
            State::Attacking { target, .. } => Some(target),
            _ => self.world.target.filter(|t| self.world.npcs.contains_key(t)),
        };
        if self.world.target != Some(target_id) {
            s.send(cm::target_select(target_id, false))?;
            self.world.target = Some(target_id);
        }
        self.retarget = enemy.filter(|e| *e != target_id);
        debug!(skill = choice.skill_id, name = choice.name, target = target_id, hp, damage, "group heal");
        s.send(cm::cast_spell(choice.skill_id, choice.level, target_id, choice.hit_time_ms))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(&choice);
        }
        crate::stats::Stats::inc(&self.stats.casts);
        Ok(true)
    }

    /// An NPC a member fights or is hit by (the leader's target first), alive and in reach.
    pub(super) fn group_enemy(&self) -> Option<(u32, Position)> {
        let g = self.world.group.as_ref()?;
        let fresh = |t: &Option<(u32, Instant)>| t.filter(|(_, at)| at.elapsed() < FIGHT_FRESH).map(|(id, _)| id);
        let mut candidates: Vec<u32> = Vec::new();
        if let Some(leader) = g.members.get(&g.leader) {
            candidates.extend(fresh(&leader.target));
        }
        candidates.extend(g.members.values().filter_map(|m| fresh(&m.attacked_by)));
        candidates.extend(g.members.values().filter_map(|m| fresh(&m.target)));
        candidates.extend(fresh(&self.world.attacked_by));
        candidates.into_iter().find_map(|id| {
            let n = self.world.npcs.get(&id)?;
            (n.info.is_attackable() && !n.dead && n.hp_percent > 0 && !self.blacklisted(id) && n.position.distance(&self.world.position) < 40.0)
                .then_some((id, n.position))
        })
    }

    /// A member's turn: fight with the group, else stay with the leader (travelling to its map
    /// if it is elsewhere).
    pub(super) fn follower_step(&mut self, s: &Session) -> Result<FollowerTurn, ClientError> {
        if let Some((id, pos)) = self.group_enemy() {
            debug!(target = id, "assisting the group");
            self.engage(s, id, pos)?;
            return Ok(FollowerTurn::Busy);
        }
        let Some(leader) = self.world.group.as_ref().and_then(|g| g.members.get(&g.leader)).filter(|m| m.online).map(|m| m.info.clone()) else {
            return Ok(FollowerTurn::LeaderOutOfReach);
        };
        if leader.map_id != self.world.world_id {
            let Some(brain) = self.brain.take() else { return Ok(FollowerTurn::LeaderOutOfReach) };
            let r = match brain.route(&self.world, &[leader.map_id]) {
                Some((npc, hop)) => {
                    debug!(map = leader.map_id, npc, "travelling to the leader's map");
                    self.go(s, &brain, 0, npc, Location::Travel { npc, hop }, |object_id| (Goal::Hop { object_id, hop, quest: 0 }, 1.5))
                }
                None => Ok(false),
            };
            self.brain = Some(brain);
            return Ok(if r? { FollowerTurn::Busy } else { FollowerTurn::LeaderOutOfReach });
        }
        if leader.position.distance(&self.world.position) > FOLLOW_DIST {
            debug!(distance = leader.position.distance(&self.world.position), "following the leader");
            self.move_to(s, leader.position, FOLLOW_DIST / 2.0, Goal::Follow)?;
            if matches!(self.state, State::Moving { .. }) {
                return Ok(FollowerTurn::Busy);
            }
            // no path to the leader (it flies, or is across a gap)
            return Ok(FollowerTurn::LeaderOutOfReach);
        }
        Ok(FollowerTurn::WithLeader)
    }
}
