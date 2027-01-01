//! Aggro as the server decides it, and as a client sees it (TODO 28).
//!
//! Server (`CreatureEventHandler.isInSeeRange` + `validateAggro`): an aggressive monster attacks
//! a creature within its template's `srange` (`NpcTemplate::aggro_range`, 5-10 m mostly, some 15,
//! 20, 50 m) that is in front of it within half its `sangle` (`aggro_angle`, 240° mostly; 0 =
//! never by sight), or within its short range (half the range below 8 m, else 4 m) whichever way
//! it faces; not when we are 10 or more levels above it. On the target change the server
//! broadcasts SM_LOOKATOBJECT (40) {npc, target, heading} (`NpcController.onTargetChanged`): the
//! client sees the monster turn on it before its first hit (`World::targeted_by`).
//!
//! Monsters do help each other: one that is hit or turns on someone calls those of a friendly tribe within
//! their aggro range + 2 m of it or of its enemy (`CREATURE_NEEDS_SUPPORT`, `AggroEventHandler.isInSupportRange`).
//! Nowhere to stand keeps those next to it away, so they count as coming along (`friends_called`; 2026-12-31 and
//! 2027-01-01: of the ten best Elyos bots' 996 extra attackers 547 turned on them within 6 s of their first hit on
//! another, most of them in Adma Stronghold, whose monsters all help each other).

use std::collections::HashSet;
use std::time::Duration;

use aion_client::world::Npc;
use aion_data::NpcTemplate;
use aion_proto::game::types::Position;

use super::pulls::Toughness;
use super::Bot;

/// Aggro range when the template isn't known.
const DEFAULT_REACH: f32 = 10.0;
/// A monster that turned on us counts as at us this long (SM_LOOKATOBJECT comes once per change).
pub(super) const TARGETED_FRESH: Duration = Duration::from_secs(20);
/// A friend comes from this much farther than it sees us (`AggroEventHandler.SUPPORT_RANGE_OFFSET`).
const CALL_MARGIN: f32 = 2.0;
/// A friend farther above or below doesn't see the fight.
const SAME_FLOOR: f32 = 6.0;
/// Kept clear of a neighbour's aggro range when pulling one out of a pack.
const CLEAR_OF: f32 = 2.0;
/// A `wary` bot alone leaves a target be when at least this many others would come along (three
/// monsters at once with the target), and one more for each group member close enough to help
/// (`Bot::helpers_near`). One more is still taken on, or quests in crowded camps would have no
/// targets left; the choice of target already prefers lone ones. (2026-12-13:
/// 567, level 40 in level-25 gear, died to three monsters of levels 31-34.)
const TOO_MANY_OTHERS: usize = 2;
/// From this level on a bot with nobody near is `wary` whatever it wears. (Run of 2026-12-22: 90
/// of 92 deaths at level 40+ were in a group, but in 75 no member had touched any monster the dead
/// bot was fighting; two or more monsters had turned on it in 31 of the 53 deaths of under-geared
/// bots and in 23 of the 39 of the others.)
const WARY_LEVEL: u32 = 40;

/// How near `t` (the NPC's template) notices us: its `srange`, 0 when it never aggroes by sight.
pub(super) fn aggro_reach(t: Option<&NpcTemplate>) -> f32 {
    match t {
        Some(t) if t.aggro_angle == 0 => 0.0,
        Some(t) => t.aggro_range as f32,
        None => DEFAULT_REACH,
    }
}

/// The server's `getShortAggroRange`: half the range below 8 m, else 4 m.
fn short_reach(reach: f32) -> f32 {
    if reach < 8.0 {
        reach / 2.0
    } else {
        4.0
    }
}

/// Whether an aggressive monster at `npc` (its heading: × 3 = degrees) with `reach` / `angle`
/// would turn on someone of `level` at `at` (the server's `isInSeeRange` and level rule).
pub(super) fn would_aggro(npc: &Position, npc_level: u8, reach: f32, angle: f32, at: &Position, level: u8) -> bool {
    if reach <= 0.0 || angle <= 0.0 || level.saturating_sub(npc_level) >= 10 {
        return false;
    }
    let d = npc.distance(at);
    if d > reach {
        return false;
    }
    if d <= short_reach(reach) || angle >= 360.0 {
        return true;
    }
    let to_us = (at.y - npc.y).atan2(at.x - npc.x).to_degrees().rem_euclid(360.0);
    let facing = (npc.heading as f32 * 3.0).rem_euclid(360.0);
    let mut diff = (to_us - facing).abs();
    if diff > 180.0 {
        diff = 360.0 - diff;
    }
    diff <= angle / 2.0
}

/// Whether a friend at `at` that sees `range` far comes when `hurt` is hit from `by`.
fn hears(at: &Position, range: f32, hurt: &Position, by: &Position) -> bool {
    [hurt, by].iter().any(|p| at.distance(p) <= range + CALL_MARGIN && (at.z - p.z).abs() <= SAME_FLOOR)
}

/// How many of `monsters` (position, level, reach) someone of `level` standing at `at` has in aggro
/// range, whichever way they face: a fight lasts long enough for them to turn or wander.
pub(super) fn attackers_at(monsters: &[(Position, u8, f32)], at: &Position, level: u8) -> usize {
    monsters.iter().filter(|(p, l, reach)| would_aggro(p, *l, *reach, 360.0, at, level)).count()
}

/// Whether a bot keeps away from packs: under-geared always, from `WARY_LEVEL` on any bot without
/// a group member near.
fn wary(under_geared: bool, level: u32, helpers: usize) -> bool {
    under_geared || (level >= WARY_LEVEL && helpers == 0)
}

/// Whether `others` coming along with the target are too many for us and `helpers`.
fn too_many(others: usize, helpers: usize) -> bool {
    others >= TOO_MANY_OTHERS + helpers
}

/// The spot `engage` away from `target` on the straight line from `me` (`me` when nearer already).
pub(super) fn approach(target: Position, me: Position, engage: f32) -> Position {
    let d = target.distance(&me).max(0.1);
    let k = (engage / d).min(1.0);
    Position { x: target.x + (me.x - target.x) * k, y: target.y + (me.y - target.y) * k, z: target.z, heading: 0 }
}

/// Where to stand to fight `target` from `range` away without coming within `CLEAR_OF` of any
/// `neighbours`' aggro range (position, reach): of 16 directions at `range` and 0.8 × `range`, the
/// point nearest `from` that the navmesh has (`snap`). `None` if there is none.
pub(super) fn stand_point(target: Position, neighbours: &[(Position, f32)], range: f32, from: Position, snap: impl Fn([f32; 3]) -> Option<[f32; 3]>) -> Option<Position> {
    let mut best: Option<(f32, Position)> = None;
    for r in [range, range * 0.8] {
        for i in 0..16 {
            let a = i as f32 / 16.0 * std::f32::consts::TAU;
            let Some([x, y, z]) = snap([target.x + r * a.cos(), target.y + r * a.sin(), target.z]) else { continue };
            let p = Position { x, y, z, heading: 0 };
            // (the snap may have moved it: still in range, and not up or down a cliff)
            if p.distance(&target) > range + 0.5 || (p.z - target.z).abs() > 4.0 {
                continue;
            }
            if neighbours.iter().any(|(n, reach)| n.distance(&p) <= reach + CLEAR_OF) {
                continue;
            }
            let d = p.distance(&from);
            if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

impl Bot<'_> {
    /// How near this NPC notices us (`aggro_reach` of its template).
    /// (Templates through `travel`, not the brain: that is taken out during quest tasks, and every
    /// monster had the 10 m default on quest walks, TODO 34.12.)
    pub(super) fn reach_of(&self, n: &Npc) -> f32 {
        aggro_reach(self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)))
    }

    fn angle_of(&self, n: &Npc) -> f32 {
        self.travel.as_ref().and_then(|t| t.data.quests.npc(n.info.template_id)).map_or(240.0, |t| t.aggro_angle as f32)
    }

    /// The aggressive monsters around `target` other than `id`, with how near they notice us.
    fn neighbours_of(&self, id: u32, target: Position) -> Vec<(&Npc, f32)> {
        self.world
            .npcs
            .values()
            .filter(|n| n.info.object_id != id && n.info.creature_type == 8 && !n.dead && n.hp_percent > 0)
            .filter(|n| n.position.distance(&target) <= 40.0)
            .map(|n| (n, self.reach_of(n)))
            .filter(|(_, reach)| *reach > 0.0)
            .collect()
    }

    /// The monsters not in the fight yet that come when `id` is hit by someone at `stand`: its friends
    /// near it or near whoever hits it (`AggroEventHandler.isInSupportRange`).
    pub(super) fn friends_called(&self, id: u32, stand: &Position) -> Vec<u32> {
        let Some(data) = self.travel.as_ref().map(|t| &t.data.quests) else { return Vec::new() };
        let Some(target) = self.world.npcs.get(&id).filter(|n| !n.info.player) else { return Vec::new() };
        let Some(hurt) = data.npc(target.info.template_id) else { return Vec::new() };
        self.world
            .npcs
            .values()
            .filter(|n| n.info.object_id != id && n.info.is_attackable() && !n.info.player && n.info.creator == 0 && !n.dead && n.hp_percent > 0)
            .filter(|n| data.npc(n.info.template_id).is_some_and(|t| hears(&n.position, t.aggro_range as f32, &target.position, stand) && data.helps(&t.tribe, &hurt.tribe)))
            .map(|n| n.info.object_id)
            .collect()
    }

    /// Who comes along when `id` is fought from `stand`: the friends it calls, and the aggressive monsters that
    /// have `stand` in range, whichever way they face.
    pub(super) fn come_along(&self, id: u32, stand: &Position) -> HashSet<u32> {
        let Some(target) = self.world.npcs.get(&id) else { return HashSet::new() };
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let see_us = self.neighbours_of(id, target.position).into_iter().filter(|(n, reach)| attackers_at(&[(n.position, n.info.level, *reach)], stand, level) > 0);
        see_us.map(|(n, _)| n.info.object_id).chain(self.friends_called(id, stand)).collect()
    }

    /// How much `ids` are to take on: an elite counts for two, a boss for three.
    fn weight_of(&self, ids: impl IntoIterator<Item = u32>) -> usize {
        ids.into_iter()
            .map(|id| match self.toughness_of(id) {
                Toughness::Normal => 1,
                Toughness::Elite => 2,
                Toughness::Boss => 3,
            })
            .sum()
    }

    /// `stand_point` on our navmesh.
    fn clear_point(&self, target: Position, neighbours: &[(&Npc, f32)], engage: f32) -> Option<Position> {
        let nav = self.nav_map()?;
        let ring: Vec<(Position, f32)> = neighbours.iter().map(|(n, reach)| (n.position, *reach)).collect();
        stand_point(target, &ring, engage, self.world.position, |p| nav.snap(p))
    }

    /// Where to fight `id` from `engage` away so its pack doesn't come along (`stand_point`): only
    /// when walking straight up to it would put us in a neighbour's aggro range (for an
    /// `wary` bot whichever way the neighbour faces, as `too_many_at` counts them); `None`
    /// then means "as usual".
    pub(super) fn pull_point(&self, id: u32, engage: f32) -> Option<Position> {
        let target = self.world.npcs.get(&id)?;
        if target.info.player {
            return None;
        }
        let level = self.world.stats.level.clamp(1, 255) as u8;
        let neighbours = self.neighbours_of(id, target.position);
        if neighbours.is_empty() {
            return None;
        }
        let weak = wary(self.under_geared(), self.world.stats.level as u32, self.helpers_near(target.position));
        let plain = approach(target.position, self.world.position, engage);
        let angle = |n: &Npc| if weak { 360.0 } else { self.angle_of(n) };
        if !neighbours.iter().any(|(n, reach)| would_aggro(&n.position, n.info.level, *reach, angle(n), &plain, level)) {
            return None;
        }
        self.clear_point(target.position, &neighbours, engage)
    }

    /// Going for `id` would bring more monsters at once than we and the group members near it can
    /// take (`too_many`), and there is nowhere to pull it out of its pack from. Only for a `wary`
    /// bot; never for a monster already at us or in a fight with a member, or a player. (Being in a
    /// group used to be enough to go ahead: the group was mostly far away, `WARY_LEVEL`.)
    pub(super) fn too_many_at(&self, id: u32) -> bool {
        if self.fighting_us(id) || self.member_fights(id) {
            return false;
        }
        let Some(target) = self.world.npcs.get(&id).filter(|n| !n.info.player) else { return false };
        let helpers = self.helpers_near(target.position);
        if !wary(self.under_geared(), self.world.stats.level as u32, helpers) {
            return false;
        }
        let engage = self.engage_range_for(id);
        let plain = approach(target.position, self.world.position, engage);
        if !too_many(self.weight_of(self.come_along(id, &plain)), helpers) {
            return false;
        }
        let neighbours = self.neighbours_of(id, target.position);
        // (from a clear point those who would see us stay; the friends next to it come all the same)
        self.clear_point(target.position, &neighbours, engage).is_none_or(|p| too_many(self.weight_of(self.friends_called(id, &p)), helpers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32, heading: u8) -> Position {
        Position { x, y, z: 0.0, heading }
    }

    /// The server's rule: range, the cone in front, the short range all round, the level gap.
    #[test]
    fn aggro_like_the_server() {
        // facing east (heading 0), range 10, cone 240° (±120°)
        let m = at(0.0, 0.0, 0);
        assert!(would_aggro(&m, 30, 10.0, 240.0, &at(8.0, 0.0, 0), 30), "in front, in range");
        assert!(!would_aggro(&m, 30, 10.0, 240.0, &at(11.0, 0.0, 0), 30), "out of range");
        assert!(!would_aggro(&m, 30, 10.0, 240.0, &at(-8.0, 0.0, 0), 30), "behind it");
        assert!(would_aggro(&m, 30, 10.0, 240.0, &at(-3.0, 0.0, 0), 30), "behind but within 4 m");
        assert!(!would_aggro(&m, 30, 10.0, 240.0, &at(8.0, 0.0, 0), 40), "10 levels above it");
        assert!(!would_aggro(&m, 30, 10.0, 0.0, &at(1.0, 0.0, 0), 30), "blind (sangle 0)");
        // facing north (heading 30 = 90°): east of it is 90° off, inside ±120°
        assert!(would_aggro(&at(0.0, 0.0, 30), 30, 10.0, 240.0, &at(8.0, 0.0, 0), 30));
        // a 140° cone (±70°): 90° off is outside
        assert!(!would_aggro(&at(0.0, 0.0, 30), 30, 10.0, 140.0, &at(8.0, 0.0, 0), 30));
        // a short range of half the range below 8 m
        assert!(would_aggro(&m, 30, 6.0, 240.0, &at(-2.9, 0.0, 0), 30) && !would_aggro(&m, 30, 6.0, 240.0, &at(-3.1, 0.0, 0), 30));
    }

    /// Who comes along when we fight at a spot: whichever way they face, not those far below us,
    /// blind or out of range.
    #[test]
    fn attackers_at_a_spot() {
        let here = at(0.0, 0.0, 0);
        // (the first one faces away: heading 0 = east, and we are west of it)
        let pack = [(at(8.0, 0.0, 0), 31, 10.0), (at(0.0, 9.0, 0), 34, 10.0), (at(0.0, -12.0, 0), 34, 10.0), (at(1.0, 0.0, 0), 34, 0.0), (at(2.0, 0.0, 0), 30, 10.0)];
        assert_eq!(attackers_at(&pack, &here, 40), 2, "out of range, blind and ten levels below don't count");
        assert_eq!(attackers_at(&pack, &here, 39), 3);
        assert_eq!(attackers_at(&[], &here, 40), 0);
    }

    /// A friend comes from its aggro range + 2 m, of the one hit or of who hits it, on the same floor.
    #[test]
    fn friends_hear_the_fight() {
        let (hurt, by) = (at(0.0, 0.0, 0), at(20.0, 0.0, 0));
        assert!(hears(&at(-9.9, 0.0, 0), 8.0, &hurt, &by) && !hears(&at(-10.1, 0.0, 0), 8.0, &hurt, &by));
        assert!(hears(&at(29.0, 0.0, 0), 8.0, &hurt, &by), "next to the one who hits it");
        assert!(!hears(&Position { z: 7.0, ..at(1.0, 0.0, 0) }, 8.0, &hurt, &by), "the floor above");
    }

    /// A bot far from its group is on its own; members near make up for one more monster each.
    #[test]
    fn packs_and_helpers() {
        assert!(wary(true, 25, 0) && wary(true, 45, 3), "under-geared: always");
        assert!(wary(false, 40, 0) && !wary(false, 39, 0) && !wary(false, 45, 1));
        assert!(!too_many(1, 0) && too_many(2, 0));
        assert!(!too_many(2, 1) && too_many(3, 1) && !too_many(4, 3));
    }

    /// Up to the engage range on the line from us; no step back when already nearer.
    #[test]
    fn straight_approach() {
        let p = approach(at(0.0, 0.0, 0), at(-50.0, 0.0, 0), 20.0);
        assert!((p.x + 20.0).abs() < 0.01 && p.y.abs() < 0.01, "{p:?}");
        let p = approach(at(0.0, 0.0, 0), at(5.0, 0.0, 0), 20.0);
        assert!((p.x - 5.0).abs() < 0.01, "{p:?}");
    }

    /// A pack member can be pulled from the far side of its neighbours; one in the middle of a
    /// ring can't.
    #[test]
    fn stand_point_clear_of_the_pack() {
        let flat = |p: [f32; 3]| Some(p);
        let target = at(0.0, 0.0, 0);
        // a neighbour 6 m east with a reach of 8: stand west, 20 m out (a caster)
        let east = [(at(6.0, 0.0, 0), 8.0)];
        let p = stand_point(target, &east, 20.0, at(-50.0, 0.0, 0), flat).expect("a point");
        assert!(p.distance(&east[0].0) > 10.0 && p.distance(&target) <= 20.5 && p.x < 0.0, "{p:?}");
        // melee (3 m) next to a neighbour 4 m away with a reach of 8: nowhere
        assert_eq!(stand_point(target, &[(at(4.0, 0.0, 0), 8.0)], 3.0, at(-50.0, 0.0, 0), flat), None);
        // ringed by four neighbours at 8 m with a reach of 10, from 12 m: nowhere
        let ring: Vec<(Position, f32)> = [(8.0, 0.0), (-8.0, 0.0), (0.0, 8.0), (0.0, -8.0)].iter().map(|&(x, y)| (at(x, y, 0), 10.0)).collect();
        assert_eq!(stand_point(target, &ring, 12.0, at(-50.0, 0.0, 0), flat), None);
        // no navmesh there: no point
        assert_eq!(stand_point(target, &east, 20.0, at(-50.0, 0.0, 0), |_| None), None);
    }

    /// Against the server data: `srange` / `sangle` come through (most monsters 5-10 m, 1 600+
    /// at 15 m or more).
    #[test]
    fn aggro_ranges_in_the_server_data() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let monsters: Vec<&NpcTemplate> = data.quests.npcs.values().filter(|t| t.monster).collect();
        let far = monsters.iter().filter(|t| t.aggro_range >= 15).count();
        let typical = monsters.iter().filter(|t| (5..=10).contains(&t.aggro_range)).count();
        eprintln!("{} monsters, {typical} with 5-10 m, {far} with 15 m or more", monsters.len());
        assert!(far > 1000 && typical > far && monsters.iter().any(|t| t.aggro_angle == 240));
    }

    #[test]
    fn reach_from_the_template() {
        assert_eq!(aggro_reach(None), DEFAULT_REACH);
        let mut t = NpcTemplate {
            bound: 0.25,
            attack: None,
            matk: None,
            name: String::new(),
            ai: String::new(),
            level: 1,
            tribe: String::new(),
            func_dialogs: Vec::new(),
            abyss_type: String::new(),
            rating: String::new(),
            rank: 0,
            max_hp: 0,
            monster: true,
            aggro_range: 20,
            aggro_angle: 240,
            attack_range: 2,
        };
        assert_eq!(aggro_reach(Some(&t)), 20.0);
        t.aggro_angle = 0;
        assert_eq!(aggro_reach(Some(&t)), 0.0);
    }
}
