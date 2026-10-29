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
use rand::Rng;
use tracing::{debug, info};

use super::{Bot, Goal, State};
use crate::coord::{Want, COORD};
use crate::quests::{Brain, Location, Task};
use crate::Behavior;

/// This many deaths within `STRUGGLE_WINDOW` while solo: recruit at once instead of looking
/// at the board first.
const STRUGGLE_DEATHS: usize = 3;
const STRUGGLE_WINDOW: Duration = Duration::from_secs(20 * 60);
/// The server's group size (itself included).
const GROUP_SIZE: usize = 6;
/// Applicants and recruitments within this many levels.
const LEVEL_SPREAD: i32 = 3;
/// A solo recruitment nobody answered is dropped after this long.
const RECRUIT_FOR: Duration = Duration::from_secs(15 * 60);
const APPLICATIONS_EVERY: Duration = Duration::from_secs(20);
/// Solo bots look at the board this often (recruiters too, for the tie-break).
const BOARD_EVERY: Duration = Duration::from_secs(60);
/// A leader of a group that isn't full posts its recruitment again this often (joining a
/// group takes the solo recruitment down).
const REPOST_EVERY: Duration = Duration::from_secs(120);
/// An application without an invite is withdrawn after this long.
const APPLY_FOR: Duration = Duration::from_secs(3 * 60);
const RETRY_RECRUITMENT_AFTER: Duration = Duration::from_secs(10 * 60);
/// A member keeps within this distance of the leader.
const FOLLOW_DIST: f32 = 6.0;
/// The leader waits (at most `WAIT_FOR_GROUP`) for members on its map farther than this.
const GROUP_SPREAD: f32 = 30.0;
const WAIT_FOR_GROUP: Duration = Duration::from_secs(30);
/// Members under this HP % get healed; under `HEAL_URGENT` the lowest goes first.
const HEAL_BELOW: u32 = 75;
const HEAL_URGENT: u32 = 35;
/// A member's target or attacker counts for this long.
const FIGHT_FRESH: Duration = Duration::from_secs(8);
/// Leave a group whose leader has been offline this long.
const LEADER_GONE: Duration = Duration::from_secs(180);

/// A member's own goal this close to it is done while the group stands nearby.
const OWN_GOAL_NEARBY: f32 = 25.0;

/// What a bot in a group does this turn.
pub(super) enum GroupTurn {
    /// Moving, fighting or waiting: nothing more this turn.
    Busy,
    /// Do our own quest tasks (we drive, or our goal is close by).
    Drive,
    /// Not coordinated right now (no group, the guide can't be reached): play on our own.
    Free,
}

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
    /// Our recruitment is up since (solo), or we keep one up as leader.
    recruiting: Option<Instant>,
    /// Applied to this recruitment, since.
    applied: Option<(u32, Instant)>,
    /// Recruitments already tried.
    tried: HashMap<u32, Instant>,
    /// Applicants already invited.
    invited: HashMap<String, Instant>,
    next_board: Instant,
    next_applications: Instant,
    next_repost: Instant,
    leader_offline_since: Option<Instant>,
    /// The leader has been waiting for its members since.
    waiting_since: Option<Instant>,
    /// Our character name (our own entries on the board carry it).
    name: String,
    /// The group we are in (to leave the coordinator when it ends).
    group_id: Option<u32>,
    next_touch: Instant,
}

impl GroupPlan {
    /// `recruit_now`: post a recruitment right away (testing).
    pub(super) fn new(recruit_now: bool, name: String) -> Self {
        let now = Instant::now();
        // spread the first board look so bots that log in together don't all recruit at once
        let first = if recruit_now { 5 } else { rand::thread_rng().gen_range(5..30) };
        Self {
            // as if it had died enough already
            deaths: if recruit_now { vec![now; STRUGGLE_DEATHS] } else { Vec::new() },
            recruiting: None,
            applied: None,
            tried: HashMap::new(),
            invited: HashMap::new(),
            next_board: now + Duration::from_secs(first),
            next_applications: now,
            next_repost: now + REPOST_EVERY,
            leader_offline_since: None,
            waiting_since: None,
            group_id: None,
            next_touch: now,
            name,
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

/// The map a bot's board text names (`… @<mapId>`); players' texts usually name none.
fn map_of(message: &str) -> Option<u32> {
    let (_, rest) = message.rsplit_once('@')?;
    rest.trim().parse().ok()
}

/// A recruitment we could join: not ours, room left, its levels near ours, and our map (when
/// it names one).
fn recruitment_fits(r: &Recruitment, me: u32, my_name: &str, level: i32, map: u32) -> bool {
    r.id != me
        && r.name != my_name
        && (r.size as usize) < GROUP_SIZE
        && level_fits(r.min_level as i32, level)
        && level_fits(r.max_level as i32, level)
        && map_of(&r.message).is_none_or(|m| m == map)
}

/// The recruitment to join: groups before solo recruiters, bigger ones first, then the lowest id.
fn best<'a>(rs: impl Iterator<Item = &'a Recruitment>) -> Option<&'a Recruitment> {
    rs.max_by_key(|r| (!r.solo, r.size, std::cmp::Reverse(r.id)))
}

/// An applicant to invite: near our level, and on our map (when the text names one).
fn applicant_fits(a: &Application, me: u32, level: i32, map: u32) -> bool {
    a.player != me && level_fits(a.level as i32, level) && map_of(&a.message).is_none_or(|m| m == map)
}

impl Bot<'_> {
    fn grouping_allowed(&self) -> bool {
        matches!(self.behavior, Behavior::Quest | Behavior::Hunt)
    }

    /// The member we follow now: the group's quest driver, or a player leading the group.
    fn guide_id(&self) -> Option<u32> {
        let g = self.world.group.as_ref()?;
        self.guide.filter(|d| *d != self.world.me && g.members.contains_key(d))
    }

    /// Our next quest goal, for the group's coordination.
    fn my_want(&mut self) -> Option<Want> {
        let mut brain = self.brain.take()?;
        let task = brain.next_task(&self.world);
        let at = task.as_ref().and_then(|t| self.task_position(&brain, t));
        self.brain = Some(brain);
        let (task, at) = (task?, at?);
        let quest = task.quest();
        let progress = self.world.quest(quest).map_or(0, |q| (q.status as u64) << 32 | q.vars as u64);
        let quests = self.world.quests.keys().copied().collect();
        Some(Want { quest, map: self.world.world_id, at, progress, quests })
    }

    /// Where a task takes us on this map (our own position for tasks done on the spot).
    fn task_position(&self, brain: &Brain, task: &Task) -> Option<Position> {
        let npcs: Vec<u32> = match task {
            Task::Talk { npc, .. } | Task::Approach { npc, .. } | Task::Travel { npc, .. } => vec![*npc],
            Task::Kill { npcs, .. } | Task::Use { npcs, .. } | Task::Gather { npcs, .. } | Task::Buy { npcs, .. } => npcs.clone(),
            Task::Visit { at, .. } => return Some(*at),
            _ => return Some(self.world.position),
        };
        let here = self.world.position;
        npcs.iter()
            .filter_map(|&n| match brain.locate(&self.world, n)? {
                Location::Visible { position, .. } | Location::Spot(position) => Some(position),
                Location::Travel { npc, .. } => match brain.locate(&self.world, npc)? {
                    Location::Visible { position, .. } | Location::Spot(position) => Some(position),
                    Location::Travel { .. } => None,
                },
            })
            .min_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)))
    }

    /// In a group: who drives our quests now, and what we do this turn.
    pub(super) fn group_turn(&mut self, s: &Session) -> Result<GroupTurn, ClientError> {
        let Some((gid, leader, mut members)) = self.world.group.as_ref().map(|g| (g.id, g.leader, g.members.keys().copied().collect::<Vec<u32>>())) else {
            self.guide = None;
            return Ok(GroupTurn::Free);
        };
        let me = self.world.me;
        members.push(me);
        let want = if self.behavior == Behavior::Quest { self.my_want() } else { None };
        let (want_quest, want_near) = (
            want.as_ref().map(|w| w.quest),
            want.as_ref().is_some_and(|w| w.map == self.world.world_id && w.at.distance(&self.world.position) <= OWN_GOAL_NEARBY),
        );
        COORD.post(gid, me, want);
        // a group led by a player follows the player; among bots, the coordinator decides
        let driver = if leader == me || COORD.is_bot(gid, leader) { COORD.driver(gid, &members).or(Some(leader)) } else { Some(leader) };
        if driver == Some(me) {
            if self.guide.is_some() {
                info!(quest = want_quest, "driving the group's quests");
            }
            self.guide = None;
            if self.wait_for_group() {
                self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
                return Ok(GroupTurn::Busy);
            }
            return Ok(GroupTurn::Drive);
        }
        if self.guide != driver {
            debug!(driver = ?driver, "following the group's driver");
        }
        self.guide = driver;
        Ok(match self.follower_step(s)? {
            FollowerTurn::Busy => GroupTurn::Busy,
            FollowerTurn::WithLeader => {
                // the group is here: do our own goal if it is close (a hand-in, an object nearby)
                if want_near {
                    GroupTurn::Drive
                } else {
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(800) };
                    GroupTurn::Busy
                }
            }
            FollowerTurn::LeaderOutOfReach => GroupTurn::Free,
        })
    }

    fn group_size(&self) -> usize {
        self.world.group.as_ref().map_or(1, |g| g.members.len() + 1)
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
                let size = self.group_size();
                let leader = self.world.is_leader();
                let p = &mut self.group_plan;
                match &self.world.group {
                    Some(g) => {
                        p.applied = None;
                        p.group_id = Some(g.id);
                        // a member stops recruiting; a leader keeps filling up to six, posting
                        // again right away (forming the group took the solo recruitment down)
                        if !leader || size >= GROUP_SIZE {
                            p.recruiting = None;
                        } else if p.recruiting.is_some() && p.next_repost > Instant::now() + Duration::from_secs(2) {
                            p.next_repost = Instant::now() + Duration::from_secs(2);
                        }
                        let names: Vec<String> = g.members.values().filter_map(|m| m.info.name.clone()).collect();
                        info!(leader, members = ?names, "group");
                    }
                    None => {
                        info!("left the group");
                        if let Some(id) = p.group_id.take() {
                            COORD.leave(id, self.world.me);
                        }
                        self.guide = None;
                        let p = &mut self.group_plan;
                        p.leader_offline_since = None;
                        p.recruiting = None;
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
        let size = self.group_size();
        let (me, level, map) = (self.world.me, self.world.stats.level as i32, self.world.world_id);
        let p = &mut self.group_plan;
        p.invited.retain(|_, t| t.elapsed() < Duration::from_secs(120));
        let fresh: Vec<&Application> = list.iter().filter(|a| applicant_fits(a, me, level, map) && !p.invited.contains_key(&a.name)).collect();
        for a in fresh.into_iter().take(GROUP_SIZE.saturating_sub(size)) {
            info!(name = %a.name, level = a.level, "inviting applicant");
            s.send(cm::invite_to_group(&a.name))?;
            p.invited.insert(a.name.clone(), Instant::now());
        }
        Ok(())
    }

    /// Solo: join a fitting recruitment, or recruit ourselves when there is none. A solo
    /// recruiter that sees another fitting recruitment from a bot with a lower object id joins that
    /// one instead, so two small groups don't form side by side.
    fn answer_recruitments(&mut self, s: &Session, list: &[Recruitment]) -> Result<(), ClientError> {
        if self.world.group.is_some() || self.group_plan.applied.is_some() {
            return Ok(());
        }
        let (me, level, map) = (self.world.me, self.world.stats.level as i32, self.world.world_id);
        let class = self.class_now() as u8;
        let p = &mut self.group_plan;
        p.tried.retain(|_, t| t.elapsed() < RETRY_RECRUITMENT_AFTER);
        let fits = |r: &&Recruitment| recruitment_fits(r, me, &p.name, level, map) && !p.tried.contains_key(&r.id);
        // groups first (largest), then other solo recruiters
        let pick = match p.recruiting {
            // already recruiting: defer to an existing group, or a solo recruiter with a lower id
            Some(_) => best(list.iter().filter(fits).filter(|r| !r.solo || r.id < me)),
            None => best(list.iter().filter(fits)),
        };
        match pick {
            Some(r) => {
                if p.recruiting.take().is_some() {
                    debug!(other = %r.name, "joining another recruitment instead of ours");
                    s.send(find_group::remove_recruitment(me))?;
                }
                info!(recruiter = %r.name, message = %r.message, "applying to a recruitment");
                s.send(find_group::apply(me, &format!("Can help @{map}"), class, level.clamp(1, 255) as u8))?;
                p.applied = Some((r.id, Instant::now()));
                p.tried.insert(r.id, Instant::now());
            }
            None if p.recruiting.is_none() => {
                info!("no group to join: recruiting");
                s.send(find_group::recruit(me, &format!("Group up @{map}")))?;
                p.recruiting = Some(Instant::now());
                p.next_applications = Instant::now() + Duration::from_secs(10);
            }
            None => {}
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
        let map = self.world.world_id;
        let size = self.group_size();
        if let Some(g) = &self.world.group {
            // our quest goal stays posted while we are busy (it is recomputed between tasks)
            if now >= self.group_plan.next_touch {
                COORD.touch(g.id, me);
                self.group_plan.next_touch = now + Duration::from_secs(10);
            }
            // a group whose leader stays offline is no use
            let leader_online = g.leader == me || g.members.get(&g.leader).is_some_and(|m| m.online);
            let leader = g.leader == me;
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
            // a leader fills the group up to six: the recruitment again (as the group), applications
            if leader && size < GROUP_SIZE {
                if now >= p.next_repost {
                    s.send(find_group::recruit(me, &format!("Group up @{map}")))?;
                    p.recruiting = Some(now);
                    p.next_repost = now + REPOST_EVERY;
                }
                if p.recruiting.is_some() && now >= p.next_applications {
                    s.send(find_group::list_applications())?;
                    p.next_applications = now + APPLICATIONS_EVERY;
                }
            }
            return Ok(());
        }
        let p = &mut self.group_plan;
        p.deaths.retain(|t| t.elapsed() < STRUGGLE_WINDOW);
        if let Some(since) = p.recruiting {
            if since.elapsed() > RECRUIT_FOR {
                info!("nobody answered the recruitment");
                s.send(find_group::remove_recruitment(me))?;
                p.recruiting = None;
                p.next_board = now + BOARD_EVERY;
                return Ok(());
            }
            if now >= p.next_applications {
                s.send(find_group::list_applications())?;
                p.next_applications = now + APPLICATIONS_EVERY;
            }
        } else if let Some((_, since)) = p.applied {
            if since.elapsed() > APPLY_FOR {
                debug!("no invite: withdrawing the application");
                s.send(find_group::withdraw(me))?;
                p.applied = None;
            }
            return Ok(());
        } else if p.deaths.len() >= STRUGGLE_DEATHS {
            // dying a lot: recruit right away
            let what = self.quest_task.as_ref().and_then(|t| self.brain.as_ref().map(|b| b.name(t.quest()).to_string()));
            let message = match what {
                Some(q) => format!("Need help with {q} @{map}"),
                None => format!("Need a group @{map}"),
            };
            info!(deaths = p.deaths.len(), %message, "dying too often: recruiting");
            s.send(find_group::recruit(me, &message))?;
            p.recruiting = Some(now);
            p.next_applications = now + Duration::from_secs(10);
            return Ok(());
        }
        // solo (recruiting or not): look at the board
        let p = &mut self.group_plan;
        if now >= p.next_board {
            s.send(find_group::list_recruitments())?;
            p.next_board = now + BOARD_EVERY;
        }
        Ok(())
    }

    /// The driver waits for members that fell behind on its map (at most `WAIT_FOR_GROUP`).
    pub(super) fn wait_for_group(&mut self) -> bool {
        let Some(g) = self.world.group.as_ref().filter(|_| self.guide.is_none()) else {
            self.group_plan.waiting_since = None;
            return false;
        };
        let here = self.world.position;
        let behind = g.members.values().any(|m| m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id && m.info.position.distance(&here) > GROUP_SPREAD);
        let p = &mut self.group_plan;
        match (behind, p.waiting_since) {
            (false, _) => {
                p.waiting_since = None;
                false
            }
            (true, None) => {
                debug!("waiting for the group");
                p.waiting_since = Some(Instant::now());
                true
            }
            (true, Some(t)) if t.elapsed() < WAIT_FOR_GROUP => true,
            // waited long enough: go on (and wait again later only after they caught up)
            (true, Some(_)) => false,
        }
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
        if let Some(guide) = self.guide_id().or(Some(g.leader)).and_then(|d| g.members.get(&d)) {
            candidates.extend(fresh(&guide.target));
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
        let guide = self.guide_id();
        let Some(leader) = guide.and_then(|d| self.world.group.as_ref()?.members.get(&d)).filter(|m| m.online).map(|m| m.info.clone()) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: u32, message: &str, size: u8, min: u8, max: u8) -> Recruitment {
        Recruitment { id, solo: size == 1, message: message.into(), name: format!("r{id}"), size, min_level: min, max_level: max }
    }

    #[test]
    fn board_decisions() {
        assert_eq!(map_of("Group up @220010000"), Some(220010000));
        assert_eq!(map_of("Need help with Rae @210010000"), Some(210010000));
        assert_eq!(map_of("LFG anyone"), None);
        let map = 220010000;
        // same map, levels within 3, room left
        assert!(recruitment_fits(&rec(5, "Group up @220010000", 2, 7, 9), 1, "me", 8, map));
        assert!(!recruitment_fits(&rec(5, "Group up @210010000", 2, 7, 9), 1, "me", 8, map));
        assert!(!recruitment_fits(&rec(5, "Group up @220010000", 2, 4, 9), 1, "me", 8, map));
        assert!(!recruitment_fits(&rec(5, "Group up @220010000", 6, 8, 8), 1, "me", 8, map));
        assert!(!recruitment_fits(&rec(1, "Group up @220010000", 1, 8, 8), 1, "me", 8, map));
        // our own group's recruitment (team id, our name)
        assert!(!recruitment_fits(&rec(77, "Group up @220010000", 3, 8, 8), 1, "r77", 8, map));
        // a player's recruitment without a map: levels only
        assert!(recruitment_fits(&rec(5, "LFG", 3, 6, 9), 1, "me", 8, map));
        let app = |player, message: &str, level| Application { player, message: message.into(), name: format!("a{player}"), class_id: 9, level };
        assert!(applicant_fits(&app(7, "Can help @220010000", 10), 1, 8, map));
        assert!(!applicant_fits(&app(7, "Can help @220010000", 12), 1, 8, map));
        assert!(!applicant_fits(&app(7, "Can help @210010000", 8), 1, 8, map));
    }
}
