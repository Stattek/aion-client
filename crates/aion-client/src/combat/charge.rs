//! Charged skills (`Kind::Charged`): cast, held, and let go at the step we want.
//!
//! The server (`CreatureController.useChargeSkill`) goes by the time since the cast began: nothing before `min_ms`, then the
//! first step until its time is over, and so on, the last one from the end of the one before. All of it times our speed,
//! which the answer to the cast tells (SM_CASTSPELL: how long the whole charge takes). Let go, the STEP's skill goes off at
//! once: its id is in SM_CASTSPELL_RESULT, and in SM_SKILL_CANCEL if the target is out of reach by then. Never let go, the
//! charge is cancelled at its end. Too early is no answer at all, and the charge goes on.
//! The first step's skill is the one that was cast. Mana is paid by the step that goes off.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_data::{AreaShape, Charge, GameData, SkillTemplate};
use aion_proto::game::types::Position;

use crate::crowd::{Crowd, Foe, AREA_MARGIN};

use super::{has_items, leaves_others_be, skill_reach, Attacks, Choice, Context, Hate, Kind, Pending, SkillBook, SkillTarget, Wound, HOLD_MIN_HP, PARTY_HEAL_FROM, PARTY_HEAL_RANGE};

/// Later than the step begins by this: the cast may have taken longer to the server than what lets it go.
const MARGIN_MS: u32 = 150;
/// Under blows no charge goes on past this step.
const STEP_UNDER_BLOWS: usize = 2;
/// Steel Storm: the third step does no more damage than the second, only around the target.
const STEEL_STORM: &str = "RI_EATHIUMBLAST";
/// Aether Recharge below this mana percent.
const RECHARGE_BELOW: u32 = 50;
/// Attacks that cost mana only from this mana percent on.
const MANA_FOR_ATTACKS: u32 = 25;
/// An area one for so many.
const AREA_FOR: usize = 2;

/// The step (1 the first) that goes off when a charge is let go after `held_ms`, at our `speed` (1: as in the data, less:
/// faster); `None`: the server refuses.
pub fn step_at(charge: &Charge, held_ms: u32, speed: f32) -> Option<usize> {
    if charge.steps.is_empty() || (held_ms as f32) < charge.min_ms as f32 * speed {
        return None;
    }
    let mut ends = 0;
    for (i, (time, _)) in charge.steps.iter().enumerate() {
        ends += (*time as f32 * speed) as u32;
        if ends >= held_ms {
            return Some(i + 1);
        }
        if i + 2 >= charge.steps.len() {
            break;
        }
    }
    Some(charge.steps.len())
}

/// How long to hold a charge for `step` (1 the first).
pub fn hold_ms(charge: &Charge, step: usize, speed: f32) -> u32 {
    let before: u32 = charge.steps.iter().take(step.saturating_sub(1)).map(|(time, _)| (*time as f32 * speed) as u32 + 1).sum();
    before.max((charge.min_ms as f32 * speed).ceil() as u32) + MARGIN_MS
}

/// What may end a charge before its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grip {
    /// Something hit us since it began (or whom we heal is about to die): no later step than the second.
    pub hit: bool,
    /// The target is nearly dead or walks out of reach, or someone needs a heal: whatever step it is.
    pub hurry: bool,
    /// The target is dead or gone.
    pub gone: bool,
}

/// Why a charge is let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LetGo {
    /// It is at the step we wanted.
    Ready,
    Hit,
    Hurry,
    /// For nothing: the server cancels it, and we are free again.
    Gone,
}

/// Whether to let a charge go that was to get to step `aim`.
pub fn let_go(charge: &Charge, aim: usize, held_ms: u32, speed: f32, grip: Grip) -> Option<LetGo> {
    if held_ms < hold_ms(charge, 1, speed) {
        return None;
    }
    if grip.gone {
        return Some(LetGo::Gone);
    }
    if held_ms >= hold_ms(charge, aim, speed) {
        return Some(LetGo::Ready);
    }
    if grip.hit && held_ms >= hold_ms(charge, aim.min(STEP_UNDER_BLOWS), speed) {
        return Some(LetGo::Hit);
    }
    grip.hurry.then_some(LetGo::Hurry)
}

/// How many of those `at` an area skill from `me` towards `target` hits.
pub fn hits(me: Position, target: Position, at: Vec<Position>, shape: &AreaShape) -> usize {
    if shape.dist > 0.0 {
        // (it counts the target too)
        let front = |on_us: Vec<Foe>| Crowd { me, target, on_us, ..Crowd::default() }.hits_in_front(shape);
        return front(at.into_iter().map(|at| Foe { id: 0, at, dying: false }).collect()) - front(Vec::new());
    }
    // (`Crowd` adds a margin for those who shouldn't be hit: taken off again)
    let less = |v: f32| (v - AREA_MARGIN).max(0.0);
    let shape = AreaShape { radius: less(shape.radius), altitude: less(shape.altitude), ..*shape };
    Crowd { me, target, unpulled: at, ..Crowd::default() }.in_area(&shape)
}

/// The charge in a cast under way.
#[derive(Debug, Clone)]
pub(super) struct Hold {
    charge: Charge,
    /// The step we want.
    aim: usize,
    speed: f32,
    let_go: Option<Instant>,
}

impl Hold {
    pub(super) fn of(data: &GameData, choice: &Choice) -> Option<Hold> {
        let charge = data.skills.charge(data.skills.get(choice.skill_id)?)?.clone();
        // (`cast_ms` of the choice is `hold_ms` of the step we want)
        let aim = step_at(&charge, choice.cast_ms, 1.0).unwrap_or(1);
        Some(Hold { charge, aim, speed: 1.0, let_go: None })
    }
}

impl Pending {
    /// Whether the server's word about `skill_id` is about this cast: that skill, or a step of the charge.
    pub(super) fn answered_by(&self, skill_id: u16) -> bool {
        self.skill_id == skill_id || self.charge.as_ref().is_some_and(|h| h.charge.steps.iter().any(|(_, id)| *id == skill_id))
    }
}

/// A charge under way.
#[derive(Debug, Clone, Copy)]
pub struct Charging<'a> {
    /// The skill we cast.
    pub skill: &'a SkillTemplate,
    pub charge: &'a Charge,
    pub held: Duration,
    /// The step we want.
    pub aim: usize,
    pub speed: f32,
    /// When we let it go, if the answer isn't there yet.
    pub let_go: Option<Instant>,
}

impl SkillBook {
    pub fn charging(&self) -> Option<Charging<'_>> {
        let p = self.pending.as_ref()?;
        let h = p.charge.as_ref()?;
        Some(Charging { skill: self.data.skills.get(p.skill_id)?, charge: &h.charge, held: p.sent.elapsed(), aim: h.aim, speed: h.speed, let_go: h.let_go })
    }

    /// Own SM_CASTSPELL: for a charge, `cast_ms` is how long all its steps take at our speed.
    pub fn on_charge_start(&mut self, skill_id: u16, cast_ms: u16) {
        let Some(p) = self.pending.as_mut().filter(|p| p.skill_id == skill_id) else { return };
        let Some(h) = p.charge.as_mut().filter(|h| h.let_go.is_none()) else { return };
        let all: u32 = h.charge.steps.iter().map(|(time, _)| time).sum();
        if all > 0 && cast_ms > 0 {
            h.speed = cast_ms as f32 / all as f32;
            p.cast_ms = hold_ms(&h.charge, h.aim, h.speed);
        }
    }

    /// Call right after sending CM_USE_CHARGE_SKILL. `drop`: the target is gone, no answer but a cancel is to come.
    /// Returns the step it was let go at.
    pub fn charge_let_go(&mut self, drop: bool) -> Option<usize> {
        let now = Instant::now();
        let p = self.pending.as_mut()?;
        let h = p.charge.as_mut()?;
        let held = p.sent.elapsed().as_millis() as u32;
        let step = step_at(&h.charge, held, h.speed);
        if h.let_go.replace(now).is_none() {
            // (the cast is over: from here on we only wait for the answer)
            p.cast_ms = held;
            // (a later step holds longer)
            let skill = step.and_then(|n| h.charge.steps.get(n - 1)).and_then(|(_, id)| self.data.skills.get(*id));
            if let (Some((_, _, lasts)), Some(t)) = (p.hold.as_mut(), skill) {
                *lasts = t.sleep_ms.max(t.root_ms);
            }
        }
        if drop {
            self.broken_off = Some(p.skill_id);
            self.pending = None;
            self.next_skill_at = now + Duration::from_millis(300);
        }
        step
    }

    /// The skill of a step (1 the first).
    fn step(&self, charge: &Charge, step: usize) -> Option<&SkillTemplate> {
        self.data.skills.get(charge.steps.get(step.checked_sub(1)?)?.1)
    }

    fn charged(&self, t: &SkillTemplate, charge: &Charge, aim: usize, target: SkillTarget, distance: f32) -> Choice {
        Choice { cast_ms: hold_ms(charge, aim, 1.0), ..self.choice_of(t, target, distance) }
    }

    /// A charged attack, sleep or Aether Recharge to start now (the heals: `choose_charged_heal`). `in_it`: how many of those
    /// we fight an area hits.
    pub fn charge_choice(&self, ctx: &Context, in_it: &dyn Fn(&AreaShape) -> usize) -> Option<Choice> {
        let reserve = if ctx.keep_for_heals { self.heal_reserve() } else { 0 };
        let (_, t, charge, aim, target) = self
            .of_kind(Kind::Charged)
            .filter(|t| self.can_cast(t, ctx))
            .filter_map(|t| {
                let charge = self.data.skills.charge(t)?;
                let (rank, aim, target) = self.charge_for(t, charge, ctx, in_it)?;
                let cost = self.step(charge, aim)?.mp_cost;
                (cost == 0 || ctx.mp >= cost.saturating_add(reserve)).then_some(((rank, t.cooldown, t.id), t, charge, aim, target))
            })
            .max_by_key(|(key, ..)| *key)?;
        let distance = match target {
            SkillTarget::Other(id) => ctx.others.iter().find(|o| o.id == id).map_or(0.0, |o| o.distance),
            SkillTarget::Enemy => ctx.target_max_distance.or(ctx.target_distance).unwrap_or(0.0),
            _ => 0.0,
        };
        Some(self.charged(t, charge, aim, target, distance))
    }

    /// Whether a charged skill is for now: how much before the others, to which step, and at whom.
    fn charge_for(&self, t: &SkillTemplate, charge: &Charge, ctx: &Context, in_it: &dyn Fn(&AreaShape) -> usize) -> Option<(u8, usize, SkillTarget)> {
        let last = charge.steps.len();
        let scene = &ctx.scene;
        if t.target_relation != "ENEMY" {
            let recharge = t.mana_now > 0 && scene.mp_percent < RECHARGE_BELOW && !ctx.hit_lately;
            return recharge.then_some((3, last, SkillTarget::Me));
        }
        let distance = ctx.target_distance?;
        // (after a melee class's opener only what follows it up)
        if ctx.attacks == Attacks::FollowUps {
            return None;
        }
        if t.is_hold() {
            // (Somnolence: the second step is a second's cast for 11 s of sleep)
            let other = ctx
                .others
                .iter()
                .filter(|o| o.hp_percent >= HOLD_MIN_HP && !self.is_held(o.id) && o.distance <= t.range.unwrap_or(ctx.attack_range))
                .min_by(|a, b| a.distance.total_cmp(&b.distance))?;
            return Some((4, last.min(2), SkillTarget::Other(other.id)));
        }
        // (it is to live until then)
        let least_hp = if ctx.tough || scene.pvp {
            10
        } else if scene.in_party {
            50
        } else {
            25
        };
        if scene.target_hp < least_hp {
            return None;
        }
        let aim = if ctx.hit_lately || t.group == STEEL_STORM { last.min(STEP_UNDER_BLOWS) } else { last };
        let step = self.step(charge, aim)?;
        if (step.mp_cost > 0 && scene.mp_percent < MANA_FOR_ATTACKS) || (ctx.hate == Hate::Shed && step.threat > 0) {
            return None;
        }
        // (out of melee a metre less than it reaches: the target may walk)
        let reach = if t.first_target == "ME" { step.shape.as_ref().map_or(0.0, |s| s.dist.max(s.radius)) } else { skill_reach(t, ctx.attack_range) - if t.add_weapon_range { 0.0 } else { 1.0 } };
        if distance > reach {
            return None;
        }
        if let Some(shape) = step.shape.as_ref().filter(|_| step.area) {
            // (one we hold would wake)
            let fits = self.held().is_empty() && leaves_others_be(step, ctx.crowd) && in_it(shape) >= AREA_FOR;
            return fits.then_some((2, aim, SkillTarget::Enemy));
        }
        Some((1, aim, SkillTarget::Enemy))
    }

    /// A charged heal for `w` and the HP it gives (Flash of Healing, Healing Splendor, Soothing Hymn): held to the step that
    /// fills the wound, for the urgent to the second at most. Not for wounds the quicker heals see to, nor under blows
    /// (`hit`) unless it is urgent. The quick heals go before it for the urgent, after it for the others.
    pub fn choose_charged_heal(&self, mp: u32, w: &Wound, hit: bool, inventory: &HashMap<u32, (u32, u64)>) -> Option<(Choice, u32)> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until || now < self.quiet_until || (hit && !w.urgent) {
            return None;
        }
        let missing = w.max_hp.saturating_sub(w.hp);
        let missing = if w.urgent { missing } else { missing.min((missing + w.losing).saturating_sub(w.coming)) };
        let party = |t: &SkillTemplate| t.first_target == "ME" && t.target_relation == "MYPARTY";
        let in_time = |charge: &Charge, step: usize| w.lands_within.is_none_or(|d| Duration::from_millis(hold_ms(charge, step, 1.0) as u64 + 300) <= d);
        let fits = |t: &SkillTemplate| {
            if party(t) {
                w.team_hurt >= PARTY_HEAL_FROM && !w.urgent && (w.me || (w.same_team && w.distance <= PARTY_HEAL_RANGE))
            } else {
                w.distance <= t.range.unwrap_or(25.0)
            }
        };
        let heals = self.of_kind(Kind::Charged).filter(|t| t.heal_now > 0 && self.ready(t, now) && self.chain_ok(t, now) && t.dp_cost == 0 && has_items(t, inventory) && fits(t));
        let (_, t, charge, aim, gives) = heals
            .filter_map(|t| {
                let charge = self.data.skills.charge(t)?;
                let gives = |step: usize| self.step(charge, step).map_or(0, |s| s.heal_now);
                let last = charge.steps.len();
                let aim = if w.urgent {
                    (1..=last.min(STEP_UNDER_BLOWS)).rev().find(|n| in_time(charge, *n))?
                } else if missing < gives(last.min(2)) {
                    return None;
                } else {
                    (1..=last).find(|n| gives(*n) >= missing * 9 / 10).unwrap_or(last)
                };
                let many = if party(t) { w.team_hurt as f32 } else { 1.0 };
                let rate = many * gives(aim).min(missing) as f32 / (hold_ms(charge, aim, 1.0) as f32 / 1000.0 + 0.8);
                (self.step(charge, aim)?.mp_cost <= mp).then_some((rate, t, charge, aim, gives(aim)))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))?;
        let target = if w.me || party(t) { SkillTarget::Me } else { SkillTarget::Friend };
        Some((self.charged(t, charge, aim, target, w.distance), gives))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{book, fight};
    use super::super::{OffHand, Other, Scene};
    use super::*;

    /// Kinetic Slam's.
    fn slam() -> Charge {
        Charge { min_ms: 400, steps: vec![(1100, 1), (1700, 2), (5000, 3)] }
    }

    #[test]
    fn which_step_goes_off() {
        let c = slam();
        let at = |ms| step_at(&c, ms, 1.0);
        assert_eq!([399, 400, 1100, 1101, 2800, 2801, 7000].map(at), [None, Some(1), Some(1), Some(2), Some(2), Some(3), Some(3)]);
        // a fifth faster
        assert_eq!([319, 321, 881, 2241].map(|ms| step_at(&c, ms, 0.8)), [None, Some(1), Some(2), Some(3)]);
        // two steps: the last from the end of the first on
        let two = Charge { min_ms: 400, steps: vec![(1200, 1), (7000, 2)] };
        assert_eq!([1200, 1201, 6000].map(|ms| step_at(&two, ms, 1.0)), [Some(1), Some(2), Some(2)]);
        for speed in [0.5, 0.8, 1.0, 1.3] {
            for step in 1..=3 {
                assert_eq!(step_at(&c, hold_ms(&c, step, speed), speed), Some(step), "{step} at {speed}");
                assert_eq!(step_at(&c, hold_ms(&c, step, speed) - 100, speed), Some(step), "a little late on its way");
            }
        }
    }

    #[test]
    fn when_to_let_go() {
        let c = slam();
        let go = |aim, ms, grip| let_go(&c, aim, ms, 1.0, grip);
        let calm = Grip::default();
        assert_eq!((go(3, 2900, calm), go(3, 2960, calm)), (None, Some(LetGo::Ready)));
        assert_eq!((go(2, 1200, calm), go(2, 1260, calm)), (None, Some(LetGo::Ready)));
        let hit = Grip { hit: true, ..calm };
        assert_eq!((go(3, 1000, hit), go(3, 1260, hit)), (None, Some(LetGo::Hit)));
        assert_eq!(go(1, 560, hit), Some(LetGo::Ready));
        let hurry = Grip { hurry: true, ..calm };
        assert_eq!((go(3, 500, hurry), go(3, 560, hurry)), (None, Some(LetGo::Hurry)), "refused before its least time");
        let gone = Grip { gone: true, ..calm };
        assert_eq!((go(3, 500, gone), go(3, 560, gone), go(3, 3000, gone)), (None, Some(LetGo::Gone), Some(LetGo::Gone)));
    }

    fn aimed(b: &SkillBook, ctx: &Context, foes: usize) -> Option<(String, usize)> {
        let c = b.charge_choice(ctx, &|_| foes)?;
        let charge = b.data.skills.charge(b.data.skills.get(c.skill_id)?)?;
        Some((c.name.trim().to_string(), step_at(charge, c.cast_ms, 1.0)?))
    }

    fn at(name: &str, step: usize) -> Option<(String, usize)> {
        Some((name.to_string(), step))
    }

    #[test]
    fn aethertechs() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = Context { target_distance: Some(5.0), ..fight(&inv, &none, &[]) };
        let hit = Context { hit_lately: true, ..ctx };
        let keyblade = |names: &[&str]| book(13, "KEYBLADE", OffHand::Empty, names);
        let Some(mut b) = keyblade(&["Kinetic Slam"]) else { return };
        assert_eq!((aimed(&b, &ctx, 1), aimed(&b, &hit, 1)), (at("Kinetic Slam", 3), at("Kinetic Slam", 2)));
        assert_eq!(aimed(&b, &Context { mp: 0, ..ctx }, 1), at("Kinetic Slam", 3), "it costs no mana");
        assert_eq!(aimed(&b, &Context { target_distance: Some(9.0), ..ctx }, 1), None, "8 m");
        assert_eq!(aimed(&b, &Context { scene: Scene { target_hp: 20, ..Scene::default() }, ..ctx }, 1), None, "nearly dead");
        assert_eq!(aimed(&b, &Context { attacks: Attacks::FollowUps, ..ctx }, 1), None);
        b.set_riding(false);
        assert_eq!(aimed(&b, &ctx, 1), None);
        for name in ["Ravager Cannon", "Particle Whip"] {
            let b = keyblade(&[name]).unwrap();
            assert_eq!((aimed(&b, &ctx, 1), aimed(&b, &ctx, 2), aimed(&b, &hit, 2)), (None, at(name, 3), at(name, 2)));
            let behind = Crowd { target: Position { x: 5.0, ..Position::default() }, unpulled: vec![Position { x: 10.0, ..Position::default() }], ..Crowd::default() };
            assert_eq!(aimed(&b, &Context { crowd: Some(&behind), ..ctx }, 2), None, "it would bring another");
        }
        let b = keyblade(&["Steel Storm"]).unwrap();
        assert_eq!((aimed(&b, &ctx, 1), aimed(&b, &ctx, 3)), (at("Steel Storm", 2), at("Steel Storm", 2)));
        let b = keyblade(&["Aether Recharge"]).unwrap();
        let low = Scene { mp_percent: 49, ..Scene::default() };
        assert_eq!(aimed(&b, &ctx, 1), None);
        assert_eq!(aimed(&b, &Context { scene: low, ..ctx }, 1), at("Aether Recharge", 3));
        assert_eq!(aimed(&b, &Context { scene: low, ..hit }, 1), None);
        assert_eq!(aimed(&b, &Context { scene: low, target_distance: None, in_fight: false, ..ctx }, 1), at("Aether Recharge", 3), "after a fight too");
    }

    #[test]
    fn songweavers() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = Context { target_distance: Some(20.0), ..fight(&inv, &none, &[]) };
        let Some(mut b) = book(16, "HARP", OffHand::Empty, &["Sonic Splash"]) else { return };
        // Fiery Descant XII
        b.learn(&[(4333, 12)]);
        assert_eq!(aimed(&b, &ctx, 1), at("Fiery Descant", 3));
        assert_eq!(aimed(&b, &Context { hit_lately: true, ..ctx }, 1), at("Fiery Descant", 2));
        // the step's own id answers, and opens Sonic Splash
        let c = b.charge_choice(&ctx, &|_| 1).unwrap();
        b.on_sent(&c);
        assert!(b.busy() && b.is_casting());
        b.on_result(4335, 300, true);
        assert!(b.pending.is_none() && !b.ready_to_cast(4333));
        b.next_skill_at = Instant::now();
        assert_eq!(b.choose(&ctx).map(|c| c.name.trim().to_string()).as_deref(), Some("Sonic Splash"));
        for name in ["Dragon Song", "Harpist's Pod", "Fiery Requiem"] {
            let b = book(16, "HARP", OffHand::Empty, &[name]).unwrap();
            assert_eq!(aimed(&b, &ctx, 1), at(name, 3));
            assert_eq!(aimed(&b, &Context { scene: Scene { mp_percent: 20, ..Scene::default() }, ..ctx }, 1), None, "low on mana");
        }
    }

    #[test]
    fn the_others() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = fight(&inv, &none, &[]);
        let Some(b) = book(8, "ORB", OffHand::Empty, &["Stone Scour"]) else { return };
        assert_eq!(aimed(&b, &ctx, 1), at("Stone Scour", 3));
        let b = book(11, "STAFF", OffHand::Empty, &["Leaping Flash"]).unwrap();
        assert_eq!(aimed(&b, &ctx, 1), None, "10 m");
        assert_eq!(aimed(&b, &Context { target_distance: Some(1.5), ..ctx }, 1), at("Leaping Flash", 2));
        // a second monster is put to sleep, never the one we fight
        let mut b = book(7, "ORB", OffHand::Empty, &["Somnolence"]).unwrap();
        assert_eq!(aimed(&b, &ctx, 1), None);
        let other = [Other { id: 9, distance: 12.0, hp_percent: 100 }];
        let ctx = Context { others: &other, ..ctx };
        assert_eq!(aimed(&b, &ctx, 1), at("Somnolence", 2));
        let c = b.charge_choice(&ctx, &|_| 1).unwrap();
        assert_eq!(c.target, SkillTarget::Other(9));
        b.on_sent(&c);
        b.on_result(1344, 200, true);
        assert!(b.is_held(9));
    }

    #[test]
    fn charged_heals() {
        let inv = HashMap::new();
        let w = |missing: u32, urgent, team_hurt| Wound {
            distance: 10.0,
            hp: 10_000 - missing,
            max_hp: 10_000,
            me: false,
            same_team: true,
            urgent,
            lands_within: None,
            effects: &[],
            team_hurt,
            alone: false,
            coming: 0,
            losing: 0,
        };
        let pick = |b: &SkillBook, w: &Wound, hit| {
            let (c, gives) = b.choose_charged_heal(10_000, w, hit, &inv)?;
            let charge = b.data.skills.charge(b.data.skills.get(c.skill_id)?)?;
            Some((step_at(charge, c.cast_ms, 1.0)?, gives))
        };
        let Some(b) = book(10, "MACE", OffHand::Shield, &["Flash of Healing"]) else { return };
        assert_eq!(pick(&b, &w(1500, false, 1), false), None, "the quick heals do");
        assert_eq!(pick(&b, &w(2500, false, 1), false), Some((2, 2459)));
        assert_eq!(pick(&b, &w(5000, false, 1), false), Some((3, 4211)));
        assert_eq!(pick(&b, &w(5000, false, 1), true), None, "under blows");
        assert_eq!(pick(&b, &w(8000, true, 1), true), Some((2, 2459)));
        let soon = Wound { lands_within: Some(Duration::from_millis(1500)), ..w(8000, true, 1) };
        assert_eq!(pick(&b, &soon, false), Some((1, 1552)));
        let b = book(10, "MACE", OffHand::Shield, &["Healing Splendor"]).unwrap();
        assert_eq!((pick(&b, &w(4000, false, 2), false), pick(&b, &w(4000, false, 3), false)), (None, Some((3, 2584))));
        assert_eq!(b.choose_charged_heal(10_000, &w(4000, false, 3), false, &inv).unwrap().0.target, SkillTarget::Me);
        let b = book(16, "HARP", OffHand::Empty, &["Soothing Hymn"]).unwrap();
        assert_eq!((pick(&b, &w(5000, false, 1), false), pick(&b, &w(8000, true, 1), false)), (Some((3, 4211)), Some((2, 1837))));
    }

    /// The server tells our speed, a step that fails is cancelled under its own id, and a dead target holds nothing back.
    #[test]
    fn answers_to_a_charge() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = Context { target_distance: Some(5.0), ..fight(&inv, &none, &[]) };
        let Some(mut b) = book(13, "KEYBLADE", OffHand::Empty, &["Kinetic Slam"]) else { return };
        let c = b.charge_choice(&ctx, &|_| 1).unwrap();
        b.on_sent(&c);
        b.on_charge_start(c.skill_id, 6240);
        let now = b.charging().unwrap();
        assert_eq!((now.aim, (now.speed * 100.0).round()), (3, 80.0));
        assert!(b.cast_left().unwrap() < Duration::from_millis(2400), "a fifth sooner");
        let last = now.charge.steps[2].1;
        b.charge_let_go(false);
        assert!(!b.is_casting() && b.busy() && b.charging().unwrap().let_go.is_some());
        b.on_cancel(last);
        assert!(!b.ready_to_cast(c.skill_id) && b.pending.is_none());
        b.disabled_until.clear();
        b.on_sent(&c);
        b.charge_let_go(true);
        b.on_cancel(c.skill_id);
        assert!(b.ready_to_cast(c.skill_id) && b.charging().is_none());
    }

    #[test]
    fn who_is_in_it() {
        let p = |x: f32, y: f32| Position { x, y, ..Position::default() };
        let (me, target) = (p(0.0, 0.0), p(10.0, 0.0));
        let base = AreaShape { centre: aion_data::Centre::Target, radius: 6.0, altitude: 10.0, dist: 20.0, angle: 0.0, back: false, inner: 0.0 };
        let in_it = |s: &AreaShape, at: &[(f32, f32)]| hits(me, target, at.iter().map(|&(x, y)| p(x, y)).collect(), s);
        assert_eq!(in_it(&base, &[(10.0, 0.0), (18.0, 2.5), (18.0, 3.5), (21.0, 0.0)]), 2, "a lane 6 m wide");
        let circle = AreaShape { dist: 0.0, radius: 5.0, ..base };
        assert_eq!(in_it(&circle, &[(10.0, 0.0), (14.5, 0.0), (16.0, 0.0)]), 2);
    }
}
