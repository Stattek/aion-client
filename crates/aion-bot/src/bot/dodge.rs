//! Getting out of the way of area attacks.
//!
//! The server picks who is hit when the cast ends, around where the first target (or the caster)
//! is then, by the position in our last CM_MOVE (`TargetRangeProperty`). So whoever is out by then
//! isn't hit; only the first target always is. We run when there is time to get out, else take
//! shelter (a defensive buff that works against it) and fight on.
//!
//! Melee bots at the target of a boss can't get out of its big areas. They save their defensive
//! buffs for those (`save_shelters`), and step out when they wouldn't survive two (`stance`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use aion_client::combat::{Blow, ShelterKind};
use aion_client::movement::{Mover, MIN_UPDATE_INTERVAL, RUN_SPEED, UPDATE_INTERVAL};
use aion_client::world::EnemyCast;
use aion_client::{ClientError, Session};
use aion_data::skills::{AreaShape, Attack, Centre, HitKind};
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::debug;

use super::{path_len, Bot, Goal, State};
use crate::coord::BotName;
use crate::stats::Stats;

/// Bound radius of a player.
const PLAYER_BOUND: f32 = 0.25;
/// How far outside an area we stop, and what the way may be longer than thought.
const CLEAR: f32 = 1.0;
/// This near the edge counts as inside.
const EDGE: f32 = 0.3;
/// Time left out of the count: the way of the cast's start to us and of our position back.
const LAG: Duration = Duration::from_millis(300);
/// How long after a cast's end we still wait for its result.
const AFTER: Duration = Duration::from_millis(300);
/// HP lost this long before and after the end of a cast is put down to it.
const HURT_BEFORE: Duration = Duration::from_millis(150);
const HURT_AFTER: Duration = Duration::from_millis(400);
/// Worth getting out of the way of from this share of our HP on.
const WORTH: f32 = 0.25;
/// Share of an NPC's physical and magical attack that gets through (Sulfur's boss: attack 2 539,
/// normal hits of 1 000 to 1 500).
const PHYSICAL_TAKEN: f32 = 0.5;
const MAGICAL_TAKEN: f32 = 0.7;
/// Directions tried, and how many of the ways out are looked at on the navmesh.
const DIRECTIONS: usize = 24;
const WAYS_CHECKED: usize = 12;
/// No new look for a way out within this, or before something moved this far (m).
const LOOK_AGAIN: Duration = Duration::from_millis(300);
const MOVED: f32 = 1.0;
/// A defensive buff goes out at most this long before the hit.
const SHELTER_WITHIN: Duration = Duration::from_secs(3);
/// One on us already is counted on for a hit only this shortly before it: a normal hit can use it up.
const SURE_OF_IT: Duration = Duration::from_millis(500);
/// A buff that is to go out soon: no other skill until this long after its time.
const QUIET_AFTER: Duration = Duration::from_millis(300);
/// At the pace of normal hits of the last while, dead within as long again: no buff is saved.
const DYING: Duration = Duration::from_secs(5);
/// How far a melee bot stands from the caster.
const MELEE: f32 = 2.0;
/// A foe with big areas farther away than this doesn't matter to us (Sulfur's boss casts at 37 m).
const FOE_NEAR: f32 = 45.0;
/// Kept clear of the areas while waiting outside: their centre moves about with its target.
const WAIT_CLEAR: f32 = 1.5;
/// How far a way out to wait at may be longer than the area is wide.
const WAIT_WAY: f32 = 12.0;
/// Casts farther from us than this aren't logged.
const LOG_WITHIN: f32 = 30.0;
/// The server turns creatures in steps of 3 degrees: cones are taken this much wider.
const TURN_STEP: f32 = 3.0;

/// (NPC template, skill) -> share of our max HP it took when it hit, all bots together.
static TAKEN: LazyLock<Mutex<HashMap<(u32, u16), f32>>> = LazyLock::new(Default::default);
/// NPC template -> HP its hits took.
static NORMAL_HITS: LazyLock<Mutex<HashMap<u32, f32>>> = LazyLock::new(Default::default);

/// NPC template -> the areas we saw it cast that nobody gets out of from next to its target, by
/// skill, all bots together: one cast is enough for everyone to be ready for the next.
static AREAS: LazyLock<Mutex<HashMap<u32, HashMap<u16, KnownArea>>>> = LazyLock::new(Default::default);

#[derive(Debug, Clone, Copy)]
struct KnownArea {
    attack: Attack,
    /// HP it takes, as thought before it hit anyone (`TAKEN` then).
    hp: f32,
    /// How far it reaches from its centre.
    radius: f32,
}

/// A foe whose areas nobody next to it gets out of, and that cost us a good part of our HP.
#[derive(Debug, Clone)]
pub(super) struct AreaFoe {
    pub(super) id: u32,
    pub(super) npc: u32,
    /// Of our max HP, by the worst of them.
    pub(super) share: f32,
    /// How far they reach from its target.
    pub(super) radius: f32,
    /// What they are, with the HP they take.
    blows: Vec<(Attack, f32)>,
}

/// Mean that leans to what came lately.
fn learn<K: std::hash::Hash + Eq>(map: &Mutex<HashMap<K, f32>>, key: K, seen: f32) {
    map.lock().unwrap_or_else(|e| e.into_inner()).entry(key).and_modify(|v| *v += (seen - *v) / 3.0).or_insert(seen);
}

fn known<K: std::hash::Hash + Eq>(map: &Mutex<HashMap<K, f32>>, key: &K) -> Option<f32> {
    map.lock().unwrap_or_else(|e| e.into_inner()).get(key).copied()
}

/// An area attack placed in the world.
#[derive(Debug, Clone, Copy)]
struct Area {
    shape: AreaShape,
    /// The first target, or the caster (`shape.centre`).
    centre: Position,
    centre_bound: f32,
    caster: Position,
    caster_bound: f32,
    /// Where the caster looks, degrees.
    facing: f32,
}

impl Area {
    /// Whether it hits a player at `p` (`TargetRangeProperty.checkRange`); `margin` m larger on all
    /// sides.
    fn hits(&self, p: &Position, margin: f32) -> bool {
        let s = &self.shape;
        if (p.z - self.centre.z).abs() > s.altitude + margin {
            return false;
        }
        if s.inner > 0.0 && p.distance(&self.centre) < s.inner + self.centre_bound + PLAYER_BOUND - margin {
            return false;
        }
        if s.dist <= 0.0 {
            return p.distance(&self.centre) < s.radius + self.centre_bound + PLAYER_BOUND + margin;
        }
        let (dx, dy) = (p.x - self.caster.x, p.y - self.caster.y);
        let length = s.dist + self.caster_bound + PLAYER_BOUND + margin;
        let facing = if s.back { self.facing + 180.0 } else { self.facing };
        if s.angle > 0.0 {
            // a cone, or all around the caster
            if p.distance(&self.caster) >= length {
                return false;
            }
            let half = s.angle / 2.0 + TURN_STEP;
            if half >= 180.0 {
                return true;
            }
            let off = (dy.atan2(dx).to_degrees() - facing + 540.0).rem_euclid(360.0) - 180.0;
            let past = off.abs() - half;
            return past <= 0.0 || (if past < 90.0 { dx.hypot(dy) * past.to_radians().sin() } else { dx.hypot(dy) }) < margin;
        }
        // a lane
        let (sin, cos) = facing.to_radians().sin_cos();
        let along = dx * cos + dy * sin;
        let across = (dy * cos - dx * sin).hypot(p.z - self.caster.z);
        along >= -margin && along <= length && across <= s.radius / 2.0 + PLAYER_BOUND + margin
    }

    /// What to run away from.
    fn origin(&self) -> Position {
        if self.shape.dist > 0.0 { self.caster } else { self.centre }
    }
}

/// How far we get before a cast lands in `left`.
fn reach(left: Duration, speed: f32) -> f32 {
    left.saturating_sub(LAG).as_secs_f32() * speed
}

/// How far an area reaches, when it is so wide that nobody next to its target (or the caster, whose
/// it is) runs out of it during the cast. Cones and lanes are left sideways.
fn inescapable(shape: &AreaShape, cast: Duration) -> Option<f32> {
    let around_caster = shape.dist > 0.0;
    if shape.inner > 0.0 || (around_caster && shape.angle < 300.0) {
        return None;
    }
    let radius = if around_caster { shape.dist } else { shape.radius };
    let from = if around_caster || shape.centre == Centre::Caster { MELEE } else { 0.0 };
    (radius + CLEAR - from > reach(cast, RUN_SPEED)).then_some(radius)
}

/// HP lost to normal hits within `DYING`: `damage` without what came with an area (`landed`).
fn lost_to_hits(damage: &[(Instant, u32)], landed: &[Instant], now: Instant) -> u32 {
    let of_area = |at: Instant| landed.iter().any(|l| at + HURT_BEFORE >= *l && at <= *l + HURT_AFTER);
    damage.iter().filter(|(at, _)| now.saturating_duration_since(*at) < DYING && !of_area(*at)).map(|(_, d)| d).sum()
}

/// `DIRECTIONS` angles (radians), straight away from `origin` first, then fanning out.
fn directions(origin: &Position, from: &Position) -> impl Iterator<Item = f32> {
    let base = (from.y - origin.y).atan2(from.x - origin.x);
    (0..DIRECTIONS).map(move |k| {
        let turn = k.div_ceil(2) as f32 * std::f32::consts::TAU / DIRECTIONS as f32;
        if k % 2 == 1 { base + turn } else { base - turn }
    })
}

fn step(from: &Position, angle: f32, d: f32) -> Position {
    Position { x: from.x + d * angle.cos(), y: from.y + d * angle.sin(), ..*from }
}

/// The nearest points clear of all `areas` within `reach` of `from`, one per direction, nearest
/// first, on open ground.
fn ways_out(areas: &[Area], from: &Position, reach: f32) -> Vec<(Position, f32)> {
    let Some(first) = areas.first() else { return Vec::new() };
    let steps = (reach / 0.25).max(0.0) as usize;
    let mut out: Vec<(Position, f32)> = directions(&first.origin(), from)
        .filter_map(|angle| {
            (1..=steps).map(|k| k as f32 * 0.25).map(|d| (step(from, angle, d), d)).find(|(p, _)| !areas.iter().any(|a| a.hits(p, CLEAR)))
        })
        .collect();
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

/// We are the centre of an area `edge` m wide: where to go within `reach` so that fewer of
/// `friends` are in it, best first.
fn steps_away(from: &Position, friends: &[Position], edge: f32, reach: f32) -> Vec<(Position, f32)> {
    let hit = |p: &Position| friends.iter().filter(|f| f.distance(p) < edge).count();
    let now = hit(from);
    if now == 0 || reach < 1.0 {
        return Vec::new();
    }
    let n = friends.len() as f32;
    let middle = friends.iter().fold(Position { z: from.z, ..Default::default() }, |m, f| Position { x: m.x + f.x / n, y: m.y + f.y / n, ..m });
    let mut out: Vec<(usize, Position, f32)> = directions(&middle, from)
        .flat_map(|angle| [0.5, 1.0].map(|part| (step(from, angle, reach * part), reach * part)))
        .map(|(p, d)| (hit(&p), p, d))
        .filter(|(hit, ..)| *hit < now)
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.total_cmp(&b.2)));
    out.into_iter().map(|(_, p, d)| (p, d)).collect()
}

/// An NPC's physical and magical attack by level (`NpcStatCalculation`).
fn attack_of(level: u8, rating: &str, rank: u8) -> (f32, f32) {
    let l = level as f32;
    let (p, m) = match rating {
        "ELITE" => (1.7, 0.5),
        "HERO" => (2.4, 0.6),
        "LEGENDARY" => (2.6, 1.1),
        _ => (1.0, 0.4),
    };
    let (rank_p, rank_m) = match rank {
        0 => (1.0, 1.0),
        1 => (1.2, 1.45),
        2 => (1.6, 1.45),
        3 => (1.65, 1.7),
        4 => (1.7, 1.7),
        _ => (1.85, 1.7),
    };
    ((-0.0007 * l.powi(3) + 0.1 * l * l + 5.3 * l) * p * rank_p, 20.0 * l * m * rank_m)
}

/// HP a skill's instant damage takes, roughly.
fn damage_of(hit: HitKind, percent_of_hp: u32, attack: f32, matk: f32, max_hp: f32) -> f32 {
    let more = |percent: u32| percent as f32 / 100.0;
    let hit = match hit {
        HitKind::None => 0.0,
        HitKind::Weapon { percent, flat } => (attack * (1.0 + more(percent)) + flat as f32) * PHYSICAL_TAKEN,
        HitKind::Magic { percent, flat } => (matk * more(percent) + flat as f32) * MAGICAL_TAKEN,
    };
    hit + max_hp * more(percent_of_hp)
}

/// An enemy's area cast, from its start until we know what it did to us.
#[derive(Debug, Clone)]
struct Tracked {
    cast: EnemyCast,
    shape: AreaShape,
    name: String,
    /// The caster's template (0: a player).
    npc: u32,
    caster_bound: f32,
    /// HP it takes from us, our max HP being what it is now.
    damage: f32,
    attack: Attack,
    controls: bool,
    shared: bool,
    /// What we did about it.
    decision: Option<&'static str>,
    /// A defensive buff is up for it.
    sheltered: bool,
    /// The last look for a way out: when, the area's centre and we then.
    looked: Option<(Instant, Position, Position)>,
    /// In it, as of the last step before it ended.
    inside: bool,
    /// Its end.
    ended: Option<Instant>,
}

impl Tracked {
    /// Hit whatever it does.
    fn is_target(&self, who: u32) -> bool {
        self.shape.centre == Centre::Target && self.cast.target == Some(who)
    }

    /// Worth getting out of the way of with `hp` left.
    fn worth(&self, hp: f32) -> bool {
        !self.shared && (self.controls || self.damage >= WORTH * hp)
    }
}

/// A way out we are on, or the wait at its end.
#[derive(Debug, Clone, Copy)]
struct Run {
    caster: u32,
    goal: Position,
    /// Where we were, or were about to be.
    stood: Position,
    until: Instant,
    /// Whom we fought.
    back: Option<u32>,
    looked: Instant,
}

#[derive(Debug, Default)]
pub(super) struct Dodge {
    tracked: Vec<Tracked>,
    run: Option<Run>,
    /// The mover sends its position more often because of us.
    hurried: bool,
    /// The last loss of HP looked at (`note_normal_hit`).
    hurt: Option<Instant>,
    /// When areas we were in landed, the last few seconds.
    landed: Vec<Instant>,
}

/// A tracked cast that is a danger to us now.
#[derive(Debug, Clone, Copy)]
struct Danger {
    caster: u32,
    area: Area,
    lands: Instant,
    on_us: bool,
}

impl Bot<'_> {
    /// Every step on our feet: out of the way of area attacks, and away from them altogether while
    /// we wouldn't survive them (`step_out_tick`). True when it took the turn.
    pub(super) fn dodge_tick(&mut self, s: &Session) -> Result<bool, ClientError> {
        self.save_shelters();
        if self.dodge_areas(s)? {
            return Ok(true);
        }
        self.step_out_tick(s)
    }

    /// Gets us out of an area attack that is coming, waits until it has landed and goes back.
    fn dodge_areas(&mut self, s: &Session) -> Result<bool, ClientError> {
        self.note_normal_hit();
        if self.world.enemy_casts.is_empty() && self.dodge.tracked.is_empty() && self.dodge.run.is_none() {
            self.hurry(false);
            return Ok(false);
        }
        let now = Instant::now();
        self.track_casts(now);
        let hp = self.world.stats.hp as f32;
        let mut dangers: Vec<Danger> = self
            .dodge
            .tracked
            .iter()
            .filter(|t| t.ended.is_none() && t.cast.lands > now && t.worth(hp))
            .filter_map(|t| Some(Danger { caster: t.cast.caster, area: self.area_of(t)?, lands: t.cast.lands, on_us: t.is_target(self.world.me) }))
            .collect();
        dangers.sort_by_key(|d| d.lands);
        if !self.free_to_dodge() {
            self.dodge.run = None;
            if self.world.held() && !self.world.dead {
                let here = self.here();
                dangers.retain(|d| d.on_us || d.area.hits(&here, EDGE));
                for d in &dangers {
                    self.decide(d.caster, "held, can't move");
                }
                // (rooted we can cast, stunned or in the air only Remove Shock)
                if let Some(d) = dangers.first() {
                    return self.take_shelter(s, d.caster, now);
                }
            }
            return Ok(false);
        }
        // (something else took us over: a fight that came to us)
        if !matches!(self.state, State::Idle { .. } | State::Moving { goal: Goal::Dodge { .. }, .. }) {
            self.dodge.run = None;
        }
        match self.dodge.run {
            Some(run) => self.go_on(s, run, &dangers, now),
            None => self.look_out(s, &dangers, now),
        }
    }

    /// How long until a dangerous area attack (by its damage) lands on `who`, us or a friend, where
    /// it stands now.
    pub(super) fn area_hits_soon(&self, who: u32) -> Option<Duration> {
        if self.dodge.tracked.is_empty() {
            return None;
        }
        let at = self.world.position_of(who)?;
        let hp = if who == self.world.me {
            self.world.stats.hp as f32
        } else {
            let f = self.world.friends.get(&who)?;
            let max = if f.max_hp > 0 { f.max_hp } else { self.world.stats.max_hp };
            max as f32 * f.hp_percent as f32 / 100.0
        };
        let now = Instant::now();
        self.dodge
            .tracked
            .iter()
            .filter(|t| t.ended.is_none() && t.cast.lands > now && t.damage >= WORTH * hp)
            .filter(|t| t.is_target(who) || self.area_of(t).is_some_and(|a| a.hits(&at, 0.0)))
            .map(|t| t.cast.lands - now)
            .min()
    }

    /// We died: what the areas landing just now had to do with it (`dodge_tick` doesn't run any more).
    /// The worst of those that hit us (caster, skill).
    pub(super) fn dodge_died(&mut self) -> Option<(u32, u16)> {
        let now = Instant::now();
        let tracked = std::mem::take(&mut self.dodge.tracked);
        let landed = |t: &&Tracked| t.cast.lands <= now + HURT_BEFORE && t.ended.is_none_or(|at| at + HURT_BEFORE >= t.cast.lands);
        for t in tracked.iter().filter(landed) {
            self.log_outcome(t, true);
        }
        let killer = tracked.iter().filter(landed).filter(|t| t.inside).max_by(|a, b| a.damage.total_cmp(&b.damage));
        self.dodge.run = None;
        self.stance.out = None;
        killer.map(|t| (t.cast.caster, t.cast.skill_id))
    }

    /// Whom we fight or are on the way to.
    pub(super) fn fought(&self) -> Option<u32> {
        match self.state {
            State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => Some(target),
            _ => None,
        }
    }

    /// The tough foe near us, in a fight, whose areas cost us the most, if they are of the kind
    /// nobody next to its target gets out of.
    pub(super) fn area_foe(&self) -> Option<AreaFoe> {
        let table = AREAS.lock().unwrap_or_else(|e| e.into_inner());
        if table.is_empty() {
            return None;
        }
        let here = self.here();
        let max_hp = self.world.stats.max_hp.max(1) as f32;
        let fought = self.fought();
        self.world
            .npcs
            .values()
            .filter(|n| !n.dead && !n.info.player && n.info.is_attackable())
            .filter_map(|n| {
                let areas = table.get(&n.info.template_id)?;
                let (id, npc) = (n.info.object_id, n.info.template_id);
                if n.position.distance(&here) > FOE_NEAR || !(fought == Some(id) || self.foe_target(id).is_some()) || !self.tough_foe(id) {
                    return None;
                }
                let mut foe = AreaFoe { id, npc, share: 0.0, radius: 0.0, blows: Vec::new() };
                for (skill, a) in areas {
                    let share = known(&TAKEN, &(npc, *skill)).unwrap_or(a.hp / max_hp).min(1.0);
                    if share >= WORTH {
                        foe.share = foe.share.max(share);
                        foe.radius = foe.radius.max(a.radius);
                        foe.blows.push((a.attack, share * max_hp));
                    }
                }
                (!foe.blows.is_empty()).then_some(foe)
            })
            .max_by(|a, b| a.share.total_cmp(&b.share))
    }

    /// Melee bots keep their defensive buffs for the big areas of the foe at hand, unless normal
    /// hits are about to kill them.
    fn save_shelters(&mut self) {
        let melee = !super::ranged_class(self.class_now());
        let dying = || {
            let lost = lost_to_hits(&self.world.damage, &self.dodge.landed, Instant::now());
            lost > 0 && lost >= self.world.stats.hp
        };
        let blows = if melee && !dying() { self.area_foe().map(|f| f.blows).unwrap_or_default() } else { Vec::new() };
        if let Some(book) = self.skills.as_mut() {
            book.save_for(blows);
        }
    }

    /// The circles `foe`'s areas can come down on: around its target, and around itself.
    fn circles_of(&self, foe: &AreaFoe) -> Vec<Area> {
        let radius = foe.radius + WAIT_CLEAR;
        let shape = AreaShape { centre: Centre::Target, radius, altitude: radius, dist: 0.0, angle: 0.0, back: false, inner: 0.0 };
        let Some(caster) = self.world.position_of(foe.id) else { return Vec::new() };
        let target = self.foe_target(foe.id).filter(|id| *id != self.world.me).and_then(|id| self.world.position_of(id));
        let circle = |centre: Position| Area { shape, centre, centre_bound: PLAYER_BOUND, caster, caster_bound: 0.0, facing: 0.0 };
        target.into_iter().chain([caster]).map(circle).collect()
    }

    /// Whether `foe`'s areas can hit us where we are, or within `margin` m of it.
    pub(super) fn in_reach_of_areas(&self, foe: &AreaFoe, margin: f32) -> bool {
        let here = self.here();
        self.circles_of(foe).iter().any(|a| a.hits(&here, margin))
    }

    /// The nearest way to where `foe`'s areas don't reach.
    pub(super) fn way_clear_of(&mut self, foe: &AreaFoe) -> Option<Vec<[f32; 3]>> {
        let here = self.here();
        let areas = self.circles_of(foe);
        let reach = foe.radius + WAIT_WAY;
        self.first_walkable(&ways_out(&areas, &here, reach), &areas, here, reach).map(|(_, way)| way)
    }

    /// Where we are, on the way too.
    pub(super) fn here(&self) -> Position {
        match &self.state {
            State::Moving { mover, .. } => mover.position(),
            _ => self.world.position,
        }
    }

    /// On our feet, able to walk, and in the middle of nothing a move would spoil.
    pub(super) fn free_to_dodge(&self) -> bool {
        let w = &self.world;
        !w.dead
            && !w.flying
            && !w.on_transport
            && !w.held()
            && match &self.state {
                State::Idle { .. } | State::Attacking { .. } | State::Looting { .. } | State::Gathering { .. } => true,
                State::Moving { goal, .. } => !matches!(goal, Goal::FlyTo { .. } | Goal::Rings { .. } | Goal::WindEntry { .. } | Goal::Flee { .. }),
                _ => false,
            }
    }

    /// Position updates as often as the server takes them while an area is coming.
    fn hurry(&mut self, on: bool) {
        if !on && !self.dodge.hurried {
            return;
        }
        if let State::Moving { mover, .. } = &mut self.state {
            mover.set_update_interval(if on { MIN_UPDATE_INTERVAL } else { UPDATE_INTERVAL });
        }
        self.dodge.hurried = on;
    }

    /// What an NPC's hits take, from the losses of HP that come with its attacks.
    fn note_normal_hit(&mut self) {
        let Some(&(at, lost)) = self.world.damage.last() else { return };
        if self.dodge.hurt.replace(at) == Some(at) || self.dodge.tracked.iter().any(|t| t.ended.is_some()) {
            return;
        }
        let Some((by, hit_at)) = self.world.attacked_by else { return };
        let apart = at.max(hit_at) - at.min(hit_at);
        if let Some(n) = self.world.npcs.get(&by).filter(|n| !n.info.player && apart < HURT_BEFORE) {
            learn(&NORMAL_HITS, n.info.template_id, lost as f32);
        }
    }

    /// Takes on new casts, notes the end of others and logs what they did to us.
    fn track_casts(&mut self, now: Instant) {
        let mut tracked = std::mem::take(&mut self.dodge.tracked);
        let casts: Vec<EnemyCast> = self.world.enemy_casts_now().copied().collect();
        for t in tracked.iter_mut().filter(|t| t.ended.is_none()) {
            if casts.contains(&t.cast) && now < t.cast.lands + AFTER {
                let here = self.here();
                t.inside = t.is_target(self.world.me) || self.area_of(t).is_some_and(|a| a.hits(&here, 0.0));
            } else {
                // (no result came: when it should have)
                let ended = if now < t.cast.lands + AFTER { now } else { t.cast.lands };
                t.ended = Some(ended);
                if t.inside {
                    self.dodge.landed.retain(|l| now.saturating_duration_since(*l) < 2 * DYING);
                    self.dodge.landed.push(ended);
                }
            }
        }
        for cast in casts {
            if now < cast.lands && !tracked.iter().any(|t| t.cast == cast) {
                tracked.extend(self.new_cast(cast));
            }
        }
        let mut left = Vec::with_capacity(tracked.len());
        for t in tracked {
            match t.ended {
                // broken off
                Some(at) if at + HURT_BEFORE < t.cast.lands => debug!(skill = t.cast.skill_id, name = t.name, npc = t.npc, decision = t.decision, "area attack broken off"),
                Some(at) if now >= at + HURT_AFTER => self.log_outcome(&t, false),
                _ => left.push(t),
            }
        }
        self.dodge.tracked = left;
    }

    /// `cast`, if it is an area attack of an enemy.
    fn new_cast(&self, cast: EnemyCast) -> Option<Tracked> {
        let data = &self.travel.as_ref()?.data;
        let skill = data.skills.get(cast.skill_id)?;
        let shape = skill.shape.filter(|_| matches!(skill.target_relation.as_str(), "ENEMY" | "ALL"))?;
        let caster = self.world.npcs.get(&cast.caster).filter(|n| n.info.is_attackable() || n.info.is_enemy_player())?;
        let info = &caster.info;
        let template = data.quests.npc(info.template_id).filter(|_| !info.player);
        let max_hp = self.world.stats.max_hp as f32;
        let damage = known(&TAKEN, &(info.template_id, cast.skill_id)).map(|share| share * max_hp).unwrap_or_else(|| {
            let level = if info.level > 0 { info.level } else { self.my_level() };
            // (a player hits about as hard as an elite)
            let (attack, matk) = template.map_or_else(|| attack_of(level, "ELITE", 0), |t| attack_of(level, &t.rating, t.rank));
            let own = template.and_then(|t| t.attack).map(|a| a as f32);
            let seen = || known(&NORMAL_HITS, &info.template_id).filter(|_| !info.player).map(|hit| hit / PHYSICAL_TAKEN);
            let matk = template.and_then(|t| t.matk).map_or(matk, |m| m as f32);
            damage_of(skill.hit, skill.hit_max_hp, own.or_else(seen).unwrap_or(attack), matk, max_hp)
        });
        if let (Some(attack), Some(radius)) = (skill.attack, inescapable(&shape, cast.lands - cast.started).filter(|_| !info.player && !skill.shared_damage)) {
            let mut table = AREAS.lock().unwrap_or_else(|e| e.into_inner());
            table.entry(info.template_id).or_default().entry(cast.skill_id).or_insert(KnownArea { attack, hp: damage, radius });
        }
        Some(Tracked {
            cast,
            shape,
            name: skill.name.clone(),
            npc: info.template_id,
            caster_bound: template.map_or(PLAYER_BOUND, |t| t.bound),
            damage,
            // (no damage of its own: nothing wards it off for sure)
            attack: skill.attack.unwrap_or(Attack { sure: true, ..Attack::default() }),
            controls: skill.controls,
            shared: skill.shared_damage,
            decision: None,
            sheltered: false,
            looked: None,
            inside: false,
            ended: None,
        })
    }

    /// Where it is now: it follows its first target.
    fn area_of(&self, t: &Tracked) -> Option<Area> {
        let caster = self.world.position_of(t.cast.caster)?;
        let target = t.cast.target.filter(|id| *id != t.cast.caster);
        let (centre, centre_bound) = match t.shape.centre {
            Centre::Caster => (caster, t.caster_bound),
            Centre::Target => match target {
                Some(id) => {
                    let npc = self.world.npcs.get(&id).filter(|n| !n.info.player);
                    let bound = npc.and_then(|n| self.travel.as_ref()?.data.quests.npc(n.info.template_id)).map_or(PLAYER_BOUND, |n| n.bound);
                    (self.world.position_of(id)?, bound)
                }
                None if t.cast.target.is_some() => (caster, t.caster_bound),
                // (at a point on the ground: we aren't told where)
                None => return None,
            },
        };
        // (it turns to its target when it casts)
        let at = target.or_else(|| self.foe_target(t.cast.caster)).and_then(|id| self.world.position_of(id)).filter(|p| p.distance_2d(&caster) > 0.1);
        let facing = at.map_or(caster.heading as f32 * 3.0, |p| (p.y - caster.y).atan2(p.x - caster.x).to_degrees());
        Some(Area { shape: t.shape, centre, centre_bound, caster, caster_bound: t.caster_bound, facing })
    }

    fn tracked_mut(&mut self, caster: u32) -> Option<&mut Tracked> {
        self.dodge.tracked.iter_mut().find(|t| t.cast.caster == caster && t.ended.is_none())
    }

    /// Notes what we do about a cast, and logs it the first time.
    fn decide(&mut self, caster: u32, decision: &'static str) {
        let Some(t) = self.tracked_mut(caster) else { return };
        if t.decision.replace(decision).is_none() {
            let t = t.clone();
            self.log_cast(&t, decision);
        }
    }

    fn log_cast(&self, t: &Tracked, decision: &str) {
        let here = self.here();
        let centre = self.area_of(t).map_or(here, |a| a.centre);
        let target = t.cast.target.map(|id| {
            if id == self.world.me {
                return "us".to_string();
            }
            let member = || self.world.group.as_ref()?.members.get(&id)?.info.name.as_deref();
            match self.world.friends.get(&id).map(|f| f.name.as_str()).or_else(member) {
                Some(name) => BotName(name).to_string(),
                None => format!("{id}"),
            }
        });
        debug!(
            skill = t.cast.skill_id,
            name = t.name,
            npc = t.npc,
            caster = t.cast.caster,
            cast_ms = (t.cast.lands - t.cast.started).as_millis() as u64,
            left_ms = t.cast.lands.saturating_duration_since(Instant::now()).as_millis() as u64,
            radius = t.shape.radius,
            dist = t.shape.dist,
            angle = t.shape.angle,
            target,
            distance = format_args!("{:.1}", here.distance(&centre)),
            speed = format_args!("{:.1}", self.run_speed()),
            expected = t.damage as u32,
            hp = self.world.stats.hp,
            controls = t.controls,
            decision,
            "enemy area attack"
        );
    }

    /// It has landed: what it did to us.
    fn log_outcome(&self, t: &Tracked, died: bool) {
        let at = t.ended.unwrap_or(t.cast.lands);
        let lost: u32 = self.world.damage.iter().filter(|(w, _)| *w + HURT_BEFORE >= at && *w <= at + HURT_AFTER).map(|(_, d)| d).sum();
        let max_hp = self.world.stats.max_hp.max(1);
        // never a threat to us: one line, now that it is over
        if t.decision.is_none() {
            let near = self.area_of(t).is_some_and(|a| a.centre.distance(&self.here()) <= LOG_WITHIN);
            if t.inside {
                let why = if t.shared {
                    "sharing its damage"
                } else if t.is_target(self.world.me) {
                    "its target"
                } else {
                    "too weak to dodge"
                };
                self.log_cast(t, why);
            } else if near {
                self.log_cast(t, "outside");
            }
        }
        if t.inside && lost > 0 && !t.sheltered {
            let share = (lost as f32 / max_hp as f32).min(1.0);
            // (dead: it took what we had left, not what it can)
            let share = if died { share.max((t.damage / max_hp as f32).min(1.0)) } else { share };
            learn(&TAKEN, (t.npc, t.cast.skill_id), share);
        }
        if t.inside || t.decision.is_some() {
            // (others hit us too: out of it, only a loss of its size may be its doing)
            let hit = lost > 0 && (t.inside || lost as f32 >= t.damage * 0.5);
            debug!(skill = t.cast.skill_id, name = t.name, npc = t.npc, decision = t.decision, inside = t.inside, hit, lost_percent = lost * 100 / max_hp, sheltered = t.sheltered, died, "area attack landed");
        }
    }

    /// Standing, fighting or walking: is an area coming, and what about it?
    fn look_out(&mut self, s: &Session, dangers: &[Danger], now: Instant) -> Result<bool, ClientError> {
        let here = self.here();
        let speed = self.run_speed();
        // where we will be when it lands
        let there = |d: &Danger| match &self.state {
            State::Moving { mover, .. } => mover.ahead((d.lands - now).as_secs_f32() * speed),
            _ => here,
        };
        let threats: Vec<(Danger, Position)> = dangers.iter().map(|d| (*d, there(d))).filter(|(d, there)| d.on_us || d.area.hits(&here, EDGE) || d.area.hits(there, EDGE)).collect();
        self.hurry(!threats.is_empty());
        let back = match self.state {
            State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => Some(target),
            _ => None,
        };
        let run = |d: &Danger| Run { caster: d.caster, goal: here, stood: here, until: d.lands + AFTER, back, looked: now };
        // the ones we can get out of first
        let Some((d, there)) = threats.iter().find(|(d, _)| !d.on_us).copied() else {
            let Some((d, _)) = threats.first().copied() else { return Ok(false) };
            return self.as_its_target(s, d, run(&d), now);
        };
        let run = run(&d);
        if !d.area.hits(&here, EDGE) {
            // about to walk into it
            self.decide(d.caster, "waiting outside");
            self.stop_moving(s)?;
            self.state = State::Idle { until: run.until };
            self.dodge.run = Some(Run { stood: there, ..run });
            return Ok(true);
        }
        if !d.area.hits(&there, EDGE) {
            self.decide(d.caster, "walking out of it anyway");
            return Ok(false);
        }
        // no way out a moment ago, and nothing changed
        let looked = self.tracked_mut(d.caster).and_then(|t| t.looked);
        if looked.is_some_and(|(at, centre, we)| now < at + LOOK_AGAIN || (centre.distance(&d.area.centre) < MOVED && we.distance(&here) < MOVED)) {
            return self.take_shelter(s, d.caster, now);
        }
        let left = d.lands - now;
        // a heal that lands in time to get out after it
        if let Some(cast) = self.friendly_cast_left() {
            if self.find_way_out(dangers, d, here, reach(left.saturating_sub(cast), speed)).is_some() {
                return Ok(true);
            }
        }
        match self.find_way_out(dangers, d, here, reach(left, speed)) {
            Some((goal, way)) => {
                self.decide(d.caster, "getting out");
                self.run_to(s, Run { goal, ..run }, here, &way)?;
                Ok(true)
            }
            None => {
                // (a leap takes us farther than we can run by then)
                let areas: Vec<Area> = dangers.iter().filter(|d| !d.on_us).map(|d| d.area).collect();
                if let Some(goal) = self.leap_out(s, here, left, |p| !areas.iter().any(|a| a.hits(p, CLEAR)))? {
                    self.decide(d.caster, "leaping out");
                    self.dodge.run = Some(Run { goal, ..run });
                    self.state = State::Idle { until: run.until };
                    return Ok(true);
                }
                self.decide(d.caster, "no time to get out");
                if let Some(t) = self.tracked_mut(d.caster) {
                    t.looked = Some((now, d.area.centre, here));
                }
                self.take_shelter(s, d.caster, now)
            }
        }
    }

    /// It is on us, wherever we go: away from the others with it, unless we are the tank.
    fn as_its_target(&mut self, s: &Session, d: Danger, run: Run, now: Instant) -> Result<bool, ClientError> {
        let sheltered = self.take_shelter(s, d.caster, now)?;
        if self.tracked_mut(d.caster).is_none_or(|t| t.decision.is_some()) {
            return Ok(sheltered);
        }
        if self.is_tank(self.world.me) {
            self.decide(d.caster, "its target: a tank holds still");
            return Ok(sheltered);
        }
        let here = run.goal;
        let circle = d.area.shape.dist <= 0.0 && d.area.shape.inner <= 0.0;
        if circle && self.friendly_cast_left().is_none() {
            let friends: Vec<Position> = self.world.friends.values().filter(|f| !f.dead && !f.flying).map(|f| f.position).collect();
            let reach = reach(d.lands - now, self.run_speed()) - CLEAR;
            let steps = steps_away(&here, &friends, d.area.shape.radius + 2.0 * PLAYER_BOUND, reach);
            if let Some((goal, way)) = self.first_walkable(&steps, &[], here, reach) {
                self.decide(d.caster, "its target: away from the others");
                self.run_to(s, Run { goal, ..run }, here, &way)?;
                return Ok(true);
            }
        }
        self.decide(d.caster, "its target");
        Ok(sheltered)
    }

    /// On the way out, or waiting there.
    fn go_on(&mut self, s: &Session, mut run: Run, dangers: &[Danger], now: Instant) -> Result<bool, ClientError> {
        let here = self.here();
        // what else is coming down on where we fought: one wait for all of it
        for d in dangers.iter().filter(|d| d.caster == run.caster || d.on_us || d.area.hits(&run.stood, EDGE)) {
            run.until = run.until.max(d.lands + AFTER);
        }
        let coming = dangers.iter().any(|d| d.caster == run.caster || d.area.hits(&run.stood, EDGE));
        let over = !coming && self.dodge.tracked.iter().all(|t| t.cast.caster != run.caster || t.ended.is_some());
        if over || now >= run.until {
            return self.go_back(s, run, now);
        }
        // the area moved over the spot, or another one comes down there
        if let Some(d) = dangers.iter().find(|d| !d.on_us && d.area.hits(&run.goal, EDGE)).copied() {
            if now >= run.looked + LOOK_AGAIN {
                run.looked = now;
                if let Some((goal, way)) = self.find_way_out(dangers, d, here, reach(d.lands - now, self.run_speed())) {
                    self.decide(d.caster, "getting out");
                    return self.run_to(s, Run { goal, ..run }, here, &way).map(|()| true);
                }
                self.decide(d.caster, "no time to get out");
            }
            if self.take_shelter(s, d.caster, now)? {
                self.dodge.run = Some(run);
                return Ok(true);
            }
        }
        self.dodge.run = Some(run);
        // (it hits us out here too)
        if let Some(d) = dangers.iter().find(|d| d.on_us) {
            if self.take_shelter(s, d.caster, now)? {
                return Ok(true);
            }
        }
        if self.keep_walking(s, run.until)? {
            return Ok(true);
        }
        self.state = State::Idle { until: run.until };
        // out here: heals, and attacks that reach
        if self.try_heal_group(s)? {
            return Ok(true);
        }
        if let Some((id, at)) = run.back.and_then(|id| Some((id, self.world.npcs.get(&id).filter(|n| !n.dead)?.position))) {
            let distance = at.distance(&self.world.position);
            if distance <= self.reach() && !self.skills.as_ref().is_none_or(|b| b.busy()) {
                self.face(s, &at)?;
                self.try_skill(s, Some((id, distance)))?;
            }
        }
        Ok(true)
    }

    /// A step on the way we are on; there, we idle `until`. False when we aren't on one.
    pub(super) fn keep_walking(&mut self, s: &Session, until: Instant) -> Result<bool, ClientError> {
        let speed = self.speed_now();
        let State::Moving { mover, .. } = &mut self.state else { return Ok(false) };
        if let Some(p) = mover.set_speed(speed) {
            s.send(p)?;
        }
        self.world.position = mover.position();
        let (packet, finished) = mover.tick();
        if finished {
            self.world.position = mover.destination();
            self.state = State::Idle { until };
        }
        if let Some(p) = packet {
            s.send(p)?;
        }
        Ok(true)
    }

    /// It is over: back to whom we fought.
    fn go_back(&mut self, s: &Session, run: Run, now: Instant) -> Result<bool, ClientError> {
        let standing = matches!(self.state, State::Idle { .. });
        // (a cast from out here first)
        if standing && self.skills.as_ref().is_some_and(|b| b.cast_left().is_some()) {
            self.state = State::Idle { until: now + AFTER };
            return Ok(true);
        }
        self.dodge.run = None;
        self.hurry(false);
        self.stop_moving(s)?;
        self.state = State::Idle { until: now };
        if let Some((id, at)) = run.back.and_then(|id| Some((id, self.world.npcs.get(&id).filter(|n| !n.dead)?.position))) {
            self.engage(s, id, at)?;
        }
        Ok(true)
    }

    /// Time left of a cast of ours on ourselves or a friend: a heal.
    fn friendly_cast_left(&self) -> Option<Duration> {
        let left = self.skills.as_ref()?.cast_left()?;
        self.world.target.is_none_or(|t| !self.world.npcs.contains_key(&t)).then_some(left)
    }

    /// A walkable way out of `d`, clear of the others too if there is one.
    fn find_way_out(&mut self, dangers: &[Danger], d: Danger, here: Position, reach: f32) -> Option<(Position, Vec<[f32; 3]>)> {
        let mut areas = vec![d.area];
        areas.extend(dangers.iter().filter(|o| o.caster != d.caster && !o.on_us).map(|o| o.area));
        let way = self.first_walkable(&ways_out(&areas, &here, reach), &areas, here, reach);
        if way.is_some() || areas.len() == 1 {
            return way;
        }
        self.first_walkable(&ways_out(&areas[..1], &here, reach), &areas[..1], here, reach)
    }

    /// The first of `spots` we can walk to within `reach` meters, clear of `areas`: not through a door
    /// or a fortress shield, nor to other monsters.
    fn first_walkable(&mut self, spots: &[(Position, f32)], areas: &[Area], here: Position, reach: f32) -> Option<(Position, Vec<[f32; 3]>)> {
        let Some(nav) = self.nav_map() else { return spots.first().map(|(p, _)| (*p, vec![[p.x, p.y, p.z]])) };
        let from = [here.x, here.y, here.z];
        spots.iter().take(WAYS_CHECKED).find_map(|&(p, d)| {
            let z = nav.ground_z(p.x, p.y, p.z).filter(|z| (z - here.z).abs() <= 1.0 + 0.6 * d)?;
            let goal = Position { z, ..p };
            if areas.iter().any(|a| a.hits(&goal, EDGE)) || self.wakes_others(&here, &goal) {
                return None;
            }
            let way = nav.find_path(from, [goal.x, goal.y, goal.z])?;
            let fits = path_len(from, &way) <= reach && !self.shield_on(here, &way) && self.shut_door_on(here, &way).is_none();
            fits.then_some((goal, way))
        })
    }

    /// Whether going from `here` to `goal` brings us near an aggressive monster that has no fight yet.
    pub(super) fn wakes_others(&self, here: &Position, goal: &Position) -> bool {
        self.world.npcs.values().any(|n| {
            let id = n.info.object_id;
            n.info.creature_type == 8 && !n.dead && n.position.distance(goal) <= 40.0 && !self.unnoticed_by(n) && {
                let near = self.reach_of(n) + CLEAR;
                n.position.distance(goal) <= near && n.position.distance(here) > near && self.foe_target(id).is_none() && !self.fighting_us(id)
            }
        })
    }

    /// Sets out for `run.goal` along `way`, out of whatever we were doing.
    fn run_to(&mut self, s: &Session, run: Run, here: Position, way: &[[f32; 3]]) -> Result<(), ClientError> {
        self.walk_off(s, here, way, run.until)?;
        self.dodge.run = Some(run);
        Ok(())
    }

    /// Off along `way`, out of whatever we were doing, to wait at its end `until`.
    pub(super) fn walk_off(&mut self, s: &Session, here: Position, way: &[[f32; 3]], until: Instant) -> Result<(), ClientError> {
        if let Some(book) = self.skills.as_mut().filter(|b| b.cast_left().is_some()) {
            debug!("breaking off our cast to get out of the way");
            book.break_off();
            self.heal_broken_off();
        }
        if matches!(self.state, State::Gathering { .. }) {
            s.send(cm::gather(false))?;
        }
        self.stand_up(s)?;
        let corners: Vec<Position> = way.iter().map(|&[x, y, z]| Position { x, y, z, heading: 0 }).collect();
        let nav = self.nav_map();
        let (mut mover, packet) = Mover::start_path(here, &corners, self.speed_now(), |x, y, z| nav.as_ref().and_then(|n| n.ground_z(x, y, z)));
        mover.set_update_interval(MIN_UPDATE_INTERVAL);
        s.send(packet)?;
        Stats::inc(&self.stats.moves);
        self.world.position = here;
        self.last_path = Instant::now();
        self.dodge.hurried = true;
        self.state = State::Moving { mover, goal: Goal::Dodge { until } };
        Ok(())
    }

    /// No way out of a big hit: a defensive buff that works against it, once per cast, and late
    /// enough to last past the next one. True if something went out.
    fn take_shelter(&mut self, s: &Session, caster: u32, now: Instant) -> Result<bool, ClientError> {
        // (a good part of our HP, or all we have left)
        let big = (WORTH * self.world.stats.max_hp as f32).min(self.world.stats.hp as f32);
        let Some(t) = self.tracked_mut(caster).filter(|t| !t.sheltered && t.damage >= big && t.cast.lands <= now + SHELTER_WITHIN) else { return Ok(false) };
        let (against, npc) = (t.cast.skill_id, t.npc);
        let blow = Blow { attack: t.attack, damage: t.damage, left: t.cast.lands.saturating_duration_since(now) };
        let effects = &self.world.effects;
        let on_me: Vec<u16> = effects.iter().map(|e| e.skill).collect();
        let buffs: Vec<(u16, Duration)> = effects.iter().filter(|e| !e.is_debuff()).map(|e| (e.skill, e.left(now).unwrap_or(Duration::MAX))).collect();
        let Some(book) = self.skills.as_mut() else { return Ok(false) };
        if book.sheltered_from(&blow, &buffs) {
            if let Some(t) = self.tracked_mut(caster).filter(|_| blow.left <= SURE_OF_IT) {
                t.sheltered = true;
            }
            return Ok(false);
        }
        let Some(shelter) = book.choose_shelter(&blow, self.world.stats.mp, self.world.abnormals, &on_me, &self.world.inventory) else { return Ok(false) };
        if !shelter.wait.is_zero() {
            book.keep_quiet(shelter.wait + QUIET_AFTER);
            return Ok(false);
        }
        let (choice, kind) = (shelter.choice, shelter.kind);
        debug!(
            skill = choice.skill_id,
            name = choice.name,
            ?kind,
            against,
            npc,
            magical = blow.attack.magical,
            sure = blow.attack.sure,
            expected = blow.damage as u32,
            hp = self.world.stats.hp,
            left_ms = blow.left.as_millis() as u64,
            "sheltering from an area attack"
        );
        self.stand_up(s)?;
        // (it goes to whoever is selected, if they are friendly)
        let me = self.world.me;
        if let Some(t) = self.world.target.filter(|t| *t != me) {
            if self.world.npcs.get(&t).is_none_or(|n| !n.info.is_attackable() && !n.info.is_enemy_player()) {
                s.send(cm::target_select(me, false))?;
                self.world.target = Some(me);
            }
        }
        s.send(cm::cast_spell(choice.skill_id, choice.level, me, choice.hit_time_ms))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(&choice);
        }
        Stats::inc(&self.stats.casts);
        // (free again: the shelter itself comes next)
        if let Some(t) = self.tracked_mut(caster).filter(|_| kind != ShelterKind::BreakFree) {
            t.sheltered = true;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    fn circle(radius: f32) -> AreaShape {
        AreaShape { centre: Centre::Target, radius, altitude: radius, dist: 0.0, angle: 0.0, back: false, inner: 0.0 }
    }

    /// Around a player at the origin, cast from 20 m to the west.
    fn area(shape: AreaShape) -> Area {
        Area { shape, centre: at(0.0, 0.0), centre_bound: PLAYER_BOUND, caster: at(-20.0, 0.0), caster_bound: 1.0, facing: 0.0 }
    }

    /// The shortest way out on open ground.
    fn way(a: Area, from: Position, cast_ms: u64, speed: f32) -> Option<f32> {
        ways_out(&[a], &from, reach(Duration::from_millis(cast_ms), speed)).first().map(|w| w.1)
    }

    /// Sulfur's boss (17553): 17 m around its target after 2.5 s.
    #[test]
    fn out_of_the_bosss_area() {
        let a = area(circle(17.0));
        assert!(a.hits(&at(17.4, 0.0), 0.0) && !a.hits(&at(17.6, 0.0), 0.0));
        let d = way(a, at(15.0, 0.0), 2500, 6.0).unwrap();
        assert!((3.4..=3.8).contains(&d), "2.5 m to the edge and 1 m clear of it: {d}");
        assert!(way(a, at(2.0, 0.0), 2500, 6.0).is_none());
        // (13.2 m in 2.2 s: from 5.3 m on)
        assert!(way(a, at(5.0, 0.0), 2500, 6.0).is_none());
        assert!(way(a, at(5.5, 0.0), 2500, 6.0).is_some());
    }

    /// Fortress guards: 7 m around the target.
    #[test]
    fn out_of_a_guards_area() {
        let a = area(circle(7.0));
        // 7.2 m in 1.2 s: 7.5 m needed from 1 m, 7.0 m from 1.5 m
        assert!(way(a, at(1.0, 0.0), 1500, 6.0).is_none());
        assert!(way(a, at(1.5, 0.0), 1500, 6.0).is_some());
        assert!(way(a, at(3.0, 0.0), 1000, 6.0).is_none(), "4.2 m in 0.7 s, 5.5 m needed");
        assert!(way(a, at(4.5, 0.0), 1000, 6.0).is_some());
        // straight away from the centre first
        let first = ways_out(&[a], &at(0.0, 5.0), 7.2)[0].0;
        assert!(first.x.abs() < 0.01 && first.y > 8.4, "{first:?}");
    }

    #[test]
    fn slowed_or_late() {
        let a = area(circle(17.0));
        assert!(way(a, at(10.0, 0.0), 2500, 6.0).is_some());
        assert!(way(a, at(10.0, 0.0), 2500, 3.0).is_none(), "8.5 m at half speed");
        assert!(way(a, at(10.0, 0.0), 1500, 6.0).is_none(), "noticed a second late");
        assert_eq!(reach(Duration::from_millis(200), 6.0), 0.0);
    }

    /// Out of a cone sideways when its end is farther, not through the caster.
    #[test]
    fn cone_sidestep() {
        let a = area(AreaShape { centre: Centre::Caster, dist: 25.0, angle: 60.0, ..circle(0.0) });
        let a = Area { centre: a.caster, centre_bound: a.caster_bound, ..a };
        let a = Area { shape: AreaShape { altitude: 5.0, ..a.shape }, ..a };
        assert!(a.hits(&at(-10.0, 0.0), 0.0));
        assert!(!a.hits(&at(-10.0, 8.0), 0.0), "39 degrees off");
        assert!(!a.hits(&at(-30.0, 0.0), 0.0), "behind it");
        assert!(Area { shape: AreaShape { back: true, ..a.shape }, ..a }.hits(&at(-30.0, 0.0), 0.0));
        assert!(a.hits(&at(6.0, 0.0), 0.0) && !a.hits(&at(6.3, 0.0), 0.0), "25 m and both bounds");
        // 10 m in front of it, 4 m off its axis: a few metres to the near side
        let (p, d) = ways_out(&[a], &at(-10.0, 4.0), 13.2)[0];
        assert!(p.y > 4.0 && d < 4.0, "{p:?} {d}");
        // all around the caster: away from it
        let round = Area { shape: AreaShape { angle: 360.0, dist: 12.0, ..a.shape }, ..a };
        let (p, _) = ways_out(&[round], &at(-10.0, 0.0), 13.2)[0];
        assert!(p.x > -7.0 && p.y.abs() < 0.01, "{p:?}");
    }

    #[test]
    fn lane_sidestep() {
        let a = area(AreaShape { dist: 30.0, altitude: 5.0, ..circle(4.0) });
        assert!(a.hits(&at(0.0, 2.2), 0.0) && !a.hits(&at(0.0, 2.3), 0.0));
        assert!(!a.hits(&at(-21.0, 0.0), 0.0) && !a.hits(&at(11.5, 0.0), 0.0));
        let (p, d) = ways_out(&[a], &at(0.0, 1.0), 7.2)[0];
        assert!(p.y > 3.2 && d < 2.6, "{p:?} {d}");
    }

    /// Next to the centre of a ring is a way out too.
    #[test]
    fn inner_disc() {
        let a = area(AreaShape { inner: 5.0, ..circle(20.0) });
        assert!(!a.hits(&at(5.0, 0.0), 0.0) && a.hits(&at(6.0, 0.0), 0.0));
        let (p, d) = ways_out(&[a], &at(7.0, 0.0), 7.2)[0];
        assert!(p.x < 4.6 && d < 3.0, "{p:?} {d}");
    }

    #[test]
    fn above_or_below_it() {
        let a = area(AreaShape { altitude: 3.0, ..circle(17.0) });
        assert!(a.hits(&Position { z: 2.9, ..at(5.0, 0.0) }, 0.0));
        assert!(!a.hits(&Position { z: 3.1, ..at(5.0, 0.0) }, 0.0));
    }

    /// Out of one area, not into the next.
    #[test]
    fn two_areas() {
        let a = area(circle(7.0));
        let b = Area { centre: at(12.0, 0.0), ..a };
        for (p, _) in ways_out(&[a, b], &at(4.0, 0.0), 13.2) {
            assert!(!a.hits(&p, 0.9) && !b.hits(&p, 0.9), "{p:?}");
        }
        assert!(!ways_out(&[a, b], &at(4.0, 0.0), 13.2).is_empty());
    }

    /// Its target takes the area away from the others, if that frees any.
    #[test]
    fn target_steps_away() {
        let friends = [at(5.0, 0.0), at(6.0, 1.0), at(-1.0, 0.0)];
        let (p, _) = steps_away(&at(0.0, 0.0), &friends, 7.5, 6.2)[0];
        assert!(friends.iter().filter(|f| f.distance(&p) < 7.5).count() == 1 && p.x < 0.0, "{p:?}");
        assert!(steps_away(&at(0.0, 0.0), &[at(20.0, 0.0)], 7.5, 6.2).is_empty(), "nobody in it");
        assert!(steps_away(&at(0.0, 0.0), &[at(1.0, 0.0)], 17.5, 6.2).is_empty(), "nobody gets free");
    }

    /// The areas nobody next to the target gets out of: those of Sulfur's boss, not a slow small
    /// one, nor a cone.
    #[test]
    fn areas_without_a_way_out() {
        let ms = Duration::from_millis;
        assert_eq!(inescapable(&circle(17.0), ms(2500)), Some(17.0));
        assert_eq!(inescapable(&circle(17.0), ms(1000)), Some(17.0));
        assert_eq!(inescapable(&circle(7.0), ms(2500)), None, "8 m in 2.2 s");
        // around the caster: 2 m less to go
        assert_eq!(inescapable(&AreaShape { centre: Centre::Caster, ..circle(14.0) }, ms(2500)), None);
        let cone = AreaShape { centre: Centre::Caster, dist: 25.0, angle: 60.0, ..circle(0.0) };
        assert_eq!(inescapable(&cone, ms(1000)), None);
        assert_eq!(inescapable(&AreaShape { angle: 360.0, ..cone }, ms(1000)), Some(25.0));
    }

    /// An area's damage says nothing about the pace of normal hits.
    #[test]
    fn dying_of_normal_hits_only() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let damage = [(at(0), 900), (at(4000), 2000), (at(6000), 500), (at(8000), 400)];
        assert_eq!(lost_to_hits(&damage, &[at(3950)], at(8500)), 900, "the last 5 s, without the area");
        assert_eq!(lost_to_hits(&damage, &[], at(8500)), 2900);
    }

    #[test]
    fn what_hits_cost() {
        // Sulfur's boss, level 65, LEGENDARY, VETERAN: normal hits of 1 000 to 1 500
        let (attack, matk) = attack_of(65, "LEGENDARY", 4);
        assert!((2500.0..2600.0).contains(&attack), "{attack}");
        assert!((1000.0..1500.0).contains(&damage_of(HitKind::Weapon { percent: 0, flat: 0 }, 0, attack, matk, 10_000.0)));
        assert!((1700.0..2200.0).contains(&damage_of(HitKind::Weapon { percent: 60, flat: 0 }, 0, attack, matk, 10_000.0)));
        assert_eq!(damage_of(HitKind::None, 30, attack, matk, 10_000.0), 3000.0);
        let map = Mutex::new(HashMap::new());
        learn(&map, 1, 0.3);
        learn(&map, 1, 0.6);
        assert!((known(&map, &1).unwrap() - 0.4).abs() < 1e-4);
        assert!(known(&map, &2).is_none());
    }
}
