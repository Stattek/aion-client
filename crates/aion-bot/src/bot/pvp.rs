//! PvP odds: whether to fight a player of the other race who attacks us, or run.
//!
//! `--pvp` off (the default): bots never fight players. A bot a player hits runs (to guards of
//! its race, to its group, else away from the player) and, once no hit has landed for
//! `CLEAR_AFTER`, casts Return (else Escape) when the player is still about. Group members don't
//! join a fight against a player either.
//!
//! `--pvp` on: the odds decide. Our side is us, the group members on the map within
//! `ODDS_RADIUS` and the guards of our race within `GUARD_RADIUS`; theirs every enemy player
//! within `ODDS_RADIUS` (a gank pack joins in). A player's strength grows `LEVEL_STEP` times per
//! level above ours (the level comes from SM_PLAYER_INFO's tail; unknown counts as ours), times
//! its HP. Below `RUN_BELOW` we run, above `FIGHT_ABOVE` we fight, in between the last choice
//! holds. A run that reaches guards or the group may turn into a fight; one that finds no way
//! anywhere (cornered) or lasts `MAX_RUN` fights. In a party a player leads, the player decides:
//! bots fight while the leader is within `ODDS_RADIUS`.
//!
//! Server (`Player.isAggroIconTo`): the enemy byte of SM_PLAYER_INFO is set for players of the
//! other race (and in free-for-all events). Duel partners aren't flagged, so they are never
//! fought, and bots don't accept duels. Enemies are given the race opposite to ours, so a
//! same-race player in a free-for-all event can't be told from the other race.

use std::time::{Duration, Instant};

use aion_client::world::Npc;
use aion_client::{ClientError, Session};
use aion_proto::game::types::{Position, Race};
use tracing::info;

use super::{Bot, Goal, State};
use crate::stats::Stats;

/// Who counts for the odds: members and enemy players this close to us.
const ODDS_RADIUS: f32 = 30.0;
/// Guards this close fight with us.
const GUARD_RADIUS: f32 = 20.0;
/// A guard's strength against a player of our level.
const GUARD_POWER: f32 = 1.5;
/// Strength per level of difference.
const LEVEL_STEP: f32 = 1.3;
/// Our strength over theirs below which we run, and above which we fight again.
const RUN_BELOW: f32 = 0.45;
const FIGHT_ABOVE: f32 = 0.7;
/// Low on HP against a healthy attacker with odds below even: run.
const LOW_HP: u32 = 25;
const ATTACKER_HEALTHY: u8 = 60;
/// Guards this far away are worth running to.
const GUARD_REFUGE: f32 = 150.0;
/// Group members this far away (closer ones are already in the odds).
const MEMBER_REFUGE: (f32, f32) = (ODDS_RADIUS, 200.0);
/// Running away with nowhere to go: this far from the player.
const AWAY: f32 = 40.0;
/// Refuges closer than this are where we are already.
const HERE: f32 = 10.0;
/// No hit for this long while running: clear enough to cast Return.
const CLEAR_AFTER: Duration = Duration::from_secs(6);
/// The player out of sight, or this far away with no hit for `LOST_AFTER`: we got away.
const LOST_RANGE: f32 = 60.0;
const LOST_AFTER: Duration = Duration::from_secs(10);
/// With `--pvp`, a run that lasts this long ends in a fight.
const MAX_RUN: Duration = Duration::from_secs(60);
/// Stop this far from a guard or member.
const REFUGE_STOP: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Fight,
    Run,
}

/// Someone's strength in a fight: `LEVEL_STEP` per level above `my_level`, times HP. An unknown
/// level (0) counts as ours.
pub(super) fn power(level: u8, my_level: u8, hp_percent: u32) -> f32 {
    let level = if level == 0 { my_level } else { level };
    let diff = level as i32 - my_level as i32;
    LEVEL_STEP.powi(diff).clamp(0.2, 5.0) * hp_percent.min(100) as f32 / 100.0
}

/// Our side's strength over theirs (infinite with nobody against us).
pub(super) fn odds(ours: &[f32], theirs: &[f32]) -> f32 {
    let theirs: f32 = theirs.iter().sum();
    if theirs <= 0.0 {
        return f32::INFINITY;
    }
    ours.iter().sum::<f32>() / theirs
}

/// Fight or run, keeping `last` between the two thresholds.
pub(super) fn decide(last: Decision, odds: f32, my_hp: u32, attacker_hp: u8) -> Decision {
    if odds < RUN_BELOW || (my_hp < LOW_HP && attacker_hp > ATTACKER_HEALTHY && odds < 1.0) {
        Decision::Run
    } else if odds > FIGHT_ABOVE {
        Decision::Fight
    } else {
        last
    }
}

/// The whole choice: never a fight without `--pvp`; at a player leader's side always one;
/// else the odds (`decide`).
pub(super) fn choose(enabled: bool, leader_near: bool, last: Decision, odds: impl FnOnce() -> f32, my_hp: u32, attacker_hp: u8) -> Decision {
    if !enabled {
        Decision::Run
    } else if leader_near {
        Decision::Fight
    } else {
        decide(last, odds(), my_hp, attacker_hp)
    }
}

/// Fought for a group member: monsters, and enemy players only with `--pvp`.
pub(super) fn group_may_fight(info: &aion_proto::game::sm::NpcInfo, pvp: bool) -> bool {
    info.is_attackable() || (info.is_enemy_player() && pvp)
}

/// Guards of our race (`npc_templates.xml` tribe).
pub(super) fn guard_tribe(race: Race) -> &'static str {
    match race {
        Race::Elyos => "GUARD",
        Race::Asmodian => "GUARD_DARK",
    }
}

/// Where to run from a player at `from` when we are at `at`: directions away from it first,
/// then to the sides (never back towards it).
pub(super) fn away_points(at: Position, from: Position) -> Vec<Position> {
    let (dx, dy) = (at.x - from.x, at.y - from.y);
    let base = if dx.abs() + dy.abs() < 0.01 { 0.0 } else { dy.atan2(dx) };
    [0.0f32, 45.0, -45.0, 90.0, -90.0]
        .iter()
        .map(|deg| {
            let a = base + deg.to_radians();
            Position { x: at.x + AWAY * a.cos(), y: at.y + AWAY * a.sin(), ..at }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Refuge {
    Guard,
    Member,
    Away,
}

#[derive(Debug)]
struct Run {
    from: u32,
    since: Instant,
    /// Return or Escape cast during this run.
    returned: bool,
}

#[derive(Debug)]
pub(super) struct PvpPlan {
    /// `--pvp`: fight players when the odds are good.
    pub(super) enabled: bool,
    /// The last decision against this player (hysteresis).
    last: Option<(u32, Decision)>,
    run: Option<Run>,
    /// Cornered was logged for this player.
    cornered_logged: Option<u32>,
}

impl PvpPlan {
    pub(super) fn new(enabled: bool) -> Self {
        Self { enabled, last: None, run: None, cornered_logged: None }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
}

/// An enemy player, alive.
fn alive_enemy(n: &Npc) -> bool {
    n.info.is_enemy_player() && !n.dead && n.hp_percent > 0
}

impl Bot<'_> {
    /// The odds are good enough to start a fight.
    pub(super) fn pvp_favours_us(&self) -> bool {
        self.pvp_odds() > FIGHT_ABOVE
    }

    fn is_player(&self, id: u32) -> bool {
        self.world.npcs.get(&id).is_some_and(|n| n.info.is_enemy_player())
    }

    /// When an enemy player last hit us.
    fn player_hit_at(&self) -> Option<Instant> {
        self.world.attacked_by.filter(|(id, _)| self.is_player(*id)).map(|(_, t)| t)
    }

    /// Our strength over theirs around us now.
    fn pvp_odds(&self) -> f32 {
        let here = self.world.position;
        let me = self.my_level();
        let mut ours = vec![power(me, me, self.world.hp_percent())];
        if let Some(g) = &self.world.group {
            ours.extend(
                g.members
                    .values()
                    .filter(|m| m.info.object_id != self.world.me && m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id)
                    .filter(|m| m.info.position.distance(&here) <= ODDS_RADIUS)
                    .map(|m| power(m.info.level, me, m.hp_percent())),
            );
        }
        // (and the other bots on our siege: they join in, `siege`)
        ours.extend(self.siege_strength(ODDS_RADIUS).into_iter().map(|(level, hp)| power(level, me, hp)));
        let tribe = guard_tribe(self.race);
        let data = self.travel.as_ref().map(|t| &t.data);
        ours.extend(
            self.world
                .npcs
                .values()
                .filter(|n| !n.info.player && !n.dead && n.position.distance(&here) <= GUARD_RADIUS)
                .filter(|n| data.and_then(|d| d.quests.npc(n.info.template_id)).is_some_and(|t| t.tribe == tribe))
                .map(|n| GUARD_POWER * n.hp_percent.min(100) as f32 / 100.0),
        );
        let theirs: Vec<f32> = self
            .world
            .npcs
            .values()
            .filter(|n| alive_enemy(n) && n.position.distance(&here) <= ODDS_RADIUS)
            .map(|n| power(n.info.level, me, n.hp_percent as u32))
            .collect();
        odds(&ours, &theirs)
    }

    /// Fight `attacker` or run from it.
    pub(super) fn pvp_decision(&mut self, attacker: u32) -> Decision {
        // a player leads us: the player decides, we stay at their side
        let here = self.world.position;
        let leader_near = self.player_led()
            && self.world.group.as_ref().and_then(|g| g.members.get(&g.leader)).is_some_and(|m| {
                m.online && m.info.map_id == self.world.world_id && m.info.position.distance(&here) <= ODDS_RADIUS
            });
        let last = self.pvp.last.filter(|(id, _)| *id == attacker).map_or(Decision::Fight, |(_, d)| d);
        let attacker_hp = self.world.npcs.get(&attacker).map_or(100, |n| n.hp_percent);
        let mut odds = f32::NAN;
        let d = choose(self.pvp.enabled, leader_near, last, || { odds = self.pvp_odds(); odds }, self.world.hp_percent(), attacker_hp);
        if !self.pvp.enabled {
            return d;
        }
        if d != last {
            let n = self.world.npcs.get(&attacker);
            info!(
                player = attacker,
                level = n.map(|n| n.info.level),
                hp = attacker_hp,
                my_level = self.my_level(),
                my_hp = self.world.hp_percent(),
                odds,
                decision = ?d,
                "pvp odds changed"
            );
        }
        self.pvp.last = Some((attacker, d));
        d
    }

    /// `engage` asks this before going at a player: false when we run instead (the run is under
    /// way, or we hold where we are when there is nowhere to run and no fighting allowed).
    pub(super) fn pvp_gate(&mut self, s: &Session, id: u32) -> Result<bool, ClientError> {
        if !self.is_player(id) {
            return Ok(true);
        }
        match self.pvp_decision(id) {
            Decision::Fight => {
                self.pvp.run = None;
                Ok(true)
            }
            Decision::Run => Ok(!self.flee(s, id)? && self.pvp.enabled),
        }
    }

    /// Runs from `from`: to guards of our race, else to the group, else away. True when a run is
    /// under way (or, in the air, the way down); false when there is nowhere to go.
    fn flee(&mut self, s: &Session, from: u32) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.world.flying {
            // on foot only: down first (the run follows on the ground)
            if !matches!(self.state, State::Moving { .. }) {
                self.descend(s)?;
            }
            return Ok(true);
        }
        let Some(attacker) = self.world.npcs.get(&from).map(|n| n.position) else { return Ok(false) };
        let Some((to, stop, refuge)) = self.refuge(attacker) else {
            if self.pvp.cornered_logged != Some(from) {
                info!(player = from, at = ?self.world.position, pvp = self.pvp.enabled, "a player attacks us and there is nowhere to run");
                self.pvp.cornered_logged = Some(from);
            }
            if !self.pvp.enabled {
                self.state = State::Idle { until: now + Duration::from_secs(1) };
            }
            return Ok(false);
        };
        if self.pvp.run.as_ref().is_none_or(|r| r.from != from) {
            let n = self.world.npcs.get(&from);
            info!(
                player = from,
                level = n.map(|n| n.info.level),
                hp = n.map(|n| n.hp_percent),
                my_level = self.my_level(),
                my_hp = self.world.hp_percent(),
                ?refuge,
                pvp = self.pvp.enabled,
                "attacked by a player: running"
            );
            Stats::inc(&self.stats.pvp_runs);
            self.pvp.run = Some(Run { from, since: now, returned: false });
        }
        self.stop_moving(s)?;
        self.move_to(s, to, stop, Goal::Flee { from })?;
        Ok(matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }))
    }

    /// Where to run from a player at `attacker`, and how close to stop.
    fn refuge(&self, attacker: Position) -> Option<(Position, f32, Refuge)> {
        let here = self.world.position;
        let nav = self.nav_map();
        let reachable = |to: &Position| nav.as_ref().is_none_or(|nav| nav.find_path([here.x, here.y, here.z], [to.x, to.y, to.z]).is_some());
        let tribe = guard_tribe(self.race);
        let data = self.travel.as_ref().map(|t| &t.data);
        let mut guards: Vec<Position> = self
            .world
            .npcs
            .values()
            .filter(|n| !n.info.player && !n.dead && (HERE..=GUARD_REFUGE).contains(&n.position.distance(&here)))
            .filter(|n| data.and_then(|d| d.quests.npc(n.info.template_id)).is_some_and(|t| t.tribe == tribe))
            .map(|n| n.position)
            .collect();
        guards.sort_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)));
        if let Some(g) = guards.into_iter().take(3).find(reachable) {
            return Some((g, REFUGE_STOP, Refuge::Guard));
        }
        let mut members: Vec<Position> = self
            .world
            .group
            .as_ref()
            .map(|g| {
                g.members
                    .values()
                    .filter(|m| m.info.object_id != self.world.me && m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id)
                    .map(|m| m.info.position)
                    .filter(|p| (MEMBER_REFUGE.0..=MEMBER_REFUGE.1).contains(&p.distance(&here)))
                    .collect()
            })
            .unwrap_or_default();
        members.sort_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)));
        if let Some(m) = members.into_iter().take(3).find(reachable) {
            return Some((m, REFUGE_STOP, Refuge::Member));
        }
        away_points(here, attacker)
            .into_iter()
            .filter_map(|p| match &nav {
                None => Some(p),
                Some(nav) => [0.0f32, 6.0, -6.0, 12.0, -12.0].iter().find_map(|dz| nav.snap([p.x, p.y, p.z + dz])).map(|[x, y, z]| Position { x, y, z, heading: 0 }),
            })
            .find(reachable)
            .map(|p| (p, 0.0, Refuge::Away))
    }

    /// Every step, before the state's own logic: a run under way goes on, turns into a fight, a
    /// Return, or ends; a fight with a player may turn into a run. True when this step is taken.
    pub(super) fn pvp_tick(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if matches!(self.state, State::Dead { .. }) {
            self.pvp.run = None;
            return Ok(false);
        }
        let Some(run) = self.pvp.run.as_ref() else {
            // fighting a player: are the odds still good?
            if let State::Attacking { target, .. } = self.state {
                if self.is_player(target) && self.pvp_decision(target) == Decision::Run {
                    return self.flee(s, target);
                }
            }
            return Ok(false);
        };
        let (from, since, returned) = (run.from, run.since, run.returned);
        if matches!(self.state, State::Returning { .. }) {
            return Ok(false); // (`step_returning` stops it when we are hit)
        }
        let here = self.world.position;
        let attacker = self.world.npcs.get(&from).filter(|n| alive_enemy(n)).map(|n| n.position);
        let quiet = self.player_hit_at().is_none_or(|t| t.elapsed() >= CLEAR_AFTER);
        let lost = self.player_hit_at().is_none_or(|t| t.elapsed() >= LOST_AFTER);
        // (standing about without attacking any more: let it be)
        let left_alone = self.player_hit_at().is_none_or(|t| t.elapsed() >= 2 * LOST_AFTER);
        let fleeing = matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. });
        match attacker {
            None => return self.end_run(s, from, "the player is gone"),
            Some(p) if p.distance(&here) > LOST_RANGE && lost => return self.end_run(s, from, "got away"),
            Some(_) if left_alone && !fleeing => return self.end_run(s, from, "no longer attacked"),
            _ => {}
        }
        if self.pvp.enabled && (self.pvp_decision(from) == Decision::Fight || since.elapsed() >= MAX_RUN) {
            info!(player = from, ran_s = since.elapsed().as_secs(), "stopped running: fighting the player");
            self.pvp.run = None;
            self.pvp.last = Some((from, Decision::Fight));
            let p = attacker.unwrap_or(here);
            self.stop_moving(s)?;
            self.engage(s, from, p)?;
            return Ok(true);
        }
        // clear of hits with the player still about: home to the obelisk
        if quiet && !returned && self.pvp_return(s)? {
            if let Some(r) = self.pvp.run.as_mut() {
                r.returned = true;
            }
            Stats::inc(&self.stats.pvp_returns);
            return Ok(true);
        }
        // arrived (or stopped) and still being hit: on to the next refuge
        if !fleeing && !quiet {
            return self.flee(s, from);
        }
        // arrived and quiet: wait here for the player to go (`LOST_AFTER`)
        if !fleeing {
            self.state = State::Idle { until: now + Duration::from_millis(500) };
            return Ok(true);
        }
        Ok(false)
    }

    fn end_run(&mut self, s: &Session, from: u32, why: &str) -> Result<bool, ClientError> {
        info!(player = from, why, "stopped running");
        self.pvp.run = None;
        self.pvp.last = None;
        if matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }) {
            self.stop_moving(s)?;
            self.state = State::Idle { until: Instant::now() };
            return Ok(true);
        }
        Ok(false)
    }

    /// Return (else Escape) after a run, unless in an instance or at the bound obelisk already.
    fn pvp_return(&mut self, s: &Session) -> Result<bool, ClientError> {
        if self.travel.as_ref().is_some_and(|t| t.data.travel.is_instance(self.world.world_id)) || self.near_bind_point() {
            return Ok(false);
        }
        let Some(skill) = self.way_out_skill() else { return Ok(false) };
        self.cast_way_out(s, skill, "ran from a player")?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_by_level_and_hp() {
        assert_eq!(power(30, 30, 100), 1.0);
        assert_eq!(power(0, 30, 50), 0.5); // unknown level: ours
        assert!((power(31, 30, 100) - 1.3).abs() < 1e-5);
        assert_eq!(power(60, 30, 100), 5.0); // clamped
        assert_eq!(power(1, 30, 100), 0.2);
        assert_eq!(odds(&[1.0], &[]), f32::INFINITY);
        assert_eq!(odds(&[1.0, 1.0], &[1.0]), 2.0);
    }

    #[test]
    fn runs_from_far_above_fights_equals_and_keeps_its_choice_in_between() {
        let me = 30;
        // a player 5 levels above: 1 / 3.7 → run
        let o = odds(&[power(me, me, 100)], &[power(35, me, 100)]);
        assert_eq!(decide(Decision::Fight, o, 100, 100), Decision::Run);
        // our level: fight
        let o = odds(&[power(me, me, 100)], &[power(30, me, 100)]);
        assert_eq!(decide(Decision::Fight, o, 100, 100), Decision::Fight);
        // two of us against one 3 above: 2 / 2.2 → fight
        let o = odds(&[1.0, 1.0], &[power(33, me, 100)]);
        assert_eq!(decide(Decision::Run, o, 100, 100), Decision::Fight);
        // in between: the last choice holds
        assert_eq!(decide(Decision::Run, 0.6, 100, 100), Decision::Run);
        assert_eq!(decide(Decision::Fight, 0.6, 100, 100), Decision::Fight);
        // low HP against a healthy one: run even at fair-ish odds
        assert_eq!(decide(Decision::Fight, 0.9, 20, 90), Decision::Run);
        assert_eq!(decide(Decision::Fight, 0.9, 20, 40), Decision::Fight);
    }

    #[test]
    fn without_pvp_bots_never_fight_players() {
        let npc = |player| aion_proto::game::sm::NpcInfo { object_id: 1, template_id: 0, creature_type: 0, state: 0, position: Position::default(), hp_percent: 100, max_hp: 0, level: 30, player, creator: 0, speed: 0.0, attack_speed: 0 };
        for leader_near in [false, true] {
            assert_eq!(choose(false, leader_near, Decision::Fight, || 10.0, 100, 10), Decision::Run);
        }
        assert_eq!(choose(true, true, Decision::Run, || 0.1, 100, 100), Decision::Fight);
        assert_eq!(choose(true, false, Decision::Fight, || 0.1, 100, 100), Decision::Run);
        assert_eq!(choose(true, false, Decision::Run, || 2.0, 100, 100), Decision::Fight);
        // group members: monsters always, players only with the switch
        assert!(group_may_fight(&npc(false), false) && group_may_fight(&npc(false), true));
        assert!(!group_may_fight(&npc(true), false) && group_may_fight(&npc(true), true));
    }

    #[test]
    fn runs_away_from_the_player_never_towards_it() {
        let at = Position { x: 100.0, y: 100.0, z: 5.0, heading: 0 };
        let from = Position { x: 90.0, ..at };
        let points = away_points(at, from);
        assert_eq!(points.len(), 5);
        // straight away first
        assert!((points[0].x - 140.0).abs() < 1e-3 && (points[0].y - 100.0).abs() < 1e-3);
        for p in &points {
            assert!(p.distance(&from) >= at.distance(&from), "{p:?} goes back towards the player");
            assert!((p.distance(&at) - AWAY).abs() < 1e-3);
        }
        assert_eq!(guard_tribe(Race::Elyos), "GUARD");
        assert_eq!(guard_tribe(Race::Asmodian), "GUARD_DARK");
    }
}
