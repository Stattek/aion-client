//! Spiritmaster spirits (TODO 32). A spirit is the client's to drive: the server spawns it for the
//! summon skill (SM_SUMMON_PANEL) and then only checks what the client sends for it. It moves when
//! we send CM_SUMMON_MOVE, hits when we send CM_SUMMON_ATTACK (at most once per its attack speed,
//! `SummonController.attackTarget`: "the client keeps its summon attacking on its own"), and casts
//! a spirit command's skill when we answer SM_SUMMON_USESKILL with CM_SUMMON_CASTSPELL. Over 50 m
//! from us, or out of our sight, the server lets it go. Retail builders: address-map.md "Summons".
//!
//! Which spirit (the user's rule, 2026-11-28): Lava (Asmodians) or Tempest (Elyos) once learned
//! (level 50); else Wind where players of the other race fight us (`--pvp` on an Abyss or Balaurea
//! map), Fire in a group, Earth alone (it holds the monsters while we cast).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use aion_client::combat::{auto_attack_hit_ms, Choice};
use aion_client::movement::{Mover, RUN_SPEED};
use aion_client::{ClientError, Session};
use aion_data::Spirit;
use aion_proto::game::cm::{self, summon_mode};
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::{Bot, Goal, State, FIGHT_FRESH};
use crate::stats::Stats;

/// The spirit follows once it is farther than this from us…
const FOLLOW_GAP: f32 = 4.0;
/// …to this far behind us.
const FOLLOW_BEHIND: f32 = 2.0;
/// A summon that didn't come out (refused, interrupted) is tried again after this long.
const SUMMON_RETRY: Duration = Duration::from_secs(60);
/// How long a sent summon waits for SM_SUMMON_PANEL before it counts as failed (4.5 s cast).
const SUMMON_WAIT: Duration = Duration::from_secs(9);
/// A spirit command not carried out by then is dropped (the target moved on, died).
const ORDER_TTL: Duration = Duration::from_secs(6);
/// A new walk for the spirit at most this often.
const REPATH_EVERY: Duration = Duration::from_millis(800);
/// A wrong spirit is let go (to summon the wanted one) only after it has been out this long.
const SWITCH_AFTER: Duration = Duration::from_secs(20);
/// Order skills' range when the data has none.
const ORDER_RANGE: f32 = 15.0;

#[derive(Debug, Default)]
pub(super) struct SummonPlan {
    /// The spirit's walk, when it is walking.
    mover: Option<Mover>,
    /// Where the spirit is, as we last moved it (or as the server showed it).
    pos: Option<Position>,
    /// What it attacks (the target of our last CM_SUMMON_COMMAND ATTACK).
    target: Option<u32>,
    next_attack: Option<Instant>,
    attack_no: u8,
    /// Skills spirit commands queued (SM_SUMMON_USESKILL): skill, level, target, when.
    orders: VecDeque<(u16, u8, u32, Instant)>,
    /// When we sent the summon skill (waiting for SM_SUMMON_PANEL).
    summon_sent: Option<Instant>,
    /// When a summon last failed.
    failed_at: Option<Instant>,
    /// When we let a wrong spirit go.
    releasing: Option<Instant>,
    /// When the current spirit came out.
    up_since: Option<Instant>,
    last_path: Option<Instant>,
}

/// The spirit to summon from those `known`, by the user's rule: Lava or Tempest when learned;
/// else Wind in PvP, Fire in a group, Earth alone; else the first learned of Fire, Earth, Wind,
/// Water (Fire comes first, at level 10).
pub(super) fn pick_spirit(known: &[Spirit], pvp: bool, group: bool) -> Option<Spirit> {
    if let Some(s) = known.iter().copied().find(|s| matches!(s, Spirit::Magma | Spirit::Tempest)) {
        return Some(s);
    }
    let want = if pvp {
        Spirit::Wind
    } else if group {
        Spirit::Fire
    } else {
        Spirit::Earth
    };
    [want, Spirit::Fire, Spirit::Earth, Spirit::Wind, Spirit::Water].into_iter().find(|s| known.contains(s))
}

impl Bot<'_> {
    /// The game data (not through the brain: it is taken out while a quest task runs).
    fn spirit_data(&self) -> Option<&aion_data::GameData> {
        self.travel.as_ref().map(|t| &*t.data)
    }

    /// The spirit we want out now, if we can summon any.
    fn spirit_wanted(&self) -> Option<Spirit> {
        let book = self.skills.as_ref()?;
        // (the Lava and Tempest Spirit take divine power, which attacks spend too: wanted once they can come, or while
        // they are out. Until 2027-01-02 the other one was let go for them, and none came)
        let now = book.spirits_now(self.world.dp);
        let out = self.spirit_out();
        let known: Vec<Spirit> = book.spirits().into_iter().filter(|s| !matches!(s, Spirit::Magma | Spirit::Tempest) || out == Some(*s) || now.contains(s)).collect();
        if known.is_empty() {
            return None;
        }
        let map = self.world.world_id;
        let pvp_map = self.spirit_data().and_then(|d| d.travel.maps.get(&map)).is_some_and(|m| matches!(m.world_type.as_str(), "ABYSS" | "BALAUREA"));
        pick_spirit(&known, self.pvp.enabled && pvp_map, self.world.group.is_some())
    }

    /// Which spirit is out.
    fn spirit_out(&self) -> Option<Spirit> {
        let own = self.world.summon?;
        let npc = if own.npc_id != 0 { own.npc_id } else { self.world.npcs.get(&own.object_id)?.info.template_id };
        self.spirit_data()?.skills.spirit_of_npc(npc)
    }

    /// Out of fights (`choose_turn`): summons the wanted spirit when none is out, or lets a wrong
    /// one go first. Returns true when it acted (the turn is spent).
    pub(super) fn summon_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(want) = self.spirit_wanted() else { return Ok(false) };
        let now = Instant::now();
        if self.summons.summon_sent.is_some_and(|t| t.elapsed() < SUMMON_WAIT) || self.summons.releasing.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return Ok(false);
        }
        if let Some(sent) = self.summons.summon_sent.take() {
            // sent, no spirit came out
            debug!(waited_ms = sent.elapsed().as_millis() as u64, "the summon brought no spirit out");
            self.summons.failed_at = Some(now);
        }
        if self.world.summon.is_some() {
            let out = self.spirit_out();
            // (stuck behind something: our heals don't get to it, nor does it come)
            if self.skills.as_ref().is_some_and(|b| b.spirit_out_of_reach()) {
                info!(out = ?out, at = ?self.summons.pos, me = ?self.world.position, "the spirit is out of reach: letting it go");
                s.send(cm::summon_command(summon_mode::RELEASE, 0))?;
                self.summons.releasing = Some(now);
                return Ok(true);
            }
            if out.is_none_or(|o| o == want) || self.summons.up_since.is_some_and(|t| t.elapsed() < SWITCH_AFTER) {
                return Ok(false);
            }
            info!(out = ?out, want = ?want, "the wrong spirit is out: letting it go");
            s.send(cm::summon_command(summon_mode::RELEASE, 0))?;
            self.summons.releasing = Some(now);
            return Ok(true);
        }
        if self.summons.failed_at.is_some_and(|t| t.elapsed() < SUMMON_RETRY) {
            return Ok(false);
        }
        let (mp, dp) = (self.world.stats.mp, self.world.dp);
        let Some(choice) = self.skills.as_ref().and_then(|b| b.summon_choice(want, mp, dp)) else { return Ok(false) };
        self.send_summon(s, want, &choice)?;
        // (it is a 4.5 s cast: standing still until it is through)
        self.state = State::Idle { until: now + Duration::from_millis(choice.cast_ms as u64 + 800) };
        Ok(true)
    }

    fn send_summon(&mut self, s: &Session, want: Spirit, choice: &Choice) -> Result<(), ClientError> {
        info!(spirit = ?want, skill = choice.skill_id, name = choice.name, cast = choice.cast_ms, "summoning a spirit");
        self.stand_up(s)?;
        s.send(cm::cast_spell(choice.skill_id, choice.level, self.world.me, 0))?;
        if let Some(book) = self.skills.as_mut() {
            book.on_sent(choice);
        }
        self.summons.summon_sent = Some(Instant::now());
        Ok(())
    }

    /// The spirit to summon in the middle of a fight, when ours died: only with Summoning Alacrity, which
    /// leaves no cast time (4.5 s otherwise, and every blow may end it).
    pub(super) fn summon_for_fight(&self) -> Option<(Spirit, Choice)> {
        if self.world.summon.is_some() || self.summons.summon_sent.is_some_and(|t| t.elapsed() < SUMMON_WAIT) {
            return None;
        }
        let want = self.spirit_wanted()?;
        let choice = self.skills.as_ref()?.summon_choice(want, self.world.stats.mp, self.world.dp)?;
        Some((want, Choice { cast_ms: 0, ..choice }))
    }

    /// Every step: that summon, once Summoning Alacrity (`spirit_order`) is on us.
    pub(super) fn summon_in_fight(&mut self, s: &Session) -> Result<(), ClientError> {
        let hurried = || self.skills.as_ref().is_some_and(|b| b.alacrity_on(self.world.effects.iter().map(|e| e.skill)));
        if self.world.summon.is_some() || !matches!(self.state, State::Attacking { .. }) || !hurried() {
            return Ok(());
        }
        match self.summon_for_fight() {
            Some((want, choice)) => self.send_summon(s, want, &choice),
            None => Ok(()),
        }
    }

    /// Where our spirit is.
    pub(super) fn spirit_at(&self) -> Option<Position> {
        let id = self.world.summon?.object_id;
        self.summons.pos.or_else(|| self.world.npcs.get(&id).map(|n| n.position))
    }

    /// Whether the spirit has an order it hasn't carried out.
    pub(super) fn orders_waiting(&self) -> bool {
        self.summons.orders.iter().any(|o| o.3.elapsed() < ORDER_TTL)
    }

    /// The spirit for the live view: "Earth 85 % HP, attacking 1234 (2 orders queued)".
    pub(super) fn spirit_view(&self) -> Option<String> {
        let own = self.world.summon?;
        let what = match (self.summons.target, self.summons.mover.is_some()) {
            (Some(t), _) => format!("attacking {t}"),
            (None, true) => "following".to_string(),
            (None, false) => "by us".to_string(),
        };
        let orders = match self.summons.orders.len() {
            0 => String::new(),
            n => format!(" ({n} orders queued)"),
        };
        Some(format!("{} {} % HP, {what}{orders}", self.spirit_out().map_or("spirit".to_string(), |s| format!("{s:?}")), own.hp_percent()))
    }

    pub(super) fn on_summon_up(&mut self, object_id: u32) {
        let spirit = self.spirit_out();
        info!(object_id, spirit = ?spirit, "summoned a spirit");
        Stats::inc(&self.stats.summons);
        self.summons = SummonPlan { up_since: Some(Instant::now()), pos: self.world.npcs.get(&object_id).map(|n| n.position), ..Default::default() };
        if let Some(book) = self.skills.as_mut() {
            book.spirit_summoned();
        }
    }

    pub(super) fn on_summon_gone(&mut self, object_id: u32) {
        info!(object_id, "spirit gone");
        let failed_at = self.summons.failed_at;
        self.summons = SummonPlan { failed_at, ..Default::default() };
    }

    pub(super) fn on_summon_order(&mut self, skill: u16, level: u8, target: u32) {
        debug!(skill, level, target, "spirit order");
        self.summons.orders.push_back((skill, level, target, Instant::now()));
    }

    /// What we fight now, for the spirit to attack.
    fn fight_target(&self) -> Option<u32> {
        let t = match &self.state {
            State::Attacking { target, .. } => Some(*target),
            State::Moving { goal: Goal::Attack(t), .. } => Some(*t),
            _ => self.world.attacked_by.filter(|(_, at)| at.elapsed() < FIGHT_FRESH).map(|(id, _)| id),
        }?;
        self.world.npcs.get(&t).filter(|n| !n.dead && n.hp_percent > 0).map(|_| t)
    }

    /// Every step: moves the spirit (after us, or to our target), sends its attacks and carries
    /// out spirit commands.
    pub(super) fn summon_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(own) = self.world.summon else { return Ok(()) };
        if matches!(self.state, State::Dead { .. }) {
            return Ok(());
        }
        let id = own.object_id;
        let now = Instant::now();
        // where it is: our walk, else what the server showed
        if let Some(m) = self.summons.mover.as_mut() {
            let (packet, finished) = m.tick();
            self.summons.pos = Some(m.position());
            if let Some(p) = packet {
                s.send(p)?;
            }
            if finished {
                self.summons.pos = Some(m.destination());
                self.summons.mover = None;
            }
        }
        let Some(pos) = self.summons.pos.or_else(|| self.world.npcs.get(&id).map(|n| n.position)) else { return Ok(()) };
        self.summons.pos = Some(pos);
        let info = self.world.npcs.get(&id).map(|n| n.info.clone());
        let speed = info.as_ref().map(|i| i.speed).filter(|v| (1.0..=20.0).contains(v)).unwrap_or(RUN_SPEED);
        let attack_ms = info.as_ref().map(|i| i.attack_speed).filter(|v| *v >= 500).unwrap_or(2000);
        let reach = self.spirit_data().and_then(|d| d.quests.npc(own.npc_id)).map(|t| t.attack_range as f32).filter(|r| *r > 0.0).unwrap_or(2.0);

        // spirit commands: the skill once in its range
        self.summons.orders.retain(|o| o.3.elapsed() < ORDER_TTL);
        if let Some(&(skill, level, target, _)) = self.summons.orders.front() {
            // (at itself, at a monster, or at us or a member: what guards or shields us)
            let at = if target == id { Some(pos) } else { self.world.position_of(target) };
            let range = self.spirit_data().and_then(|d| d.skills.get(skill)).and_then(|t| t.range).unwrap_or(ORDER_RANGE);
            if let Some(at) = at {
                if at.distance(&pos) <= range + 1.0 {
                    let hit_s = self.spirit_data().and_then(|d| d.skills.get(skill)).map_or(0.0, |t| t.cast_ms as f32 / 1000.0);
                    debug!(skill, target, "spirit casts its order");
                    s.send(cm::summon_cast_spell(id, skill, level, target, hit_s))?;
                    Stats::inc(&self.stats.spirit_orders);
                    self.summons.orders.pop_front();
                }
            }
        }

        // (not after a feared one that runs to others)
        match self.fight_target().filter(|t| !self.waits_out_fear(*t, &pos)) {
            Some(t) => {
                if self.summons.target != Some(t) {
                    s.send(cm::summon_command(summon_mode::ATTACK, t))?;
                    self.summons.target = Some(t);
                    self.summons.next_attack = None;
                }
                let Some(tp) = self.world.npcs.get(&t).map(|n| n.position) else { return Ok(()) };
                let d = pos.distance(&tp);
                if d > reach + 0.5 {
                    let stale = self.summons.mover.as_ref().is_none_or(|m| m.destination().distance(&tp) > reach + 1.0);
                    if stale {
                        self.walk_spirit(s, id, pos, tp, reach * 0.8, speed)?;
                    }
                } else {
                    if let Some(m) = self.summons.mover.take() {
                        let (p, packet) = m.stop_here();
                        self.summons.pos = Some(p);
                        s.send(packet)?;
                    }
                    if self.summons.next_attack.is_none_or(|at| now >= at) {
                        self.summons.attack_no = self.summons.attack_no.wrapping_add(1);
                        s.send(cm::summon_attack(id, t, self.summons.attack_no, auto_attack_hit_ms(attack_ms)))?;
                        self.summons.next_attack = Some(now + Duration::from_millis(attack_ms as u64 + 50));
                    }
                }
            }
            None => {
                self.summons.target = None;
                let me = self.world.position;
                if pos.distance(&me) > FOLLOW_GAP {
                    let stale = self.summons.mover.as_ref().is_none_or(|m| m.destination().distance(&me) > FOLLOW_GAP);
                    if stale {
                        self.walk_spirit(s, id, pos, me, FOLLOW_BEHIND, speed)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Starts the spirit walking from `from` to `stop_short` metres before `to` (along the
    /// navmesh when there is a path, else straight).
    fn walk_spirit(&mut self, s: &Session, id: u32, from: Position, to: Position, stop_short: f32, speed: f32) -> Result<(), ClientError> {
        if self.summons.last_path.is_some_and(|t| t.elapsed() < REPATH_EVERY) {
            return Ok(());
        }
        self.summons.last_path = Some(Instant::now());
        let goal = aion_client::movement::approach_point(&from, &to, stop_short);
        let nav = self.nav_map();
        let corners: Vec<Position> = nav
            .as_ref()
            .and_then(|n| n.find_path([from.x, from.y, from.z], [goal.x, goal.y, goal.z]))
            .map(|c| c.into_iter().map(|[x, y, z]| Position { x, y, z, heading: 0 }).collect())
            .filter(|c: &Vec<Position>| !c.is_empty())
            .unwrap_or_else(|| vec![goal]);
        let (mover, packet) = match nav {
            Some(n) => Mover::start_summon(id, from, &corners, speed, |x, y, z| n.ground_z(x, y, z)),
            None => Mover::start_summon(id, from, &corners, speed, |_, _, _| None),
        };
        s.send(packet)?;
        self.summons.mover = Some(mover);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user's rule: Lava/Tempest once learned; Wind in PvP, Fire in a group, Earth alone; what
    /// is learned otherwise (Fire first: level 10).
    #[test]
    fn which_spirit() {
        use Spirit::*;
        let all = [Earth, Fire, Water, Wind];
        assert_eq!(pick_spirit(&all, false, false), Some(Earth));
        assert_eq!(pick_spirit(&all, false, true), Some(Fire));
        assert_eq!(pick_spirit(&all, true, true), Some(Wind));
        assert_eq!(pick_spirit(&[Earth, Fire, Water, Wind, Magma], true, false), Some(Magma));
        assert_eq!(pick_spirit(&[Earth, Tempest], false, false), Some(Tempest));
        // level 10-15: only Fire (and Wind from 13)
        assert_eq!(pick_spirit(&[Fire], false, false), Some(Fire));
        assert_eq!(pick_spirit(&[Fire, Wind], false, false), Some(Fire));
        assert_eq!(pick_spirit(&[Wind], false, true), Some(Wind));
        assert_eq!(pick_spirit(&[], false, false), None);
    }
}
