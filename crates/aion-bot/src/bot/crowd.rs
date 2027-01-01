//! A Spiritmaster's fears and area skills (TODO 80): who stands around the fight, and leaving a feared
//! monster alone that would bring others. What to cast is `SkillBook::choose`'s (`Context::crowd`).
//! Other classes know nothing of this, nor do fights with the fortress's own NPCs on a siege.

use std::time::{Duration, Instant};

use aion_client::crowd::{Crowd, Foe, DYING};
use aion_client::world::Npc;
use aion_client::World;
use aion_proto::game::types::Position;
use tracing::debug;

use super::{aggro, Bot, State, FIGHT_FRESH};

const SPIRITMASTER: u32 = 8;
/// `AbnormalState.FEAR`.
const FEARED: u32 = 1 << 9;
/// Who stands farther from us than this doesn't matter: 25 m to the target, 60 m of its way.
const LOOKS: f32 = 100.0;
/// No fear lasts longer (Fear Shriek: 18 s and up to 7 more): we missed its end.
const FEAR_MOST: Duration = Duration::from_secs(26);

/// Whether `n` is on us, someone in our group or one of our spirits.
fn on_ours(world: &World, n: &Npc) -> bool {
    let ours = |who: u32| who == world.me || world.group.as_ref().is_some_and(|g| g.members.contains_key(&who));
    // (we see that once per change only: one that is hurt is still at it)
    n.target.is_some_and(|(t, at)| {
        (n.hp_percent < 100 || at.elapsed() < aggro::TARGETED_FRESH) && (ours(t) || world.npcs.get(&t).is_some_and(|s| ours(s.info.creator)))
    })
}

/// The fight with `target` and who stands around it. `on_us`, `on_members`: who fights us, and the others.
fn look(world: &World, target: u32, held: &[u32], on_us: &dyn Fn(u32) -> bool, on_members: &dyn Fn(u32) -> bool) -> Option<Crowd> {
    let t = world.npcs.get(&target)?;
    let me = world.position;
    // (`on_us` knows who turned on us in the last 20 s and who hit us last: in a longer fight the others that
    // beat on us too)
    let on_us = |id: u32| on_us(id) || world.npcs.get(&id).is_some_and(|n| n.target.is_some_and(|(t, at)| t == world.me && at.elapsed() < aggro::TARGETED_FRESH));
    let monsters = || world.npcs.values().filter(|n| n.info.object_id != target && n.info.is_attackable() && !n.dead && n.hp_percent > 0);
    let mut foes: Vec<(bool, f32, Foe)> = monsters()
        .filter(|n| n.abnormals & FEARED == 0 && on_us(n.info.object_id) && !held.contains(&n.info.object_id))
        .map(|n| {
            let at = n.position_now();
            (on_members(n.info.object_id), at.distance(&me), Foe { id: n.info.object_id, at, dying: (n.hp_percent as u32) < DYING })
        })
        .collect();
    // those no member is busy with first, then the nearest
    foes.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let feared = t.abnormals & FEARED != 0;
    let pulled = |n: &Npc| on_ours(world, n) || on_us(n.info.object_id) || on_members(n.info.object_id);
    Some(Crowd {
        me,
        target: t.position_now(),
        player: t.info.player,
        feared,
        dying: (t.hp_percent as u32) < DYING,
        target_on_us: !feared && on_us(target),
        on_us: foes.into_iter().map(|(_, _, f)| f).collect(),
        // (not someone's spirit, trap or servant)
        unpulled: monsters().filter(|n| n.info.creator == 0 && !pulled(n)).map(|n| n.position_now()).filter(|p| p.distance(&me) <= LOOKS).collect(),
    })
}

impl Bot<'_> {
    /// Whether the rules here are for us, against `target`.
    fn minds_crowd(&self, target: &Npc) -> bool {
        self.class_now() == SPIRITMASTER && (target.info.player || !self.on_a_siege() || !self.siege_npc(target))
    }

    /// The fight with `target` and who stands around it; `None` when it is none of our business.
    pub(super) fn crowd_at(&self, target: u32) -> Option<Crowd> {
        self.world.npcs.get(&target).filter(|t| self.minds_crowd(t))?;
        let held = self.skills.as_ref().map(|b| b.held()).unwrap_or_default();
        look(&self.world, target, &held, &|id| self.fighting_us(id), &|id| self.member_fights(id))
    }

    /// Whether to leave `id` alone: feared, and going after it or hitting it would bring others. (`from`:
    /// we or our spirit.) Players are chased.
    pub(super) fn waits_out_fear(&self, id: u32, from: &Position) -> bool {
        let Some(n) = self.world.npcs.get(&id).filter(|n| n.abnormals & FEARED != 0 && !n.info.player) else { return false };
        let over = self.feared_since.is_some_and(|(t, at)| t == id && at.elapsed() >= FEAR_MOST);
        !over && self.minds_crowd(n) && self.crowd_at(id).is_some_and(|c| !c.may_chase(from))
    }

    /// Every step: since when the one we fight is feared.
    pub(super) fn note_fear(&mut self) {
        let target = match &self.state {
            State::Attacking { target, .. } | State::Moving { goal: super::Goal::Attack(target), .. } => Some(*target),
            _ => None,
        };
        let feared = target.filter(|t| self.world.npcs.get(t).is_some_and(|n| n.abnormals & FEARED != 0));
        if self.feared_since.map(|(t, _)| t) != feared {
            debug!(?feared, waits = feared.is_some_and(|t| self.waits_out_fear(t, &self.world.position)), "fear on the one we fight");
            self.feared_since = feared.map(|t| (t, Instant::now()));
        }
    }

    /// The monsters not to fight next while another is on us: those we hold, and the feared ones we leave.
    pub(super) fn out_of_it(&self) -> Vec<u32> {
        let mut out = self.skills.as_ref().map(|b| b.held()).unwrap_or_default();
        out.extend(self.world.npcs.values().filter(|n| n.abnormals & FEARED != 0).map(|n| n.info.object_id).filter(|id| self.waits_out_fear(*id, &self.world.position)));
        out
    }

    /// Another monster to fight while the target runs: one on us, else one the group fights.
    pub(super) fn meanwhile(&self, target: u32) -> Option<(u32, Position)> {
        let hit_by = self.world.attacked_by.filter(|(_, at)| at.elapsed() < FIGHT_FRESH).map(|(id, _)| id);
        let crowd = self.crowd_at(target)?;
        let free = || crowd.on_us.iter().filter(|f| !self.blacklisted(f.id));
        free().find(|f| Some(f.id) == hit_by).or_else(|| free().next()).map(|f| (f.id, f.at)).or_else(|| {
            let mut out = self.out_of_it();
            out.push(target);
            self.group_enemy_but(&out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_proto::game::sm::{NpcInfo, ServerPacket};

    /// Who is in the fight: what is on us, on someone of our group or on a spirit; the rest is unpulled.
    #[test]
    fn who_stands_around() {
        let mut w = World::new(1, 1, Position::default());
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        for (id, x, creator) in [(10, 10.0, 0), (11, 11.0, 0), (12, 12.0, 0), (13, 13.0, 0), (14, 5.0, 0), (20, 9.0, 1), (15, 200.0, 0)] {
            w.apply(&ServerPacket::NpcInfo(NpcInfo {
                object_id: id,
                template_id: 9,
                creature_type: 8,
                state: 0,
                position: at(x),
                hp_percent: 100,
                max_hp: 0,
                level: 50,
                player: false,
                creator,
                speed: 0.0,
                attack_speed: 0,
            }));
        }
        let unpulled = |w: &World, members: &[u32]| {
            let c = look(w, 10, &[], &|id| matches!(id, 10 | 14), &|id| members.contains(&id)).unwrap();
            assert_eq!((c.target_on_us, c.on_us.iter().map(|f| f.id).collect::<Vec<_>>()), (true, vec![14]));
            let mut x: Vec<i32> = c.unpulled.iter().map(|p| p.x as i32).collect();
            x.sort();
            x
        };
        assert_eq!(unpulled(&w, &[]), [11, 12, 13], "nor our spirit, nor who is far away");
        assert_eq!(unpulled(&w, &[12]), [11, 13], "a member's");
        w.npcs.get_mut(&11).unwrap().target = Some((20, Instant::now()));
        assert_eq!(unpulled(&w, &[12]), [13], "on our spirit");
        w.npcs.get_mut(&13).unwrap().target = Some((99, Instant::now()));
        assert_eq!(unpulled(&w, &[12]), [13], "on a stranger");
        w.npcs.get_mut(&13).unwrap().dead = true;
        assert!(unpulled(&w, &[12]).is_empty());
        // one that has beaten on us for long: not in `on_us`, but it still hits
        w.npcs.get_mut(&12).unwrap().target = Some((99, Instant::now()));
        w.apply(&ServerPacket::Attack { attacker: 12, target: 1, target_hp_percent: 90, attacker_hp_percent: 100, counter: 0 });
        let c = look(&w, 10, &[], &|_| false, &|_| false).unwrap();
        assert_eq!(c.on_us.iter().map(|f| f.id).collect::<Vec<_>>(), [12]);
        w.npcs.get_mut(&12).unwrap().dead = true;
        // feared or held: not one more on us
        w.npcs.get_mut(&14).unwrap().abnormals = FEARED;
        w.npcs.get_mut(&10).unwrap().abnormals = FEARED;
        let c = look(&w, 10, &[], &|id| matches!(id, 10 | 14), &|_| false).unwrap();
        assert!(c.feared && !c.target_on_us && c.on_us.is_empty() && !c.overwhelmed(10));
    }
}
