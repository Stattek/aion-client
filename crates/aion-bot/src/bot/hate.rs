//! Taunts and their opposite, in a party (TODO 83): a tank takes monsters off the others, and those get rid
//! of what is on them while a tank is near. Which skill goes out is `SkillBook::choose`'s (`Context::take`,
//! `Context::shed`); which attacks go first at a tough foe is `hate_for`'s (`stance`).
//!
//! Server: damage counts ten times as hate (`AggroList.addDamage`), a taunt adds a fixed amount (14,873 for
//! the first Taunt), and a monster looks for whom it hates most before each of its attacks
//! (`SimpleAttackManager`): a taunt that was enough shows within one swing.
//!
//! Never without a party, and never at players or what belongs to them.

use std::time::{Duration, Instant};

use aion_client::combat::{Choice, Hate, HateFoe};
use aion_client::world::Npc;
use aion_proto::game::types::Position;
use tracing::debug;

use super::pulls::{role_of, Role};
use super::stance::TANK_NEAR;
use super::Bot;
use crate::coord::{BotName, COORD};

/// A monster farther off than this is nobody's to taunt (the single taunts reach 15 m).
const TAUNT_LOOKS: f32 = 20.0;
/// Below this HP (%) an ordinary monster is one to get rid of; a tough one always is.
const SHED_BELOW: u32 = 60;
/// A taunt shows within this, or it wasn't enough: until then no other goes to the same monster.
const TURNS_WITHIN: Duration = Duration::from_secs(3);
/// `AbnormalState`: PARALYZE, SLEEP, ROOT, FEAR. Out of the fight: a taunt would be wasted.
const OUT_OF_IT: u32 = 1 << 2 | 1 << 3 | 1 << 4 | 1 << 9;

/// A taunt or shed under way.
#[derive(Debug)]
pub(super) struct HateTry {
    foe: u32,
    npc: u32,
    taunt: bool,
    skill: String,
    /// Whom it was on.
    was_on: Option<u32>,
    at: Instant,
}

/// A monster on a member of our group.
#[derive(Debug, Clone, Copy)]
struct Loose {
    id: u32,
    distance: f32,
    tough: bool,
    /// Whom it is on: a healer, and with how much HP.
    healer: bool,
    hp_percent: u32,
}

/// The most urgent first: tough ones, then those on healers, then on whoever has the least HP.
fn by_urgency(mut loose: Vec<Loose>) -> Vec<Loose> {
    loose.sort_by(|a, b| (!a.tough, !a.healer, a.hp_percent).cmp(&(!b.tough, !b.healer, b.hp_percent)).then(a.distance.total_cmp(&b.distance)));
    loose
}

/// Whether we are the tank to take a monster at `foe`: the nearest, of equals the lowest object id.
fn is_ours(me: (u32, Position), tanks: &[(u32, Position)], foe: &Position) -> bool {
    let ours = (me.1.distance(foe), me.0);
    tanks.iter().all(|(id, at)| ours.0.total_cmp(&at.distance(foe)).then(ours.1.cmp(id)).is_le())
}

/// A living monster to change the hate of: not a player, nor anybody's spirit, servant or trap.
fn is_monster(n: &Npc) -> bool {
    !n.info.player && n.info.creator == 0 && n.info.is_attackable() && !n.dead && n.hp_percent > 0
}

impl Bot<'_> {
    pub(super) fn in_party(&self) -> bool {
        self.world.group.as_ref().is_some_and(|g| !g.members.is_empty())
    }

    fn member(&self, id: u32) -> bool {
        self.world.group.as_ref().is_some_and(|g| g.members.contains_key(&id))
    }

    fn just_tried(&self, foe: u32) -> bool {
        self.hate_tries.iter().any(|t| t.foe == foe && t.at.elapsed() < TURNS_WITHIN)
    }

    /// The monsters to taunt, if we are a tank in a party: our tough `target` while it isn't on us (or another
    /// tank), and what is on members who aren't tanks.
    pub(super) fn to_take(&self, target: Option<u32>) -> Vec<HateFoe> {
        if !self.in_party() || !self.is_tank(self.world.me) {
            return Vec::new();
        }
        let here = self.world.position;
        let me = (self.world.me, here);
        // (a player who tanks may have other plans: only our bots are left to it)
        let tanks: Vec<(u32, Position)> = self
            .world
            .friends
            .values()
            .filter(|f| !f.dead && self.member(f.object_id) && role_of(f.class_id) == Role::Tank && COORD.bot_index(&f.name).is_some())
            .map(|f| (f.object_id, f.position))
            .collect();
        let near = self.world.npcs.values().filter(|n| is_monster(n) && n.abnormals & OUT_OF_IT == 0 && !self.just_tried(n.info.object_id));
        let near = near.map(|n| (n.info.object_id, n.position_now())).filter(|(_, at)| at.distance(&here) <= TAUNT_LOOKS);
        let loose = near.filter_map(|(id, at)| {
            let (distance, on) = (at.distance(&here), self.foe_target(id));
            let wanted = target == Some(id) && self.hate_for(id) == Hate::Take && on != Some(self.world.me);
            let member = on.and_then(|on| self.world.group.as_ref()?.members.get(&on).filter(|m| m.info.hp > 0 && role_of(m.info.class_id as u32) != Role::Tank));
            if !wanted && !(member.is_some() && is_ours(me, &tanks, &at)) {
                return None;
            }
            // (on nobody we know of: it is only just starting, no need for the big one)
            Some(Loose {
                id,
                distance,
                tough: on.is_some() && self.tough_foe(id),
                healer: member.is_some_and(|m| role_of(m.info.class_id as u32) == Role::Healer),
                hp_percent: member.map_or(100, |m| m.hp_percent()),
            })
        });
        by_urgency(loose.collect()).into_iter().map(|l| HateFoe { id: l.id, distance: l.distance, burst: l.tough }).collect()
    }

    /// The monsters on us to get rid of, if we are in a party and no tank, with one of the party near them:
    /// tough ones, and the others when we are hurt. The nearest first.
    pub(super) fn to_shed(&self) -> Vec<HateFoe> {
        if !self.in_party() || self.is_tank(self.world.me) {
            return Vec::new();
        }
        let hurt = self.world.hp_percent() < SHED_BELOW;
        let here = self.world.position;
        let tank_near = |at: &Position| {
            self.world.friends.values().any(|f| !f.dead && self.member(f.object_id) && role_of(f.class_id) == Role::Tank && f.position.distance(at) <= TANK_NEAR)
        };
        let on_us = self.world.npcs.values().filter(|n| is_monster(n) && n.abnormals & OUT_OF_IT == 0 && self.foe_target(n.info.object_id) == Some(self.world.me));
        let mut out: Vec<(bool, HateFoe)> = on_us
            .filter(|n| !self.just_tried(n.info.object_id))
            .map(|n| (self.tough_foe(n.info.object_id), n.info.object_id, n.position_now()))
            .filter(|(tough, _, at)| (*tough || hurt) && tank_near(at))
            .map(|(tough, id, at)| (tough, HateFoe { id, distance: at.distance(&here), burst: tough }))
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.distance.total_cmp(&b.1.distance)));
        out.into_iter().map(|(_, f)| f).collect()
    }

    /// The nearest enemy player in sight, for what hits all around us.
    pub(super) fn enemy_player_near(&self) -> Option<f32> {
        let here = self.world.position;
        self.world.npcs.values().filter(|n| n.info.is_enemy_player() && !n.dead).map(|n| n.position_now().distance(&here)).reduce(f32::min)
    }

    /// A taunt or shed for `foe` goes out: whether it turns is for `hate_tick` to see.
    pub(super) fn note_hate_try(&mut self, choice: &Choice, foe: u32, taunt: bool) {
        let npc = self.world.npcs.get(&foe).map_or(0, |n| n.info.template_id);
        self.hate_tries.push(HateTry { foe, npc, taunt, skill: choice.name.clone(), was_on: self.foe_target(foe), at: Instant::now() });
    }

    /// Every step: what came of our taunts and sheds.
    pub(super) fn hate_tick(&mut self) {
        if self.hate_tries.is_empty() {
            return;
        }
        let me = self.world.me;
        let tries = std::mem::take(&mut self.hate_tries);
        for t in tries {
            let on = self.foe_target(t.foe);
            let turned = if t.taunt { on == Some(me) } else { on.is_some_and(|on| on != me) };
            let gone = self.world.npcs.get(&t.foe).is_none_or(|n| n.dead);
            if !turned && !gone && t.at.elapsed() < TURNS_WITHIN {
                self.hate_tries.push(t);
                continue;
            }
            let (foe, npc, skill, after_ms) = (t.foe, t.npc, t.skill.as_str(), t.at.elapsed().as_millis() as u64);
            let was_on = BotName(t.was_on.map_or("nobody", |id| self.name_of(id)));
            debug!(foe, npc, skill, %was_on, turned, gone, after_ms, "{}", if t.taunt { "taunt" } else { "shed" });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_proto::game::sm::NpcInfo;

    fn at(x: f32) -> Position {
        Position { x, y: 0.0, z: 0.0, heading: 0 }
    }

    #[test]
    fn whom_to_help_first() {
        let l = |id, tough, healer, hp_percent| Loose { id, distance: 5.0, tough, healer, hp_percent };
        let order: Vec<u32> = by_urgency(vec![l(1, false, false, 20), l(2, false, true, 90), l(3, false, true, 50), l(4, true, false, 100)]).iter().map(|l| l.id).collect();
        assert_eq!(order, [4, 3, 2, 1], "the tough one, healers by HP, the rest");
    }

    #[test]
    fn one_tank_takes_it() {
        assert!(is_ours((5, at(0.0)), &[], &at(10.0)));
        assert!(is_ours((5, at(4.0)), &[(3, at(0.0))], &at(10.0)), "nearer");
        assert!(!is_ours((5, at(0.0)), &[(3, at(4.0))], &at(10.0)));
        assert!(is_ours((3, at(0.0)), &[(5, at(0.0))], &at(10.0)) && !is_ours((5, at(0.0)), &[(3, at(0.0))], &at(10.0)), "the lower id");
    }

    /// Neither players nor their spirits.
    #[test]
    fn only_monsters() {
        let mut w = aion_client::World::new(1, 1, Position::default());
        let mut add = |object_id, player, creator, creature_type| {
            let info = NpcInfo { object_id, template_id: 9, creature_type, state: 0, position: at(3.0), hp_percent: 100, max_hp: 0, level: 50, player, creator, speed: 0.0, attack_speed: 0 };
            w.apply(&aion_proto::game::sm::ServerPacket::NpcInfo(info));
        };
        add(10, false, 0, 8);
        add(11, true, 0, 0);
        add(12, false, 99, 8);
        add(13, false, 0, 38);
        assert_eq!([10, 11, 12, 13].map(|id| is_monster(&w.npcs[&id])), [true, false, false, false]);
    }
}
