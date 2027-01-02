//! Getting away at once (`Kind::Leap`, `Kind::Speed`), and flight time back (`Kind::Wings`).
//!
//! In a fight a caster leaps off what hits it in melee (`leap_away`, in the turn). On the run from a player
//! (`Goal::Flee`) faster legs come first, then a leap along the way (`getaway_tick`, every step). Out of an area attack
//! there is no time to run from, any leap will do (`leap_out`, from `dodge`).
//!
//! The server takes the leap by our heading in the last CM_MOVE and tells us where we are in the cast's result
//! (`World::dashed`, then `moved_by_server`). Until then we send no move at all (`leaping`): it would put us back.

use std::cell::Cell;
use std::time::{Duration, Instant};

use aion_client::combat::{Choice, Context, Kind, Means, SkillBook, Way, ROOTED, SNARED};
use aion_client::{ClientError, Session};
use aion_data::skills::Leap;
use aion_proto::game::cm::{self, move_type};
use aion_proto::game::types::Position;
use tracing::debug;

use super::{path_len, ranged_class, Bot, Goal, State};
use crate::stats::Stats;

/// The server's answer to a leap comes within this; then we count it as refused.
const ANSWER: Duration = Duration::from_millis(800);
/// Landed this far (m) from where we leapt.
const LEAPT: f32 = 1.0;
/// Something this near hits us in melee.
const MELEE_NEAR: f32 = 6.0;
/// A caster leaps off it below this much HP (percent), or when it can't walk off.
const HURT: u32 = 60;
/// About to die: also what costs more (`Way::last_resort`).
const DYING: u32 = 15;
/// What turned on us longer ago isn't on us any more.
const ON_US: Duration = Duration::from_secs(10);
/// A leap brings at least this much more distance from the nearest of them.
const GAIN: f32 = 5.0;
/// More distance than this is worth nothing.
const FAR_ENOUGH: f32 = 25.0;
/// So many landing points are looked at on the navmesh.
const LOOKED_AT: usize = 12;
/// A chaser farther off than this needs no leap …
const LEAP_WITHIN: f32 = 15.0;
/// … and farther than this no faster legs.
const RUN_WITHIN: f32 = 30.0;
/// A target that runs or shoots, farther off than this: with faster legs after it.
const CLOSE_IN_FROM: f32 = 15.0;
/// A monster that hits from this far shoots.
const SHOOTS_FROM: u16 = 8;
/// An area that lands sooner is too late to leap out of.
const LEAP_LAG: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy)]
struct Leaping {
    from: Position,
    until: Instant,
}

#[derive(Debug, Default)]
pub(super) struct GetawayPlan {
    /// A leap is out, and no answer yet.
    leap: Option<Leaping>,
    /// Where to look for the leap just chosen (`turn_to_leap`).
    turn: Cell<Option<u8>>,
}

impl GetawayPlan {
    /// A leap is out, and we (at `at`) don't know where it takes us.
    pub(super) fn leaping(&self, at: &Position) -> bool {
        self.leap.is_some_and(|l| Instant::now() < l.until && l.from.distance(at) < LEAPT)
    }

    fn sent(&mut self, from: Position) {
        self.leap = Some(Leaping { from, until: Instant::now() + ANSWER });
    }
}

/// How bad a fight is for us.
#[derive(Debug, Clone, Copy)]
struct Pressed {
    hp_percent: u32,
    /// How many hit us from up close.
    near: usize,
    /// Rooted or slowed.
    bound: bool,
    /// We fight from afar.
    ranged: bool,
}

impl Pressed {
    /// Whether a leap should go out: of the usual ones, and the last resort.
    fn leaps(&self) -> (bool, bool) {
        (self.near > 0 && self.ranged && (self.hp_percent < HURT || self.bound), self.near > 0 && self.hp_percent < DYING)
    }
}

/// Where a leap takes us at most from `from`, looking towards `heading` (three degrees each).
fn landing(from: &Position, heading: u8, leap: &Leap) -> Position {
    let angle = (heading as f32 * 3.0 + if leap.back { 180.0 } else { 0.0 }).to_radians();
    Position { x: from.x + leap.distance * angle.cos(), y: from.y + leap.distance * angle.sin(), z: from.z, heading }
}

/// The height at the end of the straight way from `from` to `to` if it can be walked: ground all along (`ground`: at
/// x, y, near z), no steeper than the server lets a leap go (45°), and about as high at its end.
fn level_way(from: &Position, to: &Position, ground: impl Fn(f32, f32, f32) -> Option<f32>) -> Option<f32> {
    let far = from.distance_2d(to);
    let steps = far.ceil().max(1.0) as usize;
    let mut z = ground(from.x, from.y, from.z)?;
    for i in 1..=steps {
        let k = i as f32 / steps as f32;
        let next = ground(from.x + (to.x - from.x) * k, from.y + (to.y - from.y) * k, z)?;
        if (next - z).abs() > 0.9 * far / steps as f32 {
            return None;
        }
        z = next;
    }
    ((z - from.z).abs() <= 1.0 + 0.25 * far).then_some(z)
}

/// Where to look for a leap from `from`, and where it ends: as far from `foes` as it gets, on the way to `toward` if
/// that is given, where it is `safe` (the point on the ground). Turning only if we are `free` to. `None` when no leap brings
/// enough.
fn best_leap(from: &Position, leap: &Leap, free: bool, foes: &[Position], toward: Option<Position>, safe: impl Fn(&Position) -> Option<Position>) -> Option<(u8, Position)> {
    let nearest = |p: &Position| foes.iter().map(|f| f.distance_2d(p)).fold(FAR_ENOUGH, f32::min);
    let now = nearest(from);
    let turns = if free { 24 } else { 1 };
    let mut ends: Vec<(f32, u8, Position)> = (0..turns)
        .map(|i| (from.heading % 120 + i * 5) % 120)
        .map(|heading| (heading, landing(from, heading, leap)))
        .filter(|(_, p)| foes.is_empty() || nearest(p) >= (now + GAIN).min(FAR_ENOUGH))
        .map(|(heading, p)| {
            let on_the_way = toward.map_or(0.0, |t| from.distance_2d(&t) - p.distance_2d(&t));
            // (rather without turning)
            let kept = if heading == from.heading { 1.0 } else { 0.0 };
            (nearest(&p) + on_the_way + kept, heading, p)
        })
        .filter(|(_, _, p)| toward.is_none_or(|t| p.distance_2d(&t) < from.distance_2d(&t)))
        .collect();
    ends.sort_by(|a, b| b.0.total_cmp(&a.0));
    ends.into_iter().take(LOOKED_AT).find_map(|(_, heading, p)| Some((heading, safe(&p)?)))
}

/// Whether a target `distance` away is worth faster legs: one that runs or shoots.
fn closes_in(distance: f32, runs: bool, shoots: bool) -> bool {
    distance > CLOSE_IN_FROM && (runs || shoots)
}

impl Bot<'_> {
    pub(super) fn means(&self) -> Means<'_> {
        Means { mp: self.world.stats.mp, dp: self.world.dp, abnormals: self.world.abnormals, inventory: &self.world.inventory }
    }

    /// A skill for ourselves that goes out at once, outside of a turn (`try_skill`): a walk goes on.
    pub(super) fn cast_on_us(&mut self, s: &Session, choice: &Choice, why: &'static str) -> Result<(), ClientError> {
        let template = self.skills.as_ref().and_then(|b| b.special().find(|t| t.id == choice.skill_id));
        let kind = template.and_then(aion_client::combat::kind);
        debug!(skill = choice.skill_id, name = choice.name, hit = choice.hit_time_ms, cast = choice.cast_ms, hp = self.world.hp_percent(), mp = self.world.stats.mp, dp = self.world.dp, why, ?kind, "cast");
        self.stand_up(s)?;
        s.send(cm::cast_spell(choice.skill_id, choice.level, self.world.me, choice.hit_time_ms))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(choice);
        }
        Stats::inc(&self.stats.casts);
        Ok(())
    }

    /// Where those who are on us stand.
    fn on_our_heels(&self) -> Vec<Position> {
        self.world.targeting_me(ON_US).map(|n| n.position_now()).filter(|p| p.distance(&self.world.position) <= RUN_WITHIN).collect()
    }

    /// The point on the ground at `to`, if a leap there from `from` ends well: nothing in between, a short walk, no
    /// shield of a fortress, and nobody there who isn't on us yet.
    fn lands_well(&self, from: &Position, to: &Position) -> Option<Position> {
        let nav = self.nav_map()?;
        let z = level_way(from, to, |x, y, z| nav.ground_z(x, y, z))?;
        let end = Position { z, ..*to };
        if self.wakes_others(from, &end) {
            return None;
        }
        let start = [from.x, from.y, from.z];
        let way = nav.find_path(start, [end.x, end.y, end.z])?;
        (path_len(start, &way) <= 1.1 * from.distance(&end) + 1.0 && !self.shield_on(*from, &way)).then_some(end)
    }

    /// The first of `ways` that gets us off `foes`, and where to look for it.
    fn pick_leap(&self, ways: Vec<Way>, from: &Position, foes: &[Position], toward: Option<Position>) -> Option<(Choice, u8, Position)> {
        let free = !self.world.held();
        ways.into_iter().find_map(|w| {
            let (heading, end) = best_leap(from, &w.leap, free, foes, toward, |p| self.lands_well(from, p))?;
            Some((w.choice, heading, end))
        })
    }

    /// A leap or faster legs, now.
    pub(super) fn leap_away(&self, book: &SkillBook, ctx: &Context, _target: Option<(u32, f32)>) -> Option<Choice> {
        self.getaway.turn.set(None);
        if self.world.flying || matches!(self.state, State::Moving { .. }) {
            return None;
        }
        let foes = self.on_our_heels();
        let here = self.world.position;
        let pressed = Pressed {
            hp_percent: ctx.hp_percent,
            near: foes.iter().filter(|p| p.distance(&here) <= MELEE_NEAR).count(),
            bound: ctx.abnormals & (ROOTED | SNARED) != 0,
            ranged: ranged_class(self.class_now()),
        };
        let (usual, last) = pressed.leaps();
        if usual || last {
            let ways: Vec<Way> = book.leaps(&ctx.means()).into_iter().filter(|w| if w.last_resort { last } else { usual }).collect();
            if let Some((choice, heading, end)) = self.pick_leap(ways, &here, &foes, None) {
                debug!(name = choice.name, near = pressed.near, hp = ctx.hp_percent, bound = pressed.bound, to = ?end, "leaping off them");
                self.getaway.turn.set(Some(heading));
                return Some(choice);
            }
        }
        // (Emergency Teleport: what we do brings less hate for a while, so a tank has it easier)
        let shared = self.in_party() && !self.is_tank(self.world.me) && self.helpers_near(here) > 0;
        if shared && pressed.near > 0 && ctx.hp_percent < HURT {
            return book.slip_choice(&ctx.means());
        }
        None
    }

    /// Before the cast of a leap: looking where it has to go.
    pub(super) fn turn_to_leap(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(heading) = self.getaway.turn.take() else { return Ok(()) };
        if heading != self.world.position.heading && !self.world.held() {
            self.world.position.heading = heading;
            s.send(cm::move_packet(&self.world.position, move_type::STOP, None))?;
        }
        Ok(())
    }

    pub(super) fn getaway_sent(&mut self, kind: Kind, choice: &Choice) {
        // (Emergency Teleport takes us nowhere)
        let leaps = || self.skills.as_ref().and_then(|b| b.of_kind(Kind::Leap).find(|t| t.id == choice.skill_id)).is_some_and(|t| t.leap.is_some_and(|l| l.distance > 0.0));
        if kind == Kind::Leap && leaps() {
            let here = self.world.position;
            self.getaway.sent(here);
        }
    }

    /// Stops, turns and leaps, outside of a turn. A walk goes on from where it ends (`moved_by_server`), or from here
    /// when there is no answer (`match_speed`).
    fn leap_now(&mut self, s: &Session, choice: &Choice, heading: u8, why: &'static str) -> Result<(), ClientError> {
        let here = self.here();
        self.world.position = here;
        self.getaway.sent(here);
        self.match_speed(s)?;
        self.getaway.turn.set(Some(heading));
        self.turn_to_leap(s)?;
        self.cast_on_us(s, choice, why)
    }

    /// Out of an area attack that lands in `left`, to where it is `clear`: where we land.
    pub(super) fn leap_out(&mut self, s: &Session, here: Position, left: Duration, clear: impl Fn(&Position) -> bool) -> Result<Option<Position>, ClientError> {
        if left < LEAP_LAG || self.world.flying {
            return Ok(None);
        }
        let Some(book) = self.skills.as_ref() else { return Ok(None) };
        let free = !self.world.held();
        let found = book.leaps(&self.means()).into_iter().filter(|w| !w.last_resort).find_map(|w| {
            let (heading, end) = best_leap(&here, &w.leap, free, &[], None, |p| if clear(p) { self.lands_well(&here, p).filter(|p| clear(p)) } else { None })?;
            Some((w.choice, heading, end))
        });
        let Some((choice, heading, end)) = found else { return Ok(None) };
        self.leap_now(s, &choice, heading, "out of an area attack")?;
        Ok(Some(end))
    }

    pub(super) fn getaway_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        if let Some(l) = self.getaway.leap {
            let far = l.from.distance(&self.world.position);
            if far < LEAPT && Instant::now() < l.until {
                return Ok(());
            }
            debug!(from = ?l.from, to = ?self.world.position, metres = far, "{}", if far < LEAPT { "the leap took us nowhere" } else { "leapt" });
            self.getaway.leap = None;
        }
        if self.world.dead || self.world.on_transport || self.skills.as_ref().is_none_or(|b| b.busy()) {
            return Ok(());
        }
        if self.world.flying {
            return self.wings_back(s);
        }
        match &self.state {
            State::Moving { goal: Goal::Flee { from }, mover } => {
                let (from, to) = (*from, mover.destination());
                self.outrun(s, from, to)
            }
            State::Moving { goal: Goal::Attack(target), .. } => {
                let target = *target;
                self.catch_up(s, target)
            }
            _ => Ok(()),
        }
    }

    /// Flight time back before we have to go down for it (instant: a flight goes on).
    fn wings_back(&mut self, s: &Session) -> Result<(), ClientError> {
        let (fp, max_fp) = (self.world.fp, self.world.max_fp);
        if max_fp == 0 {
            return Ok(());
        }
        let Some(choice) = self.skills.as_ref().and_then(|b| b.wings_choice(&self.means(), true, fp * 100 / max_fp)) else { return Ok(()) };
        debug!(fp, max_fp, "flight time below half");
        self.cast_on_us(s, &choice, "flight time")
    }

    /// Running from `from` to `to`: faster legs first, then a leap while it is near.
    fn outrun(&mut self, s: &Session, from: u32, to: Position) -> Result<(), ClientError> {
        let Some(chaser) = self.world.npcs.get(&from).filter(|n| !n.dead).map(|n| n.position_now()) else { return Ok(()) };
        let here = self.here();
        let distance = chaser.distance(&here);
        let held = self.world.held();
        let on_me: Vec<u16> = self.world.effects.iter().map(|e| e.skill).collect();
        let Some(book) = self.skills.as_ref() else { return Ok(()) };
        if !held && distance <= RUN_WITHIN {
            if let Some(choice) = book.legs_choice(&self.means(), &on_me, true) {
                return self.cast_on_us(s, &choice, "running from a player");
            }
        }
        if distance > LEAP_WITHIN {
            return Ok(());
        }
        let dying = self.world.hp_percent() < DYING;
        let ways: Vec<Way> = book.leaps(&self.means()).into_iter().filter(|w| dying || !w.last_resort).collect();
        let bound = self.world.abnormals & (ROOTED | SNARED) != 0;
        let slip = if bound { book.slip_choice(&self.means()) } else { None };
        // (held we can only leap where we look)
        if let Some((choice, heading, _)) = self.pick_leap(ways, &here, &[chaser], (!held).then_some(to)) {
            return self.leap_now(s, &choice, heading, "running from a player");
        }
        match slip {
            Some(choice) => self.cast_on_us(s, &choice, "held, running from a player"),
            None => Ok(()),
        }
    }

    /// A melee class on its way to `target`, which runs from us or shoots at us from afar: faster legs.
    fn catch_up(&mut self, s: &Session, target: u32) -> Result<(), ClientError> {
        if ranged_class(self.class_now()) || self.world.held() {
            return Ok(());
        }
        let here = self.here();
        let Some(n) = self.world.npcs.get(&target).filter(|n| !n.dead) else { return Ok(()) };
        let distance = n.position_now().distance(&here);
        let hit = n.hp_percent < 100 || self.fighting_us(target);
        let runs = hit && n.destination.is_some_and(|to| to.distance(&here) > distance + 2.0);
        let far_hitter = self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).is_some_and(|t| t.attack_range >= SHOOTS_FROM);
        let shoots = self.fighting_us(target) && (n.info.is_enemy_player() || far_hitter);
        if !closes_in(distance, runs, shoots) {
            return Ok(());
        }
        let on_me: Vec<u16> = self.world.effects.iter().map(|e| e.skill).collect();
        let Some(choice) = self.skills.as_ref().and_then(|b| b.legs_choice(&self.means(), &on_me, false)) else { return Ok(()) };
        self.cast_on_us(s, &choice, if runs { "after one that runs" } else { "up to one that shoots" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACK: Leap = Leap { back: true, distance: 15.0 };
    const AHEAD: Leap = Leap { back: false, distance: 15.0 };

    fn at(x: f32, y: f32, heading: u8) -> Position {
        Position { x, y, z: 0.0, heading }
    }

    fn near(p: Position, x: f32, y: f32) -> bool {
        p.distance(&at(x, y, 0)) < 0.1
    }

    #[test]
    fn where_a_leap_ends() {
        // (heading 30: north)
        assert!(near(landing(&at(0.0, 0.0, 0), 0, &AHEAD), 15.0, 0.0) && near(landing(&at(0.0, 0.0, 0), 0, &BACK), -15.0, 0.0));
        assert!(near(landing(&at(5.0, 5.0, 30), 30, &AHEAD), 5.0, 20.0) && near(landing(&at(5.0, 5.0, 30), 30, &BACK), 5.0, -10.0));
    }

    #[test]
    fn off_whoever_hits_us() {
        let any = |p: &Position| Some(*p);
        // facing a monster 2 m east of us: back without turning, ahead turned round
        let (me, foe) = (at(0.0, 0.0, 0), [at(2.0, 0.0, 0)]);
        let (heading, end) = best_leap(&me, &BACK, true, &foe, None, any).unwrap();
        assert!(heading == 0 && near(end, -15.0, 0.0), "{heading} {end:?}");
        let (heading, end) = best_leap(&me, &AHEAD, true, &foe, None, any).unwrap();
        assert!(heading == 60 && near(end, -15.0, 0.0), "{heading} {end:?}");
        // rooted there is no turning
        assert!(best_leap(&me, &BACK, false, &foe, None, any).is_some());
        // (past it is farther away too)
        assert!(best_leap(&me, &AHEAD, false, &foe, None, any).is_some());
        assert!(best_leap(&me, &AHEAD, false, &[at(12.0, 0.0, 0)], None, any).is_none(), "onto it");
        // a wall behind us: beside it
        let wall = |p: &Position| (p.x > -5.0).then_some(*p);
        let (_, end) = best_leap(&me, &BACK, true, &foe, None, wall).unwrap();
        assert!(end.x > -5.0 && end.distance(&foe[0]) > 12.0, "{end:?}");
        assert!(best_leap(&me, &BACK, true, &foe, None, |_| None).is_none());
    }

    #[test]
    fn on_the_run() {
        let any = |p: &Position| Some(*p);
        // running north, chased from the south
        let (me, foe, to) = (at(0.0, 0.0, 30), [at(0.0, -5.0, 30)], at(0.0, 60.0, 0));
        let (heading, end) = best_leap(&me, &AHEAD, true, &foe, Some(to), any).unwrap();
        assert!(heading == 30 && near(end, 0.0, 15.0), "{heading} {end:?}");
        let (heading, end) = best_leap(&me, &BACK, true, &foe, Some(to), any).unwrap();
        assert!(heading == 90 && near(end, 0.0, 15.0), "{heading} {end:?}");
    }

    #[test]
    fn walkable_ground_only() {
        let (from, to) = (at(0.0, 0.0, 0), at(15.0, 0.0, 0));
        assert_eq!(level_way(&from, &to, |_, _, _| Some(0.0)), Some(0.0));
        assert!(level_way(&from, &to, |x, _, _| Some(x * 0.2)).is_some_and(|z| (z - 3.0).abs() < 0.01), "a gentle slope");
        assert_eq!(level_way(&from, &to, |x, _, _| Some(x * 0.5)), None, "too high up");
        assert_eq!(level_way(&from, &to, |x, _, _| Some(if x > 7.0 { -3.0 } else { 0.0 })), None, "a step");
        assert_eq!(level_way(&from, &to, |x, _, _| (!(7.0..8.5).contains(&x)).then_some(0.0)), None, "a gap");
    }

    #[test]
    fn when_to_leap() {
        let p = Pressed { hp_percent: 59, near: 1, bound: false, ranged: true };
        assert_eq!(p.leaps(), (true, false));
        assert_eq!(Pressed { hp_percent: 60, ..p }.leaps(), (false, false));
        assert_eq!(Pressed { hp_percent: 90, bound: true, ..p }.leaps(), (true, false));
        assert_eq!(Pressed { near: 0, hp_percent: 10, ..p }.leaps(), (false, false));
        // melee stays, unless it is about to die and has a last resort
        assert_eq!(Pressed { ranged: false, ..p }.leaps(), (false, false));
        assert_eq!(Pressed { ranged: false, hp_percent: 14, ..p }.leaps(), (false, true));
    }

    #[test]
    fn when_to_hurry() {
        assert!(closes_in(16.0, true, false) && closes_in(16.0, false, true));
        assert!(!closes_in(16.0, false, false) && !closes_in(15.0, true, true));
    }

    #[test]
    fn no_moves_while_leaping() {
        let mut plan = GetawayPlan::default();
        let from = at(0.0, 0.0, 0);
        assert!(!plan.leaping(&from));
        plan.sent(from);
        assert!(plan.leaping(&from) && !plan.leaping(&at(-15.0, 0.0, 0)), "till we know where we are");
    }
}
