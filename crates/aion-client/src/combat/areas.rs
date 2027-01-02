//! Skills around us or in front of us, and those aimed at a place on the ground (`Kind::Around`, `Kind::Ground`).
//!
//! What a circle around us hits is counted between the bound radii (`TargetRangeProperty.checkRange`), we count from
//! centre to centre: whoever we count is hit. A cone goes where we look, and we face the target.

use std::time::{Duration, Instant};

use aion_data::skills::{AreaShape, Centre};
use aion_data::{Need, SkillTemplate};
use aion_proto::game::types::Position;

use super::{Attacks, Choice, Context, Hate, Kind, Other, SkillBook, SkillTarget, SHORT_CAST_MS};
use crate::crowd::AREA_MARGIN;

/// Next to us: in reach of our legs, and we of their claws.
const NEXT_TO_US: f32 = 5.0;
/// Sorcerers and Songweavers get free with these, and hold whoever it gets: Winter Binding, Requiem.
const SHAKES_OFF: [&str; 2] = ["WI_FROZENFIELD", "AR_SONGOFREST"];
/// Battle Call puts an area out around us that taunts for 15 s (`SummonSkillAreaEffect`; its skill 20831 reaches 8 m).
const BATTLE_CALL: &str = "KN_THREATENINGWAVE";
const BATTLE_CALL_SHAPE: AreaShape = AreaShape { centre: Centre::Caster, radius: 8.0, altitude: 5.0, dist: 0.0, angle: 0.0, back: false, inner: 0.0 };

// what goes first when several could
/// To get free.
const FREE: u8 = 5;
/// Those for 4,000 divine power.
const BIG: u8 = 4;
/// Makes the rest hit harder.
const OPENS: u8 = 3;
const STRONG: u8 = 2;
const BASIC: u8 = 1;

/// Someone in the fight, and where its walk takes it (m/s).
#[derive(Debug, Clone, Copy)]
pub struct Mark {
    pub id: u32,
    pub from: Position,
    pub to: Option<(Position, f32)>,
}

impl Mark {
    /// Where it will be.
    pub fn after(&self, wait: Duration) -> Position {
        let Some((to, speed)) = self.to else { return self.from };
        let (way, gone) = (self.from.distance(&to), speed * wait.as_secs_f32());
        if gone >= way {
            return to;
        }
        let part = |a: f32, b: f32| a + (b - a) * gone / way;
        Position { x: part(self.from.x, to.x), y: part(self.from.y, to.y), z: part(self.from.z, to.z), heading: self.from.heading }
    }

    pub fn stands(&self) -> bool {
        self.to.is_none_or(|(to, _)| to.distance(&self.from) < 0.5)
    }
}

/// What a skill aimed at the ground does there.
struct Blast {
    radius: f32,
    altitude: f32,
    /// From when we begin to cast.
    lands: Duration,
    /// Only on those who stay where they are.
    slow: bool,
}

/// `TargetRangeProperty`: Flaming Meteor hits those within its range of the place, from centre to centre. The others put an
/// NPC out there (`SummonSkillAreaEffect`) and its skills hit: Ice Sheet's (22027) at once and every 3 s, for 15 s, and it
/// slows; Mounting Explosion's (22028, 22029) 4 s and 7 s later.
fn blast(t: &SkillTemplate) -> Option<Blast> {
    let cast = Duration::from_millis(t.cast_ms as u64);
    Some(match t.group.as_str() {
        "WI_FROSTPILLAR" => Blast { radius: 5.0, altitude: 5.0, lands: cast, slow: false },
        "WI_DELAYEDSTRIKE" => Blast { radius: 4.0, altitude: 4.0, lands: cast + Duration::from_secs(4), slow: true },
        _ => t.shape.filter(|s| s.dist == 0.0).map(|s| Blast { radius: s.radius, altitude: s.altitude, lands: cast, slow: false })?,
    })
}

/// The start conditions that only some situations meet.
fn needs_met(t: &SkillTemplate, ctx: &Context) -> bool {
    t.needs.iter().all(|n| match n {
        Need::Player => ctx.scene.pvp,
        Need::Monster => !ctx.scene.pvp,
        Need::Flying => ctx.scene.flying,
        Need::OnGround => !ctx.scene.flying,
        _ => false,
    })
}

/// Whether a skill is worth it for the `n` it would hit, and how soon it goes before others. `again`: it is going on with
/// itself (`selfcount`).
fn worth(t: &SkillTemplate, n: usize, ctx: &Context, again: bool) -> Option<u8> {
    let scene = &ctx.scene;
    let below = |hp: u32| ctx.hit_lately && ctx.hp_percent < hp;
    let next_to_us = scene.foes.iter().filter(|f| f.distance <= NEXT_TO_US).count();
    // (a tank in a party has the monsters on it: what raises hate by more than its damage)
    let tanks = scene.in_party && (ctx.hate == Hate::Take || !ctx.take.is_empty());
    let (rank, fits) = match t.group.as_str() {
        // Absorbing Fury every 10 s: it opens Pressure Wave and Roiling Hack, they Seismic Billow
        "FI_SEISMICDRAIN" => (BASIC, true),
        // Pressure Wave does more than Roiling Hack
        "FI_SEISMICIMPACT" => (STRONG, true),
        "FI_DRAINWAVE" => (BASIC, true),
        // Seismic Billow, Revival Wave, Wrathful Explosion, Riplash: the next step of a chain
        "FI_SEISMICBILLOW" | "FI_WHIRLTORNADO" | "FI_RAGEBURST" | "RI_FORWARDSTRIKE" => (STRONG, true),
        // Severe Precision Cut, Whirling Advance, Unraveling Assault: strong enough for one
        "FI_CHARGINGSHOCK" | "FI_DRAGONSLASH" | "FI_MOVEWHIRL" => (STRONG, true),
        // Piercing Rupture: 600 less defence for 30 s
        "FI_STIGMA_SHOCKBURST" => (OPENS, n >= 2 || ctx.tough),
        // Exhausting Wave three times, for Revival Wave: they give HP
        "FI_WHIRLDRAIN" => (STRONG, again || n >= 2 || ctx.tough || below(60)),
        // Earthquake Wave
        "FI_HEAVYIMPACT" => (STRONG, n >= 2 || ctx.tough),
        // Howl: 360 less attack, and more hate (107,282) than any taunt
        "FI_HOWLING" => (OPENS, tanks && (n >= 3 || ctx.tough)),
        // Wrathful Wave
        "FI_WHIRLWIND" => (BIG, n >= 4),
        // Punishing Wave roots them
        "KN_FORTITUDEWAVE" => (FREE, n >= 2 || below(50)),
        BATTLE_CALL => (BASIC, tanks && (n >= 2 || ctx.tough)),
        // Blinding Burst: they miss four times in five
        "AS_BLINDINGBURST" => (FREE, ctx.hit_lately && (!ctx.others.is_empty() || ctx.hp_percent < 50)),
        // Winter Binding (it opens Graspbreaker, 10 m back), Requiem
        "WI_FROZENFIELD" => (FREE, ctx.hit_lately && (next_to_us >= 2 || (next_to_us == 1 && ctx.hp_percent < 50))),
        "AR_SONGOFREST" => (FREE, ctx.hit_lately && next_to_us >= 2),
        // Illusion Storm stuns, but brings 22,000 hate along: not to a tank's
        "WI_ILLUSIONSTORM" => (FREE, !matches!(ctx.hate, Hate::Leave | Hate::Shed) && (n >= 2 || scene.pvp || below(60))),
        // Meteorite, up to four times
        "WI_RAISINGSTORM" => (STRONG, n >= 3 || (again && n >= 2)),
        // Slumberswept Wind: the next hit would wake them
        "WI_WINDSLEEP" => return None,
        "CH_TREMOR" => (BIG, n >= 3 || below(40)),
        // Stilling Word keeps physical skills off for 10 s and does no damage: behind Tremor
        "CH_ETERNALSEAL" => (BASIC, n >= 3 && (ctx.tough || scene.pvp) && ctx.hp_percent < 60),
        // Chilling Wave (18,000 hate)
        "RI_FORWARDATTACK" => (BASIC, ctx.hate != Hate::Shed),
        // Annihilation Barrage
        "RI_EXPLODEDP" => (BIG, n >= 3),
        _ => (STRONG, t.damages && n >= 2),
    };
    (n > 0 && fits).then_some(rank)
}

impl SkillBook {
    /// One that hits whoever stands around us or in front of us. `follow_up`: the next step of a chain is ready
    /// among the attacks.
    pub fn area_choice(&self, ctx: &Context, follow_up: bool) -> Option<Choice> {
        ctx.target_distance?;
        let now = Instant::now();
        let only_steps = follow_up || ctx.attacks == Attacks::FollowUps;
        let t = self
            .of_kind(Kind::Around)
            .filter(|t| !only_steps || self.follows_up(t, now) > 0)
            .filter(|t| self.can_cast(t, ctx) && self.leaves_mana(t, ctx) && self.dp_to_spare(t, ctx) && needs_met(t, ctx))
            .filter(|t| t.target_status == 0 || t.target_status & ctx.target_abnormals != 0)
            .filter_map(|t| {
                let s = if t.group == BATTLE_CALL { BATTLE_CALL_SHAPE } else { t.shape? };
                let rank = worth(t, self.hits(&s, ctx, t.max_targets), ctx, self.repeats(t, now))?;
                self.disturbs_nobody(&s, ctx).then_some((rank, t))
            })
            .max_by_key(|(rank, t)| (self.follows_up(t, now), *rank, t.cooldown, t.id))
            .map(|(_, t)| t)?;
        // (at the target, as far as we go: an attack like the others. The server takes us for it, `FirstTargetProperty`, and
        // counts no flight time)
        let target = if t.group == BATTLE_CALL { SkillTarget::Me } else { SkillTarget::Enemy };
        Some(self.choice_of(t, target, 0.0))
    }

    /// Whether what members count on for their heals is left (`Context::keep_for_heals`).
    fn leaves_mana(&self, t: &SkillTemplate, ctx: &Context) -> bool {
        t.mp_cost == 0 || !ctx.keep_for_heals || ctx.mp >= t.mp_cost.saturating_add(self.heal_reserve())
    }

    /// How many in the fight a skill around us or in front of us hits.
    fn hits(&self, s: &AreaShape, ctx: &Context, most: u32) -> usize {
        let n = if s.dist <= 0.0 || s.angle >= 360.0 {
            let reach = s.dist.max(s.radius);
            ctx.scene.foes.iter().filter(|f| f.distance <= reach).count()
        } else if let Some(c) = ctx.crowd {
            c.hits_in_front(s)
        } else {
            // (no telling where the others are)
            usize::from(ctx.target_distance.is_some_and(|d| d <= s.dist))
        };
        if most > 0 { n.min(most as usize) } else { n }
    }

    /// Whether it hits nobody who should be left alone: who isn't in the fight, whom we hold, and enemy players while we
    /// fight monsters.
    fn disturbs_nobody(&self, s: &AreaShape, ctx: &Context) -> bool {
        let reach = s.dist.max(s.radius);
        !self.wakes_held(reach, ctx) && !draws_players(reach, ctx) && ctx.crowd.is_none_or(|c| c.player || c.in_area(s) == 0)
    }

    /// Whether one we hold is within `reach` of us. (Asleep for long it is out of the list: then we don't know.)
    pub(super) fn wakes_held(&self, reach: f32, ctx: &Context) -> bool {
        self.held().iter().any(|id| ctx.scene.foes.iter().find(|f| f.id == *id).is_none_or(|f| f.distance <= reach + AREA_MARGIN))
    }

    /// A skill of ours went out around us: whoever it puts to sleep or roots counts as held, but for the `target`, which we go
    /// on hitting. (A Templar's Punishing Wave doesn't: it stays among them.)
    pub fn hold_around(&mut self, choice: &Choice, foes: &[Other], target: Option<u32>) {
        let Some(t) = self.data.skills.get(choice.skill_id).filter(|t| SHAKES_OFF.contains(&t.group.as_str())) else { return };
        let (reach, lasts) = (t.shape.map_or(0.0, |s| s.radius), t.sleep_ms.max(t.root_ms));
        let now = Instant::now();
        let hit = Duration::from_millis(choice.hit_time_ms as u64);
        for f in foes.iter().filter(|f| Some(f.id) != target && f.distance <= reach) {
            // (300 ms for the way there and back, like `on_result`)
            let held = super::Held { lands: now + hit + Duration::from_millis(300), until: now + hit + Duration::from_millis(lasts as u64) };
            self.held.insert(f.id, held);
        }
    }

    /// A skill at the place where the `target` will be when it lands, for two at least or a tough one that stands still.
    /// `marks`: who is in the fight; `keep_off`: whom not to hit (held, or enemy players while we fight monsters).
    pub fn ground_choice(&self, ctx: &Context, me: &Position, target: u32, marks: &[Mark], keep_off: &[Position]) -> Option<Choice> {
        if ctx.attacks == Attacks::FollowUps {
            return None;
        }
        let aim = marks.iter().find(|m| m.id == target)?;
        let (_, t, at) = self
            .of_kind(Kind::Ground)
            .filter(|t| self.can_cast(t, ctx) && self.leaves_mana(t, ctx) && self.dp_to_spare(t, ctx) && needs_met(t, ctx))
            .filter_map(|t| {
                let b = blast(t)?;
                let at = aim.after(b.lands);
                // (the server doesn't check the range of a place, the retail client does)
                if at.distance(me) > t.range? || (b.slow && !aim.stands()) {
                    return None;
                }
                // (`TargetRangeProperty`: the height of whoever Flaming Meteor hits counts from us, not from the place)
                let level = if t.shape.is_some() { me.z } else { at.z };
                let hit = |m: &&Mark| {
                    let p = m.after(b.lands);
                    p.distance_2d(&at) <= b.radius && (p.z - level).abs() <= b.altitude && (!b.slow || m.stands())
                };
                let n = marks.iter().filter(hit).count();
                let alone = n == 1 && ctx.tough && aim.stands() && (t.cast_ms <= SHORT_CAST_MS || !ctx.hit_lately);
                let quiet = ctx.crowd.is_none_or(|c| c.player || c.near(&at, b.radius, b.altitude) == 0) && keep_off.iter().all(|p| p.distance_2d(&at) > b.radius + AREA_MARGIN);
                ((n >= 2 || alone) && quiet).then_some((n, t, at))
            })
            .max_by_key(|(n, t, _)| (*n, t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Place(at), at.distance(me)))
    }

    /// Whether a skill of this group went out within the last moments.
    pub(super) fn went_out(&self, group: &str, within: Duration) -> bool {
        let now = Instant::now();
        let ready_at = |t: &SkillTemplate| self.cooldown_until.get(&t.cooldown_key()).copied();
        self.known().filter(|t| t.group == group).any(|t| ready_at(t).is_some_and(|at| now + Duration::from_millis(t.cooldown as u64 * 100) < at + within))
    }
}

/// Whether enemy players who leave us alone would be hit within `reach`.
pub(super) fn draws_players(reach: f32, ctx: &Context) -> bool {
    !ctx.scene.pvp && ctx.enemy_player.is_some_and(|d| d <= reach + AREA_MARGIN)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::tests::{book, fight, landed};
    use super::super::*;
    use super::*;

    const OTHERS: [Other; 1] = [Other { id: 2, distance: 3.0, hp_percent: 100 }];

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    /// What goes out with foes at these distances, the target first (ids from 1), and all the divine power.
    fn pick(b: &SkillBook, at: &[f32], follow_up: bool, set: impl Fn(&mut Context)) -> Option<(u16, String)> {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let foes: Vec<Other> = at.iter().enumerate().map(|(i, d)| Other { id: i as u32 + 1, distance: *d, hp_percent: 100 }).collect();
        let mut ctx = Context { target_distance: at.first().copied(), dp: 4000, scene: Scene { foes: &foes, ..Scene::default() }, ..fight(&inv, &none, &[]) };
        set(&mut ctx);
        b.area_choice(&ctx, follow_up).map(|c| (c.skill_id, c.name.trim().to_string()))
    }

    fn goes(b: &SkillBook, at: &[f32], set: impl Fn(&mut Context)) -> bool {
        pick(b, at, false, set).is_some()
    }

    /// The next one, which lands.
    fn cast(b: &mut SkillBook, at: &[f32], follow_up: bool) -> String {
        let Some((id, name)) = pick(b, at, follow_up, |_| {}) else { return "nothing".into() };
        landed(b, id);
        name
    }

    #[test]
    fn gladiators_chain() {
        let names = ["Absorbing Fury", "Roiling Hack", "Pressure Wave", "Seismic Billow"];
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &names) else { return };
        assert_eq!(cast(&mut b, &[2.0], true), "nothing", "another chain goes on");
        assert_eq!(cast(&mut b, &[2.0], false), "Absorbing Fury", "for one too");
        assert_eq!(cast(&mut b, &[2.0], true), "Pressure Wave");
        assert_eq!(cast(&mut b, &[2.0], true), "Seismic Billow");
        assert_eq!(cast(&mut b, &[2.0], false), "nothing", "all on cooldown");
        let mut b = book(1, "GREATSWORD", OffHand::Empty, &["Absorbing Fury", "Roiling Hack", "Seismic Billow"]).unwrap();
        assert_eq!([(); 3].map(|_| cast(&mut b, &[2.0], false)), ["Absorbing Fury", "Roiling Hack", "Seismic Billow"]);
        // out of reach, or with the wrong weapon
        let b = book(1, "GREATSWORD", OffHand::Empty, &["Absorbing Fury"]).unwrap();
        assert!(!goes(&b, &[7.5], |_| {}));
        let b = book(1, "SWORD", OffHand::Shield, &["Absorbing Fury"]).unwrap();
        assert!(!goes(&b, &[2.0], |_| {}));
    }

    #[test]
    fn exhausting_wave_three_times() {
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Exhausting Wave", "Revival Wave"]) else { return };
        assert!(!goes(&b, &[2.0], |_| {}) && goes(&b, &[2.0], |c| c.tough = true));
        assert_eq!([(); 4].map(|_| cast(&mut b, &[2.0, 3.0], false)), ["Exhausting Wave", "Exhausting Wave", "Exhausting Wave", "Revival Wave"]);
    }

    #[test]
    fn gladiators_others() {
        let one = |name: &str| book(1, "GREATSWORD", OffHand::Empty, &[name]);
        let Some(rupture) = one("Piercing Rupture") else { return };
        assert!(!goes(&rupture, &[2.0], |_| {}) && goes(&rupture, &[2.0, 9.0], |_| {}) && goes(&rupture, &[2.0], |c| c.tough = true));
        let quake = one("Earthquake Wave").unwrap();
        assert!(!goes(&quake, &[2.0], |_| {}) && goes(&quake, &[2.0, 9.0], |_| {}));
        assert!(goes(&one("Severe Precision Cut").unwrap(), &[2.0], |_| {}));
        assert!(goes(&one("Whirling Advance").unwrap(), &[2.0], |_| {}));
        assert!(goes(&one("Unraveling Assault").unwrap(), &[2.0], |_| {}));
        let wave = one("Wrathful Wave").unwrap();
        assert!(!goes(&wave, &[2.0, 5.0, 9.0], |c| c.tough = true) && goes(&wave, &[2.0, 5.0, 9.0, 15.0], |_| {}));
        assert!(!goes(&wave, &[2.0, 5.0, 9.0, 15.0], |c| c.dp = 3999));
        // the opener before the rest
        let b = book(1, "GREATSWORD", OffHand::Empty, &["Piercing Rupture", "Severe Precision Cut", "Absorbing Fury"]).unwrap();
        assert_eq!(pick(&b, &[2.0, 3.0], false, |_| {}).unwrap().1, "Piercing Rupture");
        assert_eq!(pick(&b, &[2.0], false, |_| {}).unwrap().1, "Severe Precision Cut");
    }

    /// Howl and Battle Call make monsters hate us: only for a tank in a party.
    #[test]
    fn tanks_shout() {
        let Some(howl) = book(1, "GREATSWORD", OffHand::Empty, &["Howl"]) else { return };
        let call = book(2, "SWORD", OffHand::Shield, &["Battle Call"]).unwrap();
        for b in [&howl, &call] {
            let three = [2.0, 3.0, 4.0];
            assert!(!goes(b, &three, |c| c.hate = Hate::Take), "alone");
            assert!(!goes(b, &three, |c| c.scene.in_party = true), "no tank");
            fn tank(c: &mut Context) {
                (c.scene.in_party, c.hate) = (true, Hate::Take);
            }
            assert!(goes(b, &three, tank));
            assert!(!goes(b, &[2.0], tank));
            assert!(goes(b, &[2.0], |c| (c.scene.in_party, c.hate, c.tough) = (true, Hate::Take, true)));
            assert!(!goes(b, &three, |c| (c.scene.in_party, c.hate, c.enemy_player) = (true, Hate::Take, Some(8.5))));
        }
    }

    #[test]
    fn wrathful_explosion_after_remove_shock() {
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Wrathful Explosion"]) else { return };
        // Remove Shock: every class has it
        b.learn(&[(283, 1)]);
        assert!(!goes(&b, &[2.0, 3.0], |_| {}));
        landed(&mut b, 283);
        assert_eq!(pick(&b, &[2.0], true, |_| {}).unwrap().1, "Wrathful Explosion");
    }

    #[test]
    fn to_get_free() {
        fn hit(c: &mut Context) {
            c.hit_lately = true;
        }
        fn hurt(c: &mut Context) {
            (c.hit_lately, c.hp_percent) = (true, 45);
        }
        // Punishing Wave roots those around a Templar
        let Some(b) = book(2, "SWORD", OffHand::Shield, &["Punishing Wave"]) else { return };
        assert!(!goes(&b, &[2.0], hit) && goes(&b, &[2.0, 3.0], |_| {}) && goes(&b, &[2.0], hurt));
        let b = book(4, "DAGGER", OffHand::Weapon, &["Blinding Burst"]).unwrap();
        assert!(!goes(&b, &[2.0], hit) && goes(&b, &[2.0], hurt));
        assert!(goes(&b, &[2.0, 3.0], |c| (c.hit_lately, c.others) = (true, &OTHERS)) && !goes(&b, &[2.0, 3.0], |c| c.others = &OTHERS));
        let b = book(7, "ORB", OffHand::Empty, &["Winter Binding"]).unwrap();
        assert!(!goes(&b, &[14.0, 12.0], hit), "none of them next to us");
        assert!(goes(&b, &[2.0, 3.0], hit) && !goes(&b, &[2.0], hit) && goes(&b, &[2.0], hurt));
        let b = book(16, "HARP", OffHand::Empty, &["Requiem"]).unwrap();
        assert!(goes(&b, &[2.0, 3.0], hit) && !goes(&b, &[2.0], hurt) && !goes(&b, &[2.0, 3.0], |_| {}));
    }

    #[test]
    fn sorcerers_around_themselves() {
        let Some(b) = book(7, "ORB", OffHand::Empty, &["Illusion Storm"]) else { return };
        assert!(!goes(&b, &[5.0], |_| {}) && goes(&b, &[5.0, 9.0], |_| {}) && !goes(&b, &[5.0, 9.0], |c| c.hate = Hate::Leave));
        assert!(goes(&b, &[5.0], |c| c.scene.pvp = true));
        let mut b = book(7, "ORB", OffHand::Empty, &["Meteorite"]).unwrap();
        assert!(!goes(&b, &[5.0, 6.0], |_| {}));
        assert_eq!([(); 5].map(|_| cast(&mut b, &[5.0, 6.0, 7.0], false)), ["Meteorite", "Meteorite", "Meteorite", "Meteorite", "nothing"]);
        let b = book(7, "ORB", OffHand::Empty, &["Slumberswept Wind"]).unwrap();
        assert!(!goes(&b, &[2.0, 3.0, 4.0], |c| c.hit_lately = true));
    }

    #[test]
    fn chanters_around_themselves() {
        fn hurt(c: &mut Context) {
            (c.hit_lately, c.hp_percent) = (true, 35);
        }
        let Some(b) = book(11, "STAFF", OffHand::Empty, &["Tremor"]) else { return };
        assert!(!goes(&b, &[2.0, 3.0], |_| {}) && goes(&b, &[2.0, 3.0, 12.0], |_| {}) && goes(&b, &[2.0], hurt));
        let b = book(11, "STAFF", OffHand::Empty, &["Stilling Word", "Tremor"]).unwrap();
        assert_eq!(pick(&b, &[2.0, 3.0, 4.0], false, |c| (c.tough, c.hp_percent) = (true, 50)).unwrap().1, "Tremor");
        let b = book(11, "STAFF", OffHand::Empty, &["Stilling Word"]).unwrap();
        assert!(!goes(&b, &[2.0, 3.0, 4.0], |_| {}) && goes(&b, &[2.0, 3.0, 4.0], |c| (c.tough, c.hp_percent) = (true, 50)));
    }

    /// Cones go towards the target.
    #[test]
    fn aethertechs_in_front() {
        let Some(mut b) = book(13, "KEYBLADE", OffHand::Empty, &["Chilling Wave", "Riplash"]) else { return };
        assert!(!goes(&b, &[16.0], |_| {}) && !goes(&b, &[10.0], |c| c.hate = Hate::Shed));
        assert_eq!([(); 3].map(|_| cast(&mut b, &[10.0], false)), ["Chilling Wave", "Riplash", "nothing"]);
        b.set_riding(false);
        let b = book(13, "KEYBLADE", OffHand::Empty, &["Annihilation Barrage"]).unwrap();
        let foe = |id, x, y| Foe { id, at: at(x, y), dying: false };
        let ahead = Crowd { target: at(10.0, 0.0), target_on_us: true, on_us: vec![foe(2, 8.0, 3.0), foe(3, 5.0, -4.0)], ..Crowd::default() };
        let behind = Crowd { on_us: vec![foe(2, 8.0, 3.0), foe(3, -5.0, 0.0)], ..ahead.clone() };
        let with = |crowd: &Crowd| {
            let (inv, none) = (HashMap::new(), |_: u16| None);
            b.area_choice(&Context { dp: 4000, crowd: Some(crowd), ..fight(&inv, &none, &[]) }, false).is_some()
        };
        assert!(with(&ahead) && !with(&behind));
    }

    /// Nobody who isn't in the fight, whom we hold, nor a player who leaves us alone.
    #[test]
    fn who_is_left_alone() {
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Absorbing Fury"]) else { return };
        let with = |b: &SkillBook, unpulled: &[Position], player: bool| {
            let (inv, none) = (HashMap::new(), |_: u16| None);
            let crowd = Crowd { target: at(2.0, 0.0), unpulled: unpulled.to_vec(), player, ..Crowd::default() };
            let foes = [Other { id: 1, distance: 2.0, hp_percent: 100 }];
            b.area_choice(&Context { target_distance: Some(2.0), crowd: Some(&crowd), scene: Scene { foes: &foes, pvp: player, ..Scene::default() }, ..fight(&inv, &none, &[]) }, false).is_some()
        };
        assert!(with(&b, &[at(-10.0, 0.0)], false) && !with(&b, &[at(-8.5, 0.0)], false) && with(&b, &[at(-8.5, 0.0)], true));
        assert!(!goes(&b, &[2.0], |c| c.enemy_player = Some(8.0)) && goes(&b, &[2.0], |c| c.enemy_player = Some(10.0)));
        assert!(goes(&b, &[2.0], |c| (c.enemy_player, c.scene.pvp) = (Some(2.0), true)));
        let now = Instant::now();
        b.held.insert(2, Held { lands: now, until: now + Duration::from_secs(10) });
        assert!(goes(&b, &[2.0, 12.0], |_| {}) && !goes(&b, &[2.0, 6.0], |_| {}) && !goes(&b, &[2.0], |_| {}), "no telling where it is");
    }

    /// Whoever Requiem puts to sleep isn't to be woken.
    #[test]
    fn requiem_holds_them() {
        let Some(mut b) = book(16, "HARP", OffHand::Empty, &["Requiem"]) else { return };
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let foes = [1, 2, 3].map(|id| Other { id, distance: id as f32 * 3.0 - 1.0, hp_percent: 100 });
        let ctx = Context { target_distance: Some(2.0), hit_lately: true, scene: Scene { foes: &foes, ..Scene::default() }, ..fight(&inv, &none, &[]) };
        let choice = b.area_choice(&ctx, false).unwrap();
        b.hold_around(&choice, &foes, Some(1));
        assert_eq!(b.held(), [2], "not the target, nor one 8 m away");
    }

    fn mark(id: u32, x: f32, y: f32) -> Mark {
        Mark { id, from: at(x, y), to: None }
    }

    /// What goes at the ground with these in the fight, target 1, we at 0.
    fn thrown(b: &SkillBook, marks: &[Mark], keep_off: &[Position], set: impl Fn(&mut Context)) -> Option<Position> {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let mut ctx = fight(&inv, &none, &[]);
        set(&mut ctx);
        match b.ground_choice(&ctx, &at(0.0, 0.0), 1, marks, keep_off)?.target {
            SkillTarget::Place(p) => Some(p),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn at_the_ground() {
        for name in ["Flaming Meteor", "Ice Sheet", "Mounting Explosion"] {
            let Some(b) = book(7, "ORB", OffHand::Empty, &[name]) else { return };
            let two = [mark(1, 15.0, 0.0), mark(2, 15.0, 3.5)];
            assert_eq!(thrown(&b, &two, &[], |_| {}), Some(at(15.0, 0.0)), "{name}");
            assert_eq!(thrown(&b, &two, &[at(15.0, -5.0)], |_| {}), None, "{name}: one we hold");
            assert_eq!(thrown(&b, &[mark(1, 15.0, 0.0), mark(2, 15.0, 7.0)], &[], |_| {}), None, "{name}: too far apart");
            assert_eq!(thrown(&b, &[mark(1, 26.0, 0.0), mark(2, 25.0, 0.0)], &[], |_| {}), None, "{name}: out of range");
            assert_eq!(thrown(&b, &two[..1], &[], |_| {}), None, "{name}: one alone");
            assert!(thrown(&b, &two[..1], &[], |c| c.tough = true).is_some(), "{name}: a tough one");
            let walks = [Mark { to: Some((at(0.0, 0.0), 5.0)), ..mark(1, 15.0, 0.0) }];
            assert_eq!(thrown(&b, &walks, &[], |c| c.tough = true), None, "{name}: on its way");
            let near = Crowd { target: at(15.0, 0.0), unpulled: vec![at(20.5, 0.0)], ..Crowd::default() };
            let (inv, none) = (HashMap::new(), |_: u16| None);
            assert!(b.ground_choice(&Context { crowd: Some(&near), ..fight(&inv, &none, &[]) }, &at(0.0, 0.0), 1, &two, &[]).is_none(), "{name}: brings another");
        }
    }

    /// Flaming Meteor takes 1.5 s: where two that come for us will be by then.
    #[test]
    fn where_they_will_be() {
        let Some(b) = book(7, "ORB", OffHand::Empty, &["Flaming Meteor"]) else { return };
        let coming = |id, x, y| Mark { to: Some((at(1.0, 0.0), 6.0)), ..mark(id, x, y) };
        let p = thrown(&b, &[coming(1, 20.0, 0.0), coming(2, 22.0, 0.0)], &[], |_| {}).unwrap();
        assert!((p.x - 11.0).abs() < 0.01 && p.y == 0.0, "{p:?}");
        // those who stand above us aren't hit
        let up = |m: Mark| Mark { from: Position { z: 5.0, ..m.from }, ..m };
        assert_eq!(thrown(&b, &[up(mark(1, 15.0, 0.0)), up(mark(2, 15.0, 2.0))], &[], |_| {}), None);
        // the lone tough one not under blows
        assert_eq!(thrown(&b, &[mark(1, 15.0, 0.0)], &[], |c| (c.tough, c.hit_lately) = (true, true)), None);
        assert_eq!(mark(1, 3.0, 0.0).after(Duration::from_secs(9)), at(3.0, 0.0));
        assert_eq!(coming(1, 20.0, 0.0).after(Duration::from_secs(9)), at(1.0, 0.0), "no farther than it goes");
    }

    /// Aether's Hold, Aether Flame while it is in the air, and Magic Fist last: that lets it down.
    #[test]
    fn lifted() {
        let Some(mut b) = book(7, "ORB", OffHand::Empty, &["Aether's Hold", "Aether Flame", "Magic Fist"]) else { return };
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let base = fight(&inv, &none, &[]);
        let lift = b.choose(&base).unwrap();
        assert_eq!(lift.name.trim(), "Aether's Hold");
        landed(&mut b, lift.skill_id);
        let up = b.known().find(|t| t.name.trim() == "Magic Fist").unwrap().target_status;
        assert!(up != 0);
        let ctx = Context { target_abnormals: up, ..base };
        let flame = b.choose(&ctx).unwrap();
        assert_eq!(flame.name.trim(), "Aether Flame");
        landed(&mut b, flame.skill_id);
        assert!(b.went_out("WI_FIRESHOOTER", Duration::from_secs(2)) && !b.went_out("WI_WIZARDRYHOOK", Duration::ZERO));
        assert_eq!(b.choose(&ctx).unwrap().name.trim(), "Magic Fist");
        let b = book(7, "ORB", OffHand::Empty, &["Magic Fist"]).unwrap();
        assert!(b.choose(&ctx).is_some() && b.choose(&base).is_none());
    }
}
