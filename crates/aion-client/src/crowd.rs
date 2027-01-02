//! What stands around a fight and isn't part of it yet: whether an area skill or a feared monster would
//! bring more along (TODO 80).
//!
//! On the server a feared monster runs straight away from whoever feared it (`FearEffect.FearTask`), 18°
//! to either side at most unless something is in its way; and one that is hit calls its friends within
//! their aggro range + 2 m (`AggroEventHandler.isInSupportRange`).

use aion_data::skills::{AreaShape, Centre};
use aion_proto::game::types::Position;

/// On top of an area skill's reach: distances are between the bound radii, and monsters walk.
pub const AREA_MARGIN: f32 = 2.0;
/// Whoever stands this near the way a feared monster runs (15 s and more at 4 to 5 m/s, the fear's -40 % taken off) …
pub const RUNS: f32 = 60.0;
/// … and at most this many degrees to either side of it, is run into.
const RUNS_ASIDE: f32 = 30.0;
/// Farther above or below than this is another floor.
const SAME_FLOOR: f32 = 10.0;
/// So near a monster that isn't in the fight we, our spirit or a hit on its friend bring it along: the
/// usual aggro range (10 m) + 2.
const WAKES: f32 = 12.0;
/// Overwhelmed from so many on us …
const MANY: usize = 3;
/// … or by fewer below this HP percent.
const LOW_HP: u32 = 50;
/// Below this HP percent a monster is killed, not feared.
pub const DYING: u32 = 20;

/// A monster on us.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Foe {
    pub id: u32,
    pub at: Position,
    /// Nearly dead (`DYING`): not worth a fear.
    pub dying: bool,
}

/// A fight and who stands around it.
#[derive(Debug, Clone, Default)]
pub struct Crowd {
    pub me: Position,
    pub target: Position,
    /// The target is a player.
    pub player: bool,
    /// The target is feared already.
    pub feared: bool,
    /// The target is nearly dead (`DYING`).
    pub dying: bool,
    /// The target is on us (and not feared).
    pub target_on_us: bool,
    /// The other monsters on us, but those feared, asleep or rooted: whom to fear first.
    pub on_us: Vec<Foe>,
    /// Living monsters that fight neither us nor anyone in our group.
    pub unpulled: Vec<Position>,
}

fn flat(a: &Position, b: &Position) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

impl Crowd {
    pub fn overwhelmed(&self, hp_percent: u32) -> bool {
        let on_us = self.on_us.len() + usize::from(self.target_on_us);
        on_us >= MANY || (on_us > 0 && hp_percent < LOW_HP)
    }

    /// How many an area skill at the target would bring along (`TargetRangeProperty.checkRange`; we face the
    /// target).
    pub fn in_area(&self, shape: &AreaShape) -> usize {
        let centre = if shape.centre == Centre::Caster { self.me } else { self.target };
        let hit = |p: &Position| if shape.dist > 0.0 { self.in_front(shape, p, AREA_MARGIN) } else { flat(p, &centre) <= shape.radius + AREA_MARGIN };
        self.unpulled.iter().filter(|p| hit(p) && (p.z - centre.z).abs() <= shape.altitude + AREA_MARGIN).count()
    }

    /// How many of those on us, the target among them, a cone or lane from us towards the target hits.
    pub fn hits_in_front(&self, shape: &AreaShape) -> usize {
        let fighting = self.on_us.iter().map(|f| f.at).chain([self.target]);
        fighting.filter(|p| self.in_front(shape, p, 0.0) && (p.z - self.me.z).abs() <= shape.altitude).count()
    }

    /// How many not in the fight stand within `radius` of a place on the ground, or nearly.
    pub fn near(&self, at: &Position, radius: f32, altitude: f32) -> usize {
        self.unpulled.iter().filter(|p| flat(p, at) <= radius + AREA_MARGIN && (p.z - at.z).abs() <= altitude + AREA_MARGIN).count()
    }

    /// Whether `p` is in a cone or lane from us towards the target (`back`: away from it), or within
    /// `margin` of it.
    fn in_front(&self, shape: &AreaShape, p: &Position, margin: f32) -> bool {
        let (dx, dy) = (self.target.x - self.me.x, self.target.y - self.me.y);
        let way = dx.hypot(dy);
        let (x, y) = (p.x - self.me.x, p.y - self.me.y);
        let far = x.hypot(y);
        let length = shape.dist + margin;
        // (on top of the target: no telling where we look)
        if far > length || way < 0.1 {
            return far <= length;
        }
        let side = if shape.back { -1.0 } else { 1.0 };
        let (along, across) = (side * (x * dx + y * dy) / way, (x * dy - y * dx).abs() / way);
        if shape.angle <= 0.0 {
            return along >= -margin && across <= shape.radius / 2.0 + margin;
        }
        // how far past the edge of the cone
        let past = across.atan2(along) - (shape.angle / 2.0).to_radians();
        past <= 0.0 || (if past < std::f32::consts::FRAC_PI_2 { far * past.sin() } else { far }) <= margin
    }

    /// How many the target would run into, feared.
    pub fn in_its_way(&self) -> usize {
        let (dx, dy) = (self.target.x - self.me.x, self.target.y - self.me.y);
        let way = dx.hypot(dy);
        self.unpulled
            .iter()
            .filter(|p| {
                let (x, y) = (p.x - self.target.x, p.y - self.target.y);
                let d = x.hypot(y);
                if d > RUNS || (p.z - self.target.z).abs() > SAME_FLOOR {
                    return false;
                }
                // (on top of each other: no telling where to)
                d < 1.0 || way < 0.1 || (x * dx + y * dy) / (d * way) >= RUNS_ASIDE.to_radians().cos()
            })
            .count()
    }

    /// Whether the target can be feared and fought on: it runs into nobody, and nobody stands so near it or its
    /// way that we would have to leave it alone then (`may_chase`).
    pub fn may_fear(&self) -> bool {
        let (dx, dy) = (self.target.x - self.me.x, self.target.y - self.me.y);
        let way = dx.hypot(dy).max(0.1);
        let beside_its_way = |p: &Position| {
            let (x, y) = (p.x - self.target.x, p.y - self.target.y);
            let ahead = (x * dx + y * dy) / way;
            (0.0..=RUNS).contains(&ahead) && (x * dy - y * dx).abs() / way <= WAKES && (p.z - self.target.z).abs() <= SAME_FLOOR
        };
        self.may_chase(&self.me) && !self.unpulled.iter().any(beside_its_way)
    }

    /// Whether going after the feared target, or hitting it from here, brings nobody along: nobody ahead
    /// of it, near it, or near the way there from `from` who isn't near us anyway.
    pub fn may_chase(&self, from: &Position) -> bool {
        let (dx, dy) = (self.target.x - from.x, self.target.y - from.y);
        let long = (dx * dx + dy * dy).max(0.01);
        let near_way = |p: &Position| {
            let part = (((p.x - from.x) * dx + (p.y - from.y) * dy) / long).clamp(0.0, 1.0);
            (p.x - from.x - part * dx).hypot(p.y - from.y - part * dy) <= WAKES
        };
        let level = |p: &Position| (p.z - self.target.z).abs() <= SAME_FLOOR || (p.z - from.z).abs() <= SAME_FLOOR;
        self.in_its_way() == 0 && !self.unpulled.iter().any(|p| level(p) && (flat(p, &self.target) <= WAKES || (flat(p, from) > WAKES && near_way(p))))
    }

    /// Where to cast a fear that hits all around an enemy: the one of those on us (`None`: the target)
    /// within `range` of us with most of them within its area, two at least.
    pub fn fear_all_at(&self, shape: &AreaShape, range: f32) -> Option<Option<Foe>> {
        let target = self.target_on_us.then_some(self.target);
        let hit = |c: &Position| {
            self.on_us.iter().map(|f| f.at).chain(target).filter(|p| flat(p, c) <= shape.radius && (p.z - c.z).abs() <= shape.altitude).count()
        };
        let centres = target.iter().map(|t| (None, *t)).chain(self.on_us.iter().map(|f| (Some(*f), f.at)));
        // (the target when it is as good: no need to select another)
        centres
            .filter(|(_, at)| at.distance(&self.me) <= range)
            .map(|(who, at)| (hit(&at), who))
            .filter(|(n, _)| *n >= 2)
            .max_by_key(|(n, who)| (*n, who.is_none()))
            .map(|(_, who)| who)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    /// We at 0, the target 10 m east of us.
    fn crowd(unpulled: &[(f32, f32)]) -> Crowd {
        Crowd { target: at(10.0, 0.0), target_on_us: true, unpulled: unpulled.iter().map(|&(x, y)| at(x, y)).collect(), ..Crowd::default() }
    }

    fn shape(centre: Centre) -> AreaShape {
        AreaShape { centre, radius: 15.0, altitude: 4.0, dist: 0.0, angle: 0.0, back: false, inner: 0.0 }
    }

    #[test]
    fn who_an_area_skill_brings() {
        assert_eq!(crowd(&[]).in_area(&shape(Centre::Target)), 0);
        assert_eq!(crowd(&[(26.9, 0.0), (10.0, -16.9)]).in_area(&shape(Centre::Target)), 2, "15 + 2 m");
        assert_eq!(crowd(&[(27.1, 0.0), (-8.0, 0.0)]).in_area(&shape(Centre::Target)), 0);
        assert_eq!(crowd(&[(-8.0, 0.0)]).in_area(&shape(Centre::Caster)), 1);
        let mut above = crowd(&[(10.0, 0.0)]);
        above.unpulled[0].z = 7.0;
        assert_eq!(above.in_area(&shape(Centre::Target)), 0, "on a ledge");
    }

    /// Cones and lanes start at us, towards the target, and hit nobody behind us.
    #[test]
    fn who_a_cone_or_lane_brings() {
        let brings = |s: &AreaShape, x: f32, y: f32| crowd(&[(x, y)]).in_area(s) == 1;
        let cone = AreaShape { dist: 15.0, angle: 120.0, ..shape(Centre::Target) };
        assert!(brings(&cone, 14.0, 0.0) && brings(&cone, 5.0, 8.0), "in front, 58° aside");
        assert!(!brings(&cone, -10.0, 0.0) && !brings(&cone, 0.0, 10.0), "behind and beside us");
        assert!(!brings(&cone, 20.0, 0.0), "behind the target, out of its length");
        assert!(brings(&cone, -1.0, 1.0), "too near to tell");
        let back = AreaShape { back: true, ..cone.clone() };
        assert!(brings(&back, -10.0, 0.0) && !brings(&back, 10.0, 0.0));
        let all_round = AreaShape { angle: 360.0, ..cone.clone() };
        assert!(brings(&all_round, -10.0, 0.0) && brings(&all_round, 0.0, 10.0));
        let lane = AreaShape { dist: 20.0, angle: 0.0, radius: 4.0, ..shape(Centre::Target) };
        assert!(brings(&lane, 18.0, 3.5) && !brings(&lane, 18.0, 4.5) && !brings(&lane, -5.0, 0.0), "4 m wide in all");
    }

    /// Who is hit for certain: no margin, and nobody who isn't in the fight.
    #[test]
    fn whom_a_cone_hits() {
        let cone = AreaShape { dist: 15.0, angle: 120.0, ..shape(Centre::Caster) };
        let mut c = crowd(&[(5.0, 0.0)]);
        assert_eq!(c.hits_in_front(&cone), 1, "the target");
        c.on_us = [(5.0, 8.0), (-3.0, 0.0), (5.0, 9.5), (14.0, 1.0)].iter().map(|&(x, y)| Foe { id: 1, at: at(x, y), dying: false }).collect();
        assert_eq!(c.hits_in_front(&cone), 3, "58° aside, not 62°, nor behind us");
        c.target = at(16.0, 0.0);
        assert_eq!(c.hits_in_front(&cone), 2, "too far");
    }

    #[test]
    fn who_stands_near_a_place() {
        let c = crowd(&[(20.0, 0.0), (20.0, 6.9), (20.0, 7.1)]);
        assert_eq!(c.near(&at(20.0, 0.0), 5.0, 4.0), 2);
        assert_eq!(c.near(&Position { z: 7.0, ..at(20.0, 0.0) }, 5.0, 4.0), 0, "on a ledge");
    }

    #[test]
    fn who_a_feared_monster_runs_into() {
        assert_eq!(crowd(&[(69.0, 0.0)]).in_its_way(), 1);
        assert_eq!(crowd(&[(71.0, 0.0)]).in_its_way(), 0, "60 m");
        assert_eq!(crowd(&[(30.0, 11.0)]).in_its_way(), 1, "29° aside");
        assert_eq!(crowd(&[(30.0, 12.0)]).in_its_way(), 0, "31° aside");
        assert_eq!(crowd(&[(10.0, 5.0), (0.0, 3.0), (-10.0, 0.0)]).in_its_way(), 0, "beside and behind");
    }

    /// Feared only when we can go on fighting it: nobody beside it or its way either.
    #[test]
    fn whom_to_fear() {
        assert!(crowd(&[]).may_fear() && crowd(&[(-13.0, 0.0), (71.0, 0.0)]).may_fear());
        assert!(!crowd(&[(10.0, 8.0)]).may_fear(), "beside it");
        assert!(!crowd(&[(24.0, 11.0)]).may_fear(), "beside its way, 38° aside");
        assert!(!crowd(&[(55.0, 0.0)]).may_fear(), "a pack 45 m behind it");
        assert!(crowd(&[(10.0, 13.0)]).may_fear());
    }

    #[test]
    fn whom_to_chase() {
        let me = at(0.0, 0.0);
        assert!(crowd(&[]).may_chase(&me));
        assert!(!crowd(&[(35.0, 0.0)]).may_chase(&me), "ahead of it");
        assert!(!crowd(&[(10.0, 11.0)]).may_chase(&me), "it would call this one");
        let mut far = crowd(&[(25.0, 11.0)]);
        far.target = at(50.0, 0.0);
        assert!(!far.may_chase(&me), "by the way");
        far.unpulled = vec![at(-5.0, 0.0), at(25.0, 13.0)];
        assert!(far.may_chase(&me), "behind us, and far enough from the way");
    }

    #[test]
    fn too_many_or_too_hurt() {
        let foes = |n: u32| (0..n).map(|id| Foe { id, at: at(1.0, 0.0), dying: false }).collect::<Vec<_>>();
        let with = |n, target_on_us| Crowd { on_us: foes(n), target_on_us, ..crowd(&[]) };
        assert!(with(2, true).overwhelmed(100) && with(3, false).overwhelmed(100), "three");
        assert!(!with(1, true).overwhelmed(50) && with(1, true).overwhelmed(49), "two");
        assert!(!with(0, true).overwhelmed(50) && with(0, true).overwhelmed(49), "one");
        assert!(!with(0, false).overwhelmed(10), "nobody");
    }

    #[test]
    fn where_to_fear_them_all() {
        let s = shape(Centre::Target);
        let foe = |id, x| Foe { id, at: at(x, 0.0), dying: false };
        let with = |on_us: Vec<Foe>| Crowd { on_us, ..crowd(&[]) };
        assert_eq!(with(vec![]).fear_all_at(&s, 15.0), None, "one alone: Fear");
        assert_eq!(with(vec![foe(1, 2.0)]).fear_all_at(&s, 15.0), Some(None));
        let mut far = with(vec![foe(1, 2.0), foe(2, -3.0)]);
        far.target = at(20.0, 0.0);
        assert!(matches!(far.fear_all_at(&s, 15.0), Some(Some(_))), "the target is out of its range");
    }
}
