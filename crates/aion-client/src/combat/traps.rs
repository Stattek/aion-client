//! Traps, and what makes them go out faster (`Kind::Trap`).
//!
//! On the server (`SummonTrapEffect`, `TrapNpcAI`, `TrapGameStats`): a trap lies 2 m ahead of us, for 60 s, and goes off at
//! once when an enemy is within 5 m of it, or as soon as one walks there; what its skill hits is within the same 5 m (10 m
//! for a few, by their names). Two at most: a third takes the first away.

use aion_proto::game::types::Position;

use super::areas::draws_players;
use super::{Attacks, Choice, Context, Kind, SkillBook, SkillTarget};
use crate::crowd::Crowd;

/// So far ahead of us.
const AHEAD: f32 = 2.0;
const REACH: f32 = 5.0;
const REACH_FAR: f32 = 10.0;
/// The target sets a trap off from so near us (`AHEAD` + `REACH`, less what it may move meanwhile, or a wall keep off).
pub const SETS_OFF: f32 = 5.0;
/// Propelling Trap reaches only 3 m.
const SETS_OFF_SHORT: f32 = 4.0;
/// A poison of 24 s is lost on one with less HP (percent) than this.
const POISON_FROM: u32 = 30;
/// Nimble Fingers: traps take no time to lay for 5 s.
const NIMBLE_FINGERS: &str = "RA_QUICKSETTING";
const POISONING: &str = "RA_POISONTRAP";

/// How far a trap's skill reaches: farther for those the server knows by the Asmodians' names.
fn reach(group: &str) -> f32 {
    match group {
        "RA_SNAKEBITETRAP" | "RA_SANDSTORMTRAP" | "RA_SPIKEBITETRAP" => REACH_FAR,
        _ => REACH,
    }
}

/// Where a trap of ours lies: we face the target.
fn lies_at(c: &Crowd) -> Position {
    let (dx, dy) = (c.target.x - c.me.x, c.target.y - c.me.y);
    let way = dx.hypot(dy).max(0.1);
    Position { x: c.me.x + dx * AHEAD / way, y: c.me.y + dy * AHEAD / way, ..c.me }
}

impl SkillBook {
    /// A trap to lay now, for the target and whoever else is near it. `Context::target_distance`: where the target will be
    /// once the trap lies there.
    pub fn trap_choice(&self, ctx: &Context) -> Option<Choice> {
        let distance = ctx.target_distance.filter(|d| *d <= SETS_OFF)?;
        // (in the air it would lie on the ground below)
        if ctx.scene.flying || ctx.attacks == Attacks::FollowUps {
            return None;
        }
        // the target, and the others on us near the trap
        let n = 1 + match ctx.crowd {
            Some(c) => c.on_us.iter().filter(|f| f.at.distance(&lies_at(c)) <= REACH).count(),
            None => ctx.scene.foes.iter().filter(|f| f.distance <= REACH - AHEAD).count().saturating_sub(1),
        };
        let pressed = |below: u32| ctx.hit_lately && ctx.hp_percent < below;
        let poisons = self.of_kind(Kind::Trap).any(|t| t.group == POISONING);
        let worth = |group: &str| {
            let (rank, fits) = match group {
                // 5,000 damage
                "RA_BLAZINGTRAP" => (9, true),
                POISONING => (8, ctx.tough || ctx.scene.target_hp >= POISON_FROM),
                // Spike Trap roots one; it shares its cooldown with Poisoning Trap
                "RA_SPIKETRAP" => (8, !poisons),
                // Spike Bite Trap roots four, Sandstorm Trap blinds six and hurts them; one cooldown for both
                "RA_SPIKEBITETRAP" => (if pressed(50) { 7 } else { 5 }, n >= 2),
                "RA_SANDSTORMTRAP" => (6, n >= 2),
                // Skybound Trap lifts four
                "RA_SNAKEBITETRAP" => (4, true),
                // what does little: Propelling Trap (4 s until it blows), Trap of Slowing, Staggering Trap, Sleeping Trap
                "RA_SHOCKWAVETRAP" => (3, distance <= SETS_OFF_SHORT),
                "RA_THROWINGTRAP" => (2, pressed(60)),
                "RA_SHOCKTRAP" => (2, n >= 2),
                "RA_SLEEPINGTRAP" => (1, n >= 2 && pressed(50)),
                // Trap of Clairvoyance shows who hides: we never know that somebody does
                _ => (0, false),
            };
            fits.then_some(rank)
        };
        let quiet = |reach: f32| {
            !self.wakes_held(AHEAD + reach, ctx) && !draws_players(AHEAD + reach, ctx) && ctx.crowd.is_none_or(|c| c.player || c.near(&lies_at(c), reach, REACH) == 0)
        };
        let traps: Vec<_> = self.of_kind(Kind::Trap).filter(|t| self.can_cast(t, ctx) && quiet(reach(&t.group))).filter_map(|t| Some((worth(&t.group)?, t))).collect();
        let nimble = self.of_kind(Kind::Trap).find(|t| t.group == NIMBLE_FINGERS);
        let fast = nimble.is_some_and(|t| ctx.on_me.contains(&t.id));
        // (one alone isn't worth it: 2 min)
        let slow = traps.iter().filter(|(_, t)| t.cast_ms > 0);
        if let Some(t) = nimble.filter(|t| !fast && self.can_cast(t, ctx)) {
            // (two that share a cooldown are one)
            let mut timers: Vec<u32> = slow.map(|(_, t)| t.cooldown_key()).collect();
            timers.sort();
            timers.dedup();
            if timers.len() >= 2 {
                return Some(self.choice_of(t, SkillTarget::Me, 0.0));
            }
        }
        let (_, t) = traps.iter().max_by_key(|(rank, t)| (*rank, t.id))?;
        let choice = self.choice_of(t, SkillTarget::Me, 0.0);
        Some(Choice { cast_ms: if fast { 0 } else { choice.cast_ms }, ..choice })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::tests::{book, fight, landed};
    use super::super::*;

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: 0.0, heading: 0 }
    }

    /// What is laid with the target at 4 m and `others` on us.
    fn pick(b: &SkillBook, others: &[Position], set: impl Fn(&mut Context)) -> Option<Choice> {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let on_us = others.iter().map(|p| Foe { id: 2, at: *p, dying: false }).collect();
        let crowd = Crowd { target: at(4.0, 0.0), target_on_us: true, on_us, ..Crowd::default() };
        let mut ctx = Context { target_distance: Some(4.0), crowd: Some(&crowd), ..fight(&inv, &none, &[]) };
        set(&mut ctx);
        b.trap_choice(&ctx)
    }

    fn name(b: &SkillBook, others: &[Position], set: impl Fn(&mut Context)) -> String {
        pick(b, others, set).map_or("nothing".into(), |c| c.name.trim().to_string())
    }

    fn cast(b: &mut SkillBook, others: &[Position]) -> String {
        let Some(c) = pick(b, others, |_| {}) else { return "nothing".into() };
        landed(b, c.skill_id);
        c.name.trim().to_string()
    }

    const NEAR: [Position; 1] = [Position { x: 3.0, y: 2.0, z: 0.0, heading: 0 }];

    #[test]
    fn traps_in_their_order() {
        let all = ["Blazing Trap", "Poisoning Trap", "Spike Trap", "Spike Bite Trap", "Sandstorm Trap", "Skybound Trap", "Trap of Clairvoyance"];
        let Some(mut b) = book(5, "BOW", OffHand::Empty, &all) else { return };
        assert_eq!([(); 4].map(|_| cast(&mut b, &NEAR)), ["Blazing Trap", "Poisoning Trap", "Sandstorm Trap", "Skybound Trap"]);
        assert_eq!(cast(&mut b, &NEAR), "nothing", "one cooldown for two of them, and never Clairvoyance");
        let mut b = book(5, "BOW", OffHand::Empty, &all).unwrap();
        assert_eq!([(); 4].map(|_| cast(&mut b, &[])), ["Blazing Trap", "Poisoning Trap", "Skybound Trap", "nothing"], "for one");
    }

    #[test]
    fn each_trap() {
        let one = |name: &str| book(5, "BOW", OffHand::Empty, &[name]);
        let Some(blazing) = one("Blazing Trap") else { return };
        assert_eq!(pick(&blazing, &[], |_| {}).map(|c| c.target), Some(SkillTarget::Me));
        assert_eq!(name(&blazing, &[], |c| c.target_distance = Some(6.0)), "nothing");
        assert_eq!(name(&blazing, &[], |c| c.scene.flying = true), "nothing");
        assert_eq!(name(&blazing, &[], |c| c.attacks = Attacks::FollowUps), "nothing");
        assert_eq!(name(&one("Poisoning Trap").unwrap(), &[], |c| c.scene.target_hp = 20), "nothing", "dead before it works");
        assert_eq!(name(&one("Spike Trap").unwrap(), &[], |_| {}), "Spike Trap");
        // hurt: those that root before the one that blinds
        let b = book(5, "BOW", OffHand::Empty, &["Spike Bite Trap", "Sandstorm Trap"]).unwrap();
        assert_eq!(name(&b, &NEAR, |_| {}), "Sandstorm Trap");
        assert_eq!(name(&b, &NEAR, |c| (c.hit_lately, c.hp_percent) = (true, 40)), "Spike Bite Trap");
        assert_eq!(name(&b, &[at(-6.0, 0.0)], |_| {}), "nothing", "too far behind us");
        let slowing = one("Trap of Slowing").unwrap();
        assert_eq!(name(&slowing, &[], |_| {}), "nothing");
        assert_eq!(name(&slowing, &[], |c| (c.hit_lately, c.hp_percent) = (true, 50)), "Trap of Slowing");
        let sleeping = one("Sleeping Trap").unwrap();
        assert_eq!(name(&sleeping, &[], |c| (c.hit_lately, c.hp_percent) = (true, 40)), "nothing");
        assert_eq!(name(&sleeping, &NEAR, |c| (c.hit_lately, c.hp_percent) = (true, 40)), "Sleeping Trap");
        assert_eq!(name(&one("Staggering Trap").unwrap(), &NEAR, |_| {}), "Staggering Trap");
        let propelling = one("Propelling Trap").unwrap();
        assert_eq!(name(&propelling, &[], |_| {}), "Propelling Trap");
        assert_eq!(name(&propelling, &[], |c| c.target_distance = Some(4.5)), "nothing");
        assert_eq!(name(&one("Trap of Clairvoyance").unwrap(), &[], |c| c.scene.pvp = true), "nothing");
    }

    #[test]
    fn nimble_fingers_for_two() {
        let Some(mut b) = book(5, "BOW", OffHand::Empty, &["Nimble Fingers", "Poisoning Trap", "Skybound Trap"]) else { return };
        let c = pick(&b, &[], |_| {}).unwrap();
        assert_eq!(c.name.trim(), "Nimble Fingers");
        landed(&mut b, c.skill_id);
        assert!(pick(&b, &[], |_| {}).unwrap().cast_ms > 0, "not on us yet");
        let c = pick(&b, &[], |c| c.on_me = &[913]).unwrap();
        assert_eq!((c.name.trim(), c.cast_ms), ("Poisoning Trap", 0));
        // one with a cast time, and one without
        let b = book(5, "BOW", OffHand::Empty, &["Nimble Fingers", "Poisoning Trap", "Blazing Trap"]).unwrap();
        assert_eq!(name(&b, &[], |_| {}), "Blazing Trap");
    }

    /// A trap goes off for whoever comes near it: nobody else around, and no player who leaves us alone.
    #[test]
    fn traps_in_a_crowd() {
        let Some(b) = book(5, "BOW", OffHand::Empty, &["Blazing Trap"]) else { return };
        let with = |x: f32| {
            let (inv, none) = (HashMap::new(), |_: u16| None);
            let crowd = Crowd { target: at(4.0, 0.0), unpulled: vec![at(x, 0.0)], ..Crowd::default() };
            b.trap_choice(&Context { target_distance: Some(4.0), crowd: Some(&crowd), ..fight(&inv, &none, &[]) }).is_some()
        };
        assert!(!with(8.9) && with(9.1) && !with(-4.9) && with(-5.1), "2 m ahead, 5 m and 2 more around it");
        assert_eq!(name(&b, &[], |c| c.enemy_player = Some(8.0)), "nothing");
        assert_eq!(name(&b, &[], |c| c.enemy_player = Some(9.5)), "Blazing Trap");
    }
}
