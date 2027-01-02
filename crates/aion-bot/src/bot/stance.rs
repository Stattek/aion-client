//! Where and when to fight tough foes from: elites, bosses, and the guards and bosses of a siege.
//!
//! A tank takes them and holds them (its taunts: `hate`), the others give it a moment, then fight
//! from the edge of their range, apart from one another, so that an area attack hits few and
//! leaves time to get out (`dodge`). At Sulfur's boss (2026-12-25) most died of its normal hits,
//! one after another: nobody held it.
//!
//! Melee bots stay next to it all the same, where nobody gets out of its big areas in time: other
//! than the tanks they go in only with the HP for two of them, else they wait outside until healed
//! (`step_out_tick`).

use std::time::{Duration, Instant};

use aion_client::combat::Hate;
use aion_client::{ClientError, Session};
use aion_proto::game::types::Position;
use tracing::debug;

use super::aggro::TARGETED_FRESH;
use super::pulls::{role_of, Role, Toughness};
use super::{Bot, Goal, State};

/// A tank this near a foe can hold it.
pub(super) const TANK_NEAR: f32 = 30.0;
/// How long the others leave a tough foe to the tank before they start on it.
const TANK_FIRST: Duration = Duration::from_secs(4);
/// Whom a foe is on, seen longer ago than this: not known any more.
pub(super) const TARGET_FRESH: Duration = Duration::from_secs(10);
/// How far apart ranged bots stand, and melee ones around the foe.
const APART: f32 = 6.0;
const APART_MELEE: f32 = 2.5;
/// Angles tried off our own way to it (degrees).
const TURNS: [f32; 11] = [0.0, 20.0, -20.0, 40.0, -40.0, 65.0, -65.0, 90.0, -90.0, 130.0, -130.0];
/// A spot whose way is this much longer than the straight line isn't one to spread to.
const DETOUR: f32 = 1.6;
/// An attack that reaches from here ready within this: no stepping closer for a shorter one.
pub(super) const WAIT_FOR_RANGED: Duration = Duration::from_millis(2500);

/// Waiting outside a foe's areas: back in from this share of our HP at the latest, however hard
/// they hit, and out again only this much below what we went in with.
const NEARLY_FULL: f32 = 0.9;
const HP_GAP: f32 = 0.1;
/// Nobody waits outside for longer; whoever goes in unhealed then stays in this long.
const OUT_AT_MOST: Duration = Duration::from_secs(20);
const STAY_IN: Duration = Duration::from_secs(30);
/// On the way in with too little HP: we stop this far (m) before the areas.
const STOP_BEFORE: f32 = 4.0;
/// No other look for a way out, or a better place outside, within this.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Waiting outside below this HP (%): our own heals.
const HEAL_BELOW: u32 = 50;

#[derive(Debug, Default)]
pub(super) struct Stance {
    /// The tough foe we are at, and since when.
    foe: Option<(u32, Instant)>,
    /// Out of a foe's areas until healed.
    pub(super) out: Option<Out>,
    /// We waited long enough: in until then, whatever our HP.
    stay_in: Option<Instant>,
    /// The last look for a way out.
    looked: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Out {
    /// Whom we fought.
    back: u32,
    since: Instant,
}

/// Melee bots other than tanks: those that wait outside while they are short of HP.
pub(super) fn waits_outside(class: u32) -> bool {
    !super::ranged_class(class) && role_of(class) == Role::Other
}

/// The share of our HP to go in with, and the one to step out below, when an area takes `share`:
/// enough for two of them, or nearly all we have if we can't survive two at all.
pub(super) fn hp_needed(share: f32) -> (f32, f32) {
    let out = (2.0 * share).min(NEARLY_FULL - HP_GAP);
    (out + HP_GAP, out)
}

/// The first spot around `foe`, `range` from it, with nobody within `apart`: straight ahead first,
/// then to either side. `None`: all taken.
fn free_spot(foe: Position, me: Position, range: f32, apart: f32, others: &[Position], ok: impl Fn(&Position) -> Option<Position>) -> Option<Position> {
    let base = (me.y - foe.y).atan2(me.x - foe.x);
    TURNS.iter().find_map(|turn| {
        let a = base + turn.to_radians();
        let at = Position { x: foe.x + range * a.cos(), y: foe.y + range * a.sin(), z: foe.z, heading: 0 };
        if others.iter().any(|o| o.distance_2d(&at) < apart) {
            return None;
        }
        ok(&at)
    })
}

impl Bot<'_> {
    /// An elite or boss, or a guard or boss of a siege (not a gate: nobody has to hold one).
    pub(super) fn tough_foe(&self, id: u32) -> bool {
        self.toughness_of(id) != Toughness::Normal || self.siege_fighter(id)
    }

    /// Players of our race near `at`, group members and others alike: object id, class, position.
    fn ours_near(&self, at: Position, radius: f32) -> Vec<(u32, u32, Position)> {
        self.world.friends.values().filter(|f| !f.dead && f.position.distance(&at) <= radius).map(|f| (f.object_id, f.class_id, f.position)).collect()
    }

    /// Whom `id` is on, if we saw it lately.
    pub(super) fn foe_target(&self, id: u32) -> Option<u32> {
        self.world.npcs.get(&id)?.target.filter(|(_, at)| at.elapsed() < TARGET_FRESH).map(|(t, _)| t)
    }

    /// Whether `who` is a tank (we included).
    pub(super) fn is_tank(&self, who: u32) -> bool {
        let class = if who == self.world.me { Some(self.class_now()) } else { self.world.friends.get(&who).map(|f| f.class_id) };
        class.is_some_and(|c| role_of(c) == Role::Tank)
    }

    /// What we want `id` to feel about us. Only in a party do we take it or get rid of it, and never a player.
    pub(super) fn hate_for(&self, id: u32) -> Hate {
        if !self.tough_foe(id) || self.world.npcs.get(&id).is_some_and(|n| n.info.player) {
            return Hate::Any;
        }
        match self.hate_wanted(id) {
            Hate::Take | Hate::Shed if !self.in_party() => Hate::Any,
            hate => hate,
        }
    }

    fn hate_wanted(&self, id: u32) -> Hate {
        let on = self.foe_target(id);
        if self.is_tank(self.world.me) {
            return match on {
                Some(t) if t != self.world.me && self.is_tank(t) => Hate::Leave,
                _ => Hate::Take,
            };
        }
        let Some(at) = self.world.npcs.get(&id).map(|n| n.position) else { return Hate::Any };
        if !self.ours_near(at, TANK_NEAR).iter().any(|(_, class, _)| role_of(*class) == Role::Tank) {
            return Hate::Any;
        }
        if on == Some(self.world.me) { Hate::Shed } else { Hate::Leave }
    }

    /// Whether to hold back from a tough foe for now: a tank is there and hasn't got it yet. Never
    /// for long, nor while it is on us.
    pub(super) fn leave_it_to_the_tank(&mut self, id: u32) -> bool {
        let now = Instant::now();
        if self.stance.foe.is_none_or(|(foe, _)| foe != id) {
            self.stance.foe = Some((id, now));
        }
        let since = self.stance.foe.map_or(now, |(_, at)| at);
        if now.duration_since(since) >= TANK_FIRST || self.is_tank(self.world.me) || self.hate_for(id) != Hate::Leave {
            return false;
        }
        !self.foe_target(id).is_some_and(|t| self.is_tank(t))
    }

    /// Every step on our feet, after `dodge_areas`: a melee bot that isn't a tank waits out of reach
    /// of a foe's big areas while it wouldn't survive two of them. True when it took the turn.
    pub(super) fn step_out_tick(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if let Some(out) = self.stance.out {
            return self.stay_out(s, out, now);
        }
        if !waits_outside(self.class_now()) || !self.free_to_dodge() || self.stance.stay_in.is_some_and(|t| now < t) {
            return Ok(false);
        }
        let Some(back) = self.fought() else { return Ok(false) };
        let Some(foe) = self.area_foe() else { return Ok(false) };
        // (one of them on us comes along: we would only bring it to the healers)
        if self.world.targeting_me(TARGETED_FRESH).next().is_some() || self.stance.looked.is_some_and(|t| now < t + LOOK_AGAIN) {
            return Ok(false);
        }
        let hp = self.world.stats.hp as f32 / self.world.stats.max_hp.max(1) as f32;
        let inside = self.in_reach_of_areas(&foe, 0.0);
        let (enter, leave) = hp_needed(foe.share);
        let needed = if inside { leave } else { enter };
        if hp >= needed {
            return Ok(false);
        }
        if inside {
            self.stance.looked = Some(now);
            let Some(way) = self.way_clear_of(&foe) else { return Ok(false) };
            let here = self.here();
            self.walk_off(s, here, &way, now + OUT_AT_MOST)?;
        } else if self.in_reach_of_areas(&foe, STOP_BEFORE) {
            self.stop_moving(s)?;
            self.state = State::Idle { until: now + OUT_AT_MOST };
        } else {
            return Ok(false); // still far off
        }
        debug!(foe = foe.id, npc = foe.npc, inside, hp = self.world.stats.hp, hp_percent = self.world.hp_percent(), area_percent = (foe.share * 100.0) as u32, back_from = (enter * 100.0) as u32, "stepping out of its areas until healed");
        self.stance.out = Some(Out { back, since: now });
        Ok(true)
    }

    /// Outside, or on the way there: until healed, for `OUT_AT_MOST`, or until something is on us.
    fn stay_out(&mut self, s: &Session, out: Out, now: Instant) -> Result<bool, ClientError> {
        let ours = matches!(self.state, State::Idle { .. } | State::Moving { goal: Goal::Dodge { .. }, .. });
        let chased = self.world.targeting_me(TARGETED_FRESH).next().is_some();
        let foe = self.area_foe().filter(|_| ours && !chased && self.free_to_dodge());
        let Some(foe) = foe else {
            debug!(ours, chased, "no longer waiting outside its areas");
            self.stance.out = None;
            // (not idle for as long as we meant to wait)
            if ours {
                self.stop_moving(s)?;
                self.state = State::Idle { until: now };
            }
            return Ok(false);
        };
        let hp = self.world.stats.hp as f32 / self.world.stats.max_hp.max(1) as f32;
        let late = now >= out.since + OUT_AT_MOST;
        if hp >= hp_needed(foe.share).0 || late {
            debug!(foe = foe.id, npc = foe.npc, hp = self.world.stats.hp, hp_percent = self.world.hp_percent(), late, waited_s = now.duration_since(out.since).as_secs(), "going back in");
            self.stance.out = None;
            self.stance.stay_in = late.then_some(now + STAY_IN);
            self.stop_moving(s)?;
            self.state = State::Idle { until: now };
            let alive = |id: u32| self.world.npcs.get(&id).filter(|n| !n.dead).map(|n| (id, n.position));
            let back = alive(out.back).or_else(|| alive(foe.id));
            if let Some((id, at)) = back {
                self.engage(s, id, at)?;
            }
            return Ok(true);
        }
        let until = out.since + OUT_AT_MOST;
        if self.keep_walking(s, until)? {
            return Ok(true);
        }
        // (its target moved, and its areas with it)
        if self.in_reach_of_areas(&foe, 0.0) && self.stance.looked.is_none_or(|t| now >= t + LOOK_AGAIN) {
            self.stance.looked = Some(now);
            if let Some(way) = self.way_clear_of(&foe) {
                let here = self.here();
                self.walk_off(s, here, &way, until)?;
                return Ok(true);
            }
        }
        if self.consumable_step(s)? || self.try_heal_group(s)? || (self.world.hp_percent() < HEAL_BELOW && self.try_skill(s, None)?) {
            return Ok(true);
        }
        if !self.skills.as_ref().is_some_and(|b| b.busy()) {
            self.sit_down(s)?;
        }
        Ok(true)
    }

    /// Where to stand against a tough foe at `foe`, `range` from it: apart from the others.
    /// `None`: straight at it, like against anything else (tanks too).
    pub(super) fn spread_spot(&self, id: u32, foe: Position, range: f32) -> Option<Position> {
        if self.is_tank(self.world.me) || self.world.flying || !self.tough_foe(id) {
            return None;
        }
        let nav = self.nav_map()?;
        let me = self.world.position;
        let others: Vec<Position> = self.ours_near(foe, range + APART).into_iter().map(|(_, _, p)| p).collect();
        let apart = if range > 8.0 { APART } else { APART_MELEE };
        // (close by already, and nobody on top of us: we stay)
        if (me.distance_2d(&foe) - range).abs() < 1.5 && !others.iter().any(|o| o.distance_2d(&me) < apart) {
            return None;
        }
        let from = [me.x, me.y, me.z];
        free_spot(foe, me, range, apart, &others, |at| {
            let z = nav.ground_z(at.x, at.y, at.z).filter(|z| (z - foe.z).abs() < 6.0)?;
            let way = nav.find_path(from, [at.x, at.y, z])?;
            // (one behind a wall has a long way round: no sight of the foe from there either)
            let back = nav.find_path([at.x, at.y, z], [foe.x, foe.y, foe.z])?;
            let straight = me.distance_2d(at).max(3.0);
            let fits = super::path_len(from, &way) <= straight * DETOUR && super::path_len([at.x, at.y, z], &back) <= range * 1.2 + 2.0;
            let spot = Position { x: at.x, y: at.y, z, heading: 0 };
            (fits && !self.shield_on(me, &way)).then_some(spot)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    /// Two hits' worth to stay in, some more to go in, never more than nearly full.
    #[test]
    fn hp_for_two_areas() {
        let close = |(a, b): (f32, f32), (c, d): (f32, f32)| (a - c).abs() < 1e-4 && (b - d).abs() < 1e-4;
        assert!(close(hp_needed(0.3), (0.7, 0.6)));
        assert!(close(hp_needed(0.45), (0.9, 0.8)));
        assert!(close(hp_needed(0.8), (0.9, 0.8)), "two would kill us whatever we have");
        // Assassin, Chanter, Aethertech; not Gladiator, Templar, Ranger, Cleric
        assert!([4, 11, 13].into_iter().all(waits_outside) && ![1, 2, 5, 10].into_iter().any(waits_outside));
    }

    /// Straight ahead when free, beside whoever stands there, nowhere when nothing is left.
    #[test]
    fn spots_apart_from_the_others() {
        let foe = at(0.0, 0.0);
        let me = at(30.0, 0.0);
        let any = |p: &Position| Some(*p);
        let first = free_spot(foe, me, 20.0, APART, &[], any).unwrap();
        assert!((first.x - 20.0).abs() < 0.1 && first.y.abs() < 0.1);
        let second = free_spot(foe, me, 20.0, APART, &[first], any).unwrap();
        assert!(second.distance_2d(&first) >= APART && (second.distance_2d(&foe) - 20.0).abs() < 0.1);
        assert!(free_spot(foe, me, 20.0, 100.0, &[first], any).is_none());
        assert!(free_spot(foe, me, 20.0, APART, &[], |_| None).is_none());
    }
}
