//! Skills at a place on the ground (`Kind::Ground`); those around us are in the skill book (`area_choice`).

use aion_client::combat::{Choice, Context, Kind, Mark, SkillBook};
use aion_client::movement::RUN_SPEED;
use aion_client::world::Npc;
use aion_proto::game::types::Position;

use super::Bot;

/// Where one in the fight is, and where its walk takes it. (The server doesn't tell a player's speed.)
pub(super) fn mark(n: &Npc) -> Mark {
    let speed = if n.info.speed > 0.0 { n.info.speed } else { RUN_SPEED };
    Mark { id: n.info.object_id, from: n.position_now(), to: n.destination.map(|to| (to, speed)) }
}

impl Bot<'_> {
    /// A skill at a place on the ground, or what goes with it.
    pub(super) fn hit_the_ground(&self, book: &SkillBook, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        let (id, _) = target?;
        if book.of_kind(Kind::Ground).next().is_none() {
            return None;
        }
        let marks: Vec<Mark> = ctx.scene.foes.iter().filter_map(|f| self.world.npcs.get(&f.id)).map(mark).collect();
        // whom we hold, and enemy players while we fight monsters
        let held = book.held();
        let left_alone = |n: &&Npc| held.contains(&n.info.object_id) || (!ctx.scene.pvp && n.info.is_enemy_player() && !n.dead);
        let keep_off: Vec<Position> = self.world.npcs.values().filter(left_alone).map(|n| n.position_now()).collect();
        book.ground_choice(ctx, &self.world.position, id, &marks, &keep_off)
    }

    pub(super) fn area_sent(&mut self, kind: Kind, choice: &Choice) {
        if kind != Kind::Around {
            return;
        }
        let target = self.world.target;
        let foes = self.foes_in_fight(target);
        if let Some(book) = self.skills.as_mut() {
            book.hold_around(choice, &foes, target);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use aion_proto::game::sm::NpcInfo;

    use super::*;

    #[test]
    fn where_it_walks() {
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let info = NpcInfo { object_id: 7, template_id: 9, creature_type: 8, state: 0, position: at(0.0), hp_percent: 100, max_hp: 0, level: 50, player: false, creator: 0, speed: 2.0, attack_speed: 0 };
        let mut n = Npc {
            info,
            position: at(0.0),
            destination: None,
            moved: Instant::now(),
            hp_percent: 100,
            dead: false,
            lootable: false,
            abnormals: 0,
            effects: Vec::new(),
            target: None,
            seen: Instant::now(),
        };
        assert!(mark(&n).stands());
        n.destination = Some(at(10.0));
        let m = mark(&n);
        assert!(!m.stands() && (m.after(Duration::from_secs(2)).x - 4.0).abs() < 0.2);
        n.info.speed = 0.0;
        assert_eq!(mark(&n).to.map(|(_, speed)| speed), Some(RUN_SPEED), "not told");
    }
}
