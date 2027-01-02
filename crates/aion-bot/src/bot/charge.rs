//! Charged skills (`Kind::Charged`): when to let one go that is being held. Which one to start, and for which step, is in the
//! skill book (`charge_choice`, `choose_charged_heal`).
//!
//! Live: `cast` with `kind=Some(Charged)`, then `let the charge go` with the step and why; the answer is the step's skill.

use std::time::{Duration, Instant};

use aion_client::combat::{hits, let_go, Choice, Context, Grip, LetGo, SkillBook, SkillTarget};
use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::debug;

use super::pulls::{role_of, Role};
use super::Bot;

/// A target with so little HP (percent) left gets what there is.
const TARGET_DYING: u32 = 10;
/// Whoever we heal, or could, below this HP percent can't wait for the last step.
const FRIEND_DYING: u32 = 35;
/// How far our heals reach.
const HEAL_REACH: f32 = 23.0;
/// Let go and no answer: once more after this long (the server says nothing when it was too early).
const AGAIN: Duration = Duration::from_millis(700);

#[derive(Debug, Default)]
pub(super) struct ChargePlan {
    /// The skill and its target, for those cast at one.
    at: Option<(u16, u32)>,
}

/// The target of an attack being charged.
#[derive(Debug, Clone, Copy)]
struct Aimed {
    hp: u32,
    distance: f32,
    /// How far the skill goes; `None`: it starts from us, wherever the target is.
    reach: Option<f32>,
}

/// What to make of it: `hit` since the charge began, `needed`: a member needs a heal of ours. `target` `None`: dead or gone.
fn grip(target: Option<Aimed>, hit: bool, needed: bool) -> Grip {
    let Some(t) = target else { return Grip { hit, hurry: false, gone: true } };
    Grip { hit, hurry: needed || t.hp <= TARGET_DYING || t.reach.is_some_and(|r| t.distance > r), gone: false }
}

impl Bot<'_> {
    /// A charged skill to start now.
    pub(super) fn charge_up(&self, book: &SkillBook, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        let me = self.world.position;
        let at = target.and_then(|(id, _)| self.world.npcs.get(&id)).map_or(me, |n| n.position_now());
        book.charge_choice(ctx, &|shape| {
            let foes: Vec<Position> = ctx.scene.foes.iter().filter_map(|f| self.world.npcs.get(&f.id)).map(|n| n.position_now()).collect();
            hits(me, at, foes, shape)
        })
    }

    pub(super) fn charge_sent(&mut self, choice: &Choice, target: Option<(u32, f32)>) {
        let at = match choice.target {
            SkillTarget::Enemy => target.map(|(id, _)| id),
            SkillTarget::Other(id) => Some(id),
            _ => None,
        };
        self.charge.at = at.map(|id| (choice.skill_id, id));
    }

    /// Every step, before we dodge: lets the charge go once it is at the step we want, or earlier when it has to be.
    pub(super) fn charge_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(c) = self.skills.as_ref().and_then(|b| b.charging()) else { return Ok(()) };
        if c.let_go.is_some_and(|t| t.elapsed() < AGAIN) {
            return Ok(());
        }
        let since = Instant::now().checked_sub(c.held);
        let hit = self.world.attacked_by.is_some_and(|(_, t)| since.is_some_and(|began| t > began));
        let on = self.charge.at.filter(|(skill, _)| *skill == c.skill.id).map(|(_, id)| id);
        let grip = match on {
            Some(id) => {
                let reach = (c.skill.first_target != "ME").then(|| c.skill.range.unwrap_or(self.attack_range()) + if c.skill.add_weapon_range { self.attack_range().max(1.0) } else { 0.0 });
                let target = self.world.npcs.get(&id).filter(|n| !n.dead && n.hp_percent > 0);
                let aimed = target.map(|n| Aimed { hp: n.hp_percent as u32, distance: n.position_now().distance(&self.world.position), reach });
                grip(aimed, hit, self.heal_waits())
            }
            // (a heal at whoever is selected, or something for us)
            None => {
                let friend = self.world.target.and_then(|id| self.world.friends.get(&id));
                let dying = friend.map_or(self.world.hp_percent(), |f| f.hp_percent) < FRIEND_DYING;
                Grip { hit: hit || (c.skill.heal_now > 0 && dying), hurry: false, gone: c.skill.heal_now > 0 && friend.is_some_and(|f| f.dead) }
            }
        };
        let held = c.held.as_millis() as u32;
        let Some(why) = let_go(c.charge, c.aim, held, c.speed, grip) else { return Ok(()) };
        let (skill, name, aim, speed, again) = (c.skill.id, c.skill.name.clone(), c.aim, c.speed, c.let_go.is_some());
        s.send(cm::use_charge_skill())?;
        let step = self.skills.as_mut().and_then(|b| b.charge_let_go(why == LetGo::Gone));
        debug!(skill, name, step, aim, held, speed, ?why, again, "let the charge go");
        Ok(())
    }

    /// We are a healer, and a member near is about to die.
    fn heal_waits(&self) -> bool {
        let w = &self.world;
        role_of(self.class_now()) == Role::Healer
            && w.group.as_ref().is_some_and(|g| {
                g.members.values().any(|m| m.online && m.info.hp > 0 && m.hp_percent() < FRIEND_DYING && w.is_here(&m.info) && m.info.position.distance(&w.position) <= HEAL_REACH)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cuts_a_charge_short() {
        let at = |hp, distance| Some(Aimed { hp, distance, reach: Some(20.0) });
        assert_eq!(grip(at(80, 15.0), false, false), Grip::default());
        assert!(grip(at(10, 15.0), false, false).hurry, "nearly dead");
        assert!(grip(at(80, 20.5), false, false).hurry, "on its way out of reach");
        assert!(!grip(Some(Aimed { hp: 80, distance: 20.5, reach: None }), false, false).hurry, "a cone from us");
        assert!(grip(at(80, 15.0), false, true).hurry, "a member needs a heal");
        assert!(grip(at(80, 15.0), true, false).hit);
        let gone = grip(None, false, true);
        assert!(gone.gone && !gone.hurry);
    }
}
