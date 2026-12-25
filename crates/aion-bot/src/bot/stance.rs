//! Where and when to fight tough foes from: elites, bosses, and the guards and bosses of a siege.
//!
//! A tank takes them and holds them (its taunts first), the others give it a moment, then fight
//! from the edge of their range, apart from one another, so that an area attack hits few and
//! leaves time to get out (`dodge`). At Sulfur's boss (2026-12-25) most died of its normal hits,
//! one after another: nobody held it.

use std::time::{Duration, Instant};

use aion_client::combat::Hate;
use aion_proto::game::types::Position;

use super::pulls::{role_of, Role, Toughness};
use super::Bot;

/// A tank this near a foe can hold it.
const TANK_NEAR: f32 = 30.0;
/// How long the others leave a tough foe to the tank before they start on it.
const TANK_FIRST: Duration = Duration::from_secs(4);
/// Whom a foe is on, seen longer ago than this: not known any more.
const TARGET_FRESH: Duration = Duration::from_secs(10);
/// How far apart ranged bots stand, and melee ones around the foe.
const APART: f32 = 6.0;
const APART_MELEE: f32 = 2.5;
/// Angles tried off our own way to it (degrees).
const TURNS: [f32; 11] = [0.0, 20.0, -20.0, 40.0, -40.0, 65.0, -65.0, 90.0, -90.0, 130.0, -130.0];
/// A spot whose way is this much longer than the straight line isn't one to spread to.
const DETOUR: f32 = 1.6;
/// An attack that reaches from here ready within this: no stepping closer for a shorter one.
pub(super) const WAIT_FOR_RANGED: Duration = Duration::from_millis(2500);

#[derive(Debug, Default)]
pub(super) struct Stance {
    /// The tough foe we are at, and since when.
    foe: Option<(u32, Instant)>,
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

    /// What we want `id` to feel about us.
    pub(super) fn hate_for(&self, id: u32) -> Hate {
        if !self.tough_foe(id) {
            return Hate::Any;
        }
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
