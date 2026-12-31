//! A Chanter's mantras: which three are on, by what we do.
//!
//! Two stay on whatever happens (Invincibility and Shield), the third goes by the situation: Celerity
//! to walk, to flee and against players, Hit against monsters (Revival until it is learned), Revival
//! to rest, Wind to fly. With three or fewer learned all of them are on.
//!
//! Two Chanters of a group near each other: the first (the lower object id) keeps to that, the second
//! has Revival instead of the third, so that the group gets four different ones, as many as a player
//! holds (`EffectController`: a fifth ends the oldest). Each does so only while it sees the other's.
//!
//! Server: at most 3 of ours are on, one more ends the oldest, which may be one we want. So a swap is
//! two steps: the least wanted one off, and once the server has said so (`World::toggles`), the wanted
//! one on. Casting one that is on is logged as cheating (`AuraEffect.applyEffect`). They cost nothing
//! and are instant, so a walk goes on (`Skill.useSkill`: `endCast` at once); not while sitting
//! (`Creature.canAttack`) or gliding (`PlayerRestrictions.canUseSkill`), flying is fine. That's why
//! Revival for a rest goes on just before we sit down. They share one cooldown, which only Wind has
//! (10 s): nothing is turned off while the wanted one can't be cast. Wind and Celerity share an effect id
//! (112141) and end each other (`EffectController.searchConflict`): never both.

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_data::skills::cant_act;
use aion_data::Mantra;
use aion_proto::game::cm;
use tracing::{debug, info};

use super::{Bot, Goal, State, ATTACKED_FRESH};
use crate::coord::BotName;
use crate::stats::Stats;

/// `quests::class_name`'s order.
const CHANTER: u32 = 11;
/// This many of ours are on at once.
const MOST: usize = 3;
/// Walking up to a monster: the swap for the fight goes out this far before it (m).
const SWAP_AT: f32 = 15.0;
/// The next monster this near: no swap for the walk there.
const NEXT_NEAR: f32 = 20.0;
/// No fight for this long: back to the walk's.
const CALM_AFTER: Duration = Duration::from_secs(5);
/// A fight going on for this long is left as it is, but for a free slot.
const FIGHT_SETTLED: Duration = Duration::from_secs(4);
/// In a fight one after the other, this far apart: each takes the time of a skill.
const FIGHT_GAP: Duration = Duration::from_secs(3);
/// Out of a fight nothing is turned off sooner than this after the last time.
const CALM_GAP: Duration = Duration::from_secs(8);
/// A player's hit counts this long as a fight with them.
const PLAYER_HIT: Duration = Duration::from_secs(5);
/// Flights with less than this ahead (m) aren't worth Wind (and its 10 s cooldown).
const FLIGHT_WORTH: f32 = 60.0;
/// The server's answer to turning one off, and to a cast.
const OFF_ANSWER: Duration = Duration::from_secs(1);
const CAST_ANSWER: Duration = Duration::from_secs(2);
/// A refusal comes this soon after the cast.
const REFUSED_WITHIN: Duration = Duration::from_millis(1500);
/// After a failure we try again this much later, twice as long each time, up to `RETRY_MOST`.
const RETRY: Duration = Duration::from_secs(2);
const RETRY_MOST: Duration = Duration::from_secs(5 * 60);
/// Just arrived on a map: not yet.
const ARRIVED: Duration = Duration::from_secs(2);
/// Sitting down waits for Revival this long at most.
const REST_HOLD: Duration = Duration::from_secs(3);
/// Someone this low (%) in a fight: the heals go first.
const HEAL_FIRST: u32 = 40;
/// The auras reach this far (`<aura distance="25" distance_z="10">`); a Chanter counts as near from a bit
/// closer on, or one at the edge would come and go.
const AURA_REACH: f32 = 25.0;
const AURA_HEIGHT: f32 = 10.0;
const NEAR_FROM: f32 = 21.0;
/// Another role with another Chanter only once it has held this long.
const ROLE_HOLDS: Duration = Duration::from_secs(5);
const ROLE_EVERY: Duration = Duration::from_secs(1);
/// `AbnormalState.SILENCE`: no magical skills, which they are.
const SILENCE: u64 = 1 << 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Situation {
    /// Walking, idle.
    #[default]
    Travel,
    Flee,
    FightPlayer,
    FightMonster,
    Rest,
    Fly,
}

impl Situation {
    fn fight(self) -> bool {
        matches!(self, Self::FightPlayer | Self::FightMonster)
    }

    fn calm(self) -> bool {
        matches!(self, Self::Travel | Self::Rest | Self::Fly)
    }
}

/// Our part with another Chanter of the group near us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Role {
    #[default]
    Alone,
    /// The third by the situation; the other one has Revival.
    First,
    /// Revival as the third; the other one goes by the situation.
    Second,
}

/// What we see of our situation.
#[derive(Debug, Clone, Copy, Default)]
struct Signs {
    fleeing: bool,
    /// Our target is an enemy player, or one hit us lately.
    player: bool,
    /// At a monster, or hit by one.
    fighting: bool,
    /// Walking up to a monster this far away.
    engaging: Option<f32>,
    flying: bool,
    /// What is left of the flight (m).
    air_left: f32,
    resting: bool,
}

impl Signs {
    fn fight(&self) -> bool {
        self.player || self.fighting || self.engaging.is_some_and(|d| d <= SWAP_AT)
    }
}

/// The situation after `was`, with no sign of a fight for `quiet`.
fn judge(was: Situation, s: &Signs, quiet: Duration) -> Situation {
    if s.fleeing {
        Situation::Flee
    } else if s.player {
        Situation::FightPlayer
    } else if s.fight() {
        Situation::FightMonster
    } else if was != Situation::Flee && s.engaging.is_some_and(|d| d <= NEXT_NEAR) {
        was
    } else if s.flying && (was == Situation::Fly || s.air_left >= FLIGHT_WORTH) {
        Situation::Fly
    } else if s.resting {
        Situation::Rest
    } else if was.fight() && quiet < CALM_AFTER {
        was
    } else {
        Situation::Travel
    }
}

/// The mantras to have on, of those `learned`, the most important first.
fn wanted(learned: &[Mantra], situation: Situation, role: Role) -> Vec<Mantra> {
    use Mantra::*;
    // (fleeing we may soon be on our own)
    let alone = situation == Situation::Flee || (role == Role::Second && !learned.contains(&Revival));
    let order: &[Mantra] = match (if alone { Role::Alone } else { role }, situation) {
        (Role::Second, Situation::FightPlayer) => &[Celerity, Shield, Revival],
        (Role::Second, _) => &[Invincibility, Shield, Revival],
        (Role::First, Situation::FightMonster) => &[Invincibility, Shield, Hit, Celerity, Revival],
        (Role::Alone, Situation::FightMonster) => &[Invincibility, Shield, Hit, Revival, Celerity],
        (Role::Alone, Situation::Rest) => &[Revival, Invincibility, Shield, Celerity, Hit],
        (_, Situation::Fly) if learned.contains(&Wind) => &[Wind, Invincibility, Shield, Revival, Hit],
        _ => &[Celerity, Invincibility, Shield, Revival, Hit],
    };
    order.iter().copied().filter(|m| learned.contains(m)).take(MOST).collect()
}

/// Whether one that isn't wanted goes off though there is room: as the second of two it would be the
/// fifth on the group.
fn one_too_many(m: Mantra, situation: Situation, role: Role, learned: &[Mantra]) -> bool {
    role == Role::Second && situation.calm() && learned.contains(&Mantra::Revival) && matches!(m, Mantra::Celerity | Mantra::Hit | Mantra::Wind)
}

/// The one of those on that we miss least, if any isn't wanted.
fn least_wanted(on: &[(u16, Mantra)], wanted: &[Mantra]) -> Option<(u16, Mantra)> {
    use Mantra::*;
    let unwanted = |m: Mantra| on.iter().copied().find(|(_, o)| *o == m && !wanted.contains(o));
    [Wind, Hit, Celerity, Revival, Shield, Invincibility].into_iter().find_map(unwanted)
}

/// The one the server ends when `m` goes on.
fn rival(m: Mantra) -> Option<Mantra> {
    match m {
        Mantra::Wind => Some(Mantra::Celerity),
        Mantra::Celerity => Some(Mantra::Wind),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Turn this one off, to make room for `then`.
    Off { id: u16, mantra: Mantra, then: Option<Mantra> },
    Cast(Mantra),
}

/// The next step towards the wanted set. `on`: ours that are on, `best`: the highest rank of each learned.
fn next_change(on: &[(u16, Mantra)], best: &[(u16, Mantra)], situation: Situation, role: Role) -> Option<Change> {
    let learned: Vec<Mantra> = best.iter().map(|(_, m)| *m).collect();
    let wanted = wanted(&learned, situation, role);
    if let Some(missing) = wanted.iter().copied().find(|m| !on.iter().any(|(_, o)| o == m)) {
        if let Some(&(id, mantra)) = on.iter().find(|(_, m)| rival(missing) == Some(*m)) {
            return Some(Change::Off { id, mantra, then: Some(missing) });
        }
        if on.len() < MOST {
            return Some(Change::Cast(missing));
        }
        return least_wanted(on, &wanted).map(|(id, mantra)| Change::Off { id, mantra, then: Some(missing) });
    }
    if !situation.calm() {
        return None;
    }
    if let Some(&(id, mantra)) = on.iter().find(|(_, m)| !wanted.contains(m) && one_too_many(*m, situation, role, &learned)) {
        return Some(Change::Off { id, mantra, then: None });
    }
    // an old rank of one we have learned better since
    let outdated = |id: u16, m: Mantra| wanted.contains(&m) && best.iter().any(|(b, o)| *o == m && *b != id);
    on.iter().find(|(id, m)| outdated(*id, *m)).map(|&(id, mantra)| Change::Off { id, mantra, then: Some(mantra) })
}

/// Whether now is the time for it. `lasting`: how long the situation has; `off`, `cast`: how long ago we
/// last turned one off and cast one.
fn in_time(change: &Change, situation: Situation, lasting: Duration, off: Option<Duration>, cast: Option<Duration>) -> bool {
    match (situation, change) {
        (Situation::Flee, _) => true,
        (Situation::FightMonster, Change::Off { .. }) if lasting >= FIGHT_SETTLED => false,
        (Situation::FightMonster | Situation::FightPlayer, _) => cast.is_none_or(|t| t >= FIGHT_GAP),
        (_, Change::Off { .. }) => off.is_none_or(|t| t >= CALM_GAP),
        (_, Change::Cast(_)) => true,
    }
}

/// Our part next to Chanter `other`, by what we see of its mantras: one of those that go by the
/// situation, and Revival.
fn role_with(me: u32, other: u32, its_third: bool, its_revival: bool) -> Role {
    if me > other && its_third {
        Role::Second
    } else if me < other && its_revival {
        Role::First
    } else {
        Role::Alone
    }
}

fn retry_wait(failures: u32) -> Duration {
    (RETRY * 2u32.pow(failures.saturating_sub(1).min(10))).min(RETRY_MOST)
}

#[derive(Debug, Clone, Copy)]
enum Sent {
    Off(u16),
    Cast(Mantra),
}

#[derive(Debug, Default)]
pub(super) struct MantraPlan {
    situation: Situation,
    /// Since when it is that.
    since: Option<Instant>,
    /// The last sign of a fight.
    fought: Option<Instant>,
    role: Role,
    /// The role we may be about to take, and since when.
    turning: Option<(Role, Instant)>,
    role_looked: Option<Instant>,
    /// What the server hasn't answered yet.
    pending: Option<(Sent, Instant)>,
    failures: u32,
    retry_at: Option<Instant>,
    /// When we last turned one off, and cast one.
    off_at: Option<Instant>,
    cast_at: Option<Instant>,
    /// Turned off for the next one (for the log).
    dropped: Option<Mantra>,
}

impl MantraPlan {
    fn see(&mut self, signs: &Signs, now: Instant) {
        if signs.fight() {
            self.fought = Some(now);
        }
        let quiet = self.fought.map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let next = judge(self.situation, signs, quiet);
        if next != self.situation || self.since.is_none() {
            self.situation = next;
            self.since = Some(now);
        }
    }

    fn lasting(&self, now: Instant) -> Duration {
        self.since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t))
    }

    /// True while we wait for the server's answer to the last step.
    fn waits(&mut self, on: &[(u16, Mantra)], now: Instant) -> bool {
        let Some((sent, at)) = self.pending else { return false };
        let (done, limit) = match sent {
            Sent::Off(id) => (!on.iter().any(|(o, _)| *o == id), OFF_ANSWER),
            Sent::Cast(m) => (on.iter().any(|(_, o)| *o == m), CAST_ANSWER),
        };
        if done {
            self.pending = None;
            self.failures = 0;
            return false;
        }
        if now.saturating_duration_since(at) < limit {
            return true;
        }
        self.failed(now);
        false
    }

    /// Whether the server still has to answer our last step.
    pub(super) fn changing(&self) -> bool {
        self.pending.is_some()
    }

    fn failed(&mut self, now: Instant) {
        self.pending = None;
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + retry_wait(self.failures));
    }

    /// What to do now, if anything. Call `waits` first.
    fn next(&self, on: &[(u16, Mantra)], best: &[(u16, Mantra)], now: Instant) -> Option<Change> {
        if self.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        let ago = |t: Option<Instant>| t.map(|t| now.saturating_duration_since(t));
        next_change(on, best, self.situation, self.role).filter(|c| in_time(c, self.situation, self.lasting(now), ago(self.off_at), ago(self.cast_at)))
    }

    fn sent(&mut self, change: &Change, now: Instant) {
        match *change {
            Change::Off { id, mantra, .. } => {
                self.pending = Some((Sent::Off(id), now));
                self.off_at = Some(now);
                self.dropped = Some(mantra);
            }
            Change::Cast(m) => {
                self.pending = Some((Sent::Cast(m), now));
                self.cast_at = Some(now);
                self.dropped = None;
            }
        }
    }

    /// `role` fits now: true when it has for long enough, and is ours from now on.
    fn turn(&mut self, role: Role, now: Instant) -> bool {
        if role == self.role {
            self.turning = None;
            return false;
        }
        match self.turning {
            Some((r, since)) if r == role => {
                if now.saturating_duration_since(since) < ROLE_HOLDS {
                    return false;
                }
                self.role = role;
                self.turning = None;
                true
            }
            _ => {
                self.turning = Some((role, now));
                false
            }
        }
    }

    /// Dead: they are all off, and nothing will answer.
    fn died(&mut self) {
        *self = Self { role: self.role, ..Self::default() };
    }
}

impl Bot<'_> {
    /// Whether that skill is a mantra: its cast says nothing about the enemy we fight.
    pub(super) fn is_mantra(&self, skill: u16) -> bool {
        self.travel.as_ref().and_then(|t| t.data.skills.get(skill)).is_some_and(|t| t.mantra.is_some())
    }

    /// The server refused our last cast: whether that was a mantra.
    pub(super) fn mantra_refused(&mut self) -> bool {
        let now = Instant::now();
        let Some((Sent::Cast(mantra), at)) = self.mantras.pending else { return false };
        if now.duration_since(at) >= REFUSED_WITHIN {
            return false;
        }
        self.mantras.failed(now);
        debug!(?mantra, failures = self.mantras.failures, "mantra refused");
        true
    }

    /// Every step, and before the first step of a flight from a player (`fleeing`): one change towards the
    /// mantras we want now. True when the turn waits for it (Revival, before we sit down).
    pub(super) fn mantra_step(&mut self, s: &Session, fleeing: bool) -> Result<bool, ClientError> {
        if self.class_now() != CHANTER {
            return Ok(false);
        }
        let Some(book) = self.skills.as_ref() else { return Ok(false) };
        let best: Vec<(u16, Mantra)> = book.mantras().iter().filter_map(|t| t.mantra.map(|m| (t.id, m))).collect();
        if best.is_empty() {
            return Ok(false);
        }
        if self.world.dead {
            self.mantras.died();
            return Ok(false);
        }
        let now = Instant::now();
        let signs = self.mantra_signs(fleeing);
        self.mantras.see(&signs, now);
        self.mantra_role(now);
        let holds = self.mantras.situation == Situation::Rest && matches!(self.state, State::Idle { .. }) && !self.sitting() && self.mantras.lasting(now) < REST_HOLD;
        Ok(self.change_mantra(s, &best, fleeing, now)? && holds)
    }

    /// True while a change is under way.
    fn change_mantra(&mut self, s: &Session, best: &[(u16, Mantra)], fleeing: bool, now: Instant) -> Result<bool, ClientError> {
        let Some(data) = self.travel.as_ref().map(|t| t.data.clone()) else { return Ok(false) };
        let on: Vec<(u16, Mantra)> = self.world.toggles.iter().filter_map(|&id| Some((id, data.skills.get(id)?.mantra?))).collect();
        if self.mantras.waits(&on, now) {
            return Ok(true);
        }
        let Some(change) = self.mantras.next(&on, best, now) else { return Ok(false) };
        if !self.may_chant(fleeing) || self.heals_first() {
            return Ok(false);
        }
        let mantra = match change {
            Change::Cast(m) => Some(m),
            Change::Off { then, .. } => then,
        };
        // (nothing goes off for one that can't be cast now)
        let choice = mantra.and_then(|m| self.skills.as_ref().and_then(|b| b.mantra_choice(m)));
        if mantra.is_some() && choice.is_none() {
            return Ok(true);
        }
        let situation = self.mantras.situation;
        match (&change, choice) {
            (Change::Off { id, mantra, then }, _) => {
                debug!(off = ?mantra, skill = id, ?then, ?situation, "mantra: turning one off");
                s.send(cm::toggle_off(*id))?;
            }
            (Change::Cast(_), Some(choice)) => {
                info!(on = choice.name, off = ?self.mantras.dropped, ?situation, role = ?self.mantras.role, "mantra");
                s.send(cm::cast_spell(choice.skill_id, choice.level, self.world.me, choice.hit_time_ms))?;
                if let Some(book) = self.skills.as_mut() {
                    book.on_sent(&choice);
                }
                Stats::inc(&self.stats.casts);
            }
            (Change::Cast(_), None) => return Ok(true),
        }
        self.mantras.sent(&change, now);
        Ok(true)
    }

    fn mantra_signs(&self, fleeing: bool) -> Signs {
        let here = self.world.position;
        let (target, at_it) = match &self.state {
            State::Attacking { target, .. } => (Some(*target), true),
            State::Moving { goal: Goal::Attack(t), .. } => (Some(*t), false),
            _ => (None, false),
        };
        let foe = target.and_then(|t| self.world.npcs.get(&t)).filter(|n| !n.dead);
        // (a monster we lead somewhere is meant to be after us)
        let luring = matches!(self.state, State::Moving { goal: Goal::Lure(_), .. });
        let hit_by = self.world.attacked_by.and_then(|(id, at)| self.world.npcs.get(&id).map(|n| (n, at.elapsed()))).filter(|(n, _)| !n.dead);
        Signs {
            fleeing: fleeing || matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }),
            player: foe.is_some_and(|n| n.info.is_enemy_player()) || hit_by.is_some_and(|(n, ago)| n.info.is_enemy_player() && ago < PLAYER_HIT),
            fighting: (at_it && foe.is_some()) || (!luring && hit_by.is_some_and(|(n, ago)| !n.info.is_enemy_player() && ago < ATTACKED_FRESH)),
            engaging: foe.map(|n| n.position_now().distance(&here)),
            flying: self.world.flying,
            air_left: match &self.state {
                State::Moving { mover, .. } if self.world.flying => mover.left(),
                _ => 0.0,
            },
            resting: self.resting_for_ourselves() || (matches!(self.state, State::Idle { .. }) && !self.world.flying && self.wants_rest()),
        }
    }

    /// Whether the server lets us cast now, and it breaks off nothing.
    fn may_chant(&mut self, fleeing: bool) -> bool {
        let state = match self.state {
            State::Idle { .. } | State::Moving { .. } | State::Attacking { .. } => true,
            // (about to run, whatever we did; but gliding, or carried)
            State::Leaping { .. } | State::Lifting { .. } | State::TakingOff { .. } | State::Flying { .. } | State::Windstream(_) | State::Returning { .. } | State::Teleporting { .. } => false,
            _ => fleeing,
        };
        state
            && !self.world.held()
            && !cant_act(self.world.abnormals)
            && self.world.abnormals & SILENCE == 0
            && !self.world.on_transport
            && !self.sitting()
            && self.arrived_at.elapsed() >= ARRIVED
            && !self.gear.busy()
            && !self.bundle_opening()
            && !self.kisk_casting()
    }

    /// In a fight, with us or a member near us low on HP: the time is for heals (not when we flee).
    fn heals_first(&self) -> bool {
        if !self.mantras.situation.fight() || !self.skills.as_ref().is_some_and(|b| b.has_friend_heal()) {
            return false;
        }
        let here = self.world.position;
        let low = |hp: u32| hp < HEAL_FIRST;
        low(self.world.hp_percent())
            || self.world.group.as_ref().is_some_and(|g| {
                g.members.iter().any(|(id, m)| m.online && m.info.hp > 0 && low(m.hp_percent()) && self.world.position_of(*id).is_some_and(|p| p.distance(&here) <= AURA_REACH))
            })
    }

    /// The Chanter of our group near us, if any (of several the one that counts as the first).
    fn chanter_near(&self) -> Option<u32> {
        let here = self.world.position;
        let paired = self.mantras.role != Role::Alone || self.mantras.turning.is_some();
        let reach = if paired { AURA_REACH } else { NEAR_FROM };
        let g = self.world.group.as_ref()?;
        g.members
            .iter()
            .filter(|(id, m)| **id != self.world.me && m.online && m.info.hp > 0 && m.info.class_id as u32 == CHANTER && m.info.map_id == self.world.world_id)
            .filter(|(id, _)| self.world.position_of(**id).is_some_and(|p| p.distance(&here) <= reach && (p.z - here.z).abs() <= AURA_HEIGHT))
            .map(|(id, _)| *id)
            .min()
    }

    fn sees_mantra(&self, player: u32, which: &[Mantra]) -> bool {
        let Some(t) = self.travel.as_ref() else { return false };
        let auras = t.data.skills.iter().filter(|t| t.mantra.is_some_and(|m| which.contains(&m))).filter_map(|t| t.aura);
        auras.into_iter().any(|a| self.world.mantra_seen(player, a.skill))
    }

    /// Who of two Chanters does what, looked at once a second.
    fn mantra_role(&mut self, now: Instant) {
        if self.mantras.role_looked.is_some_and(|t| now.duration_since(t) < ROLE_EVERY) {
            return;
        }
        self.mantras.role_looked = Some(now);
        let other = self.chanter_near();
        let role = other.map_or(Role::Alone, |o| {
            let its_third = self.sees_mantra(o, &[Mantra::Celerity, Mantra::Hit, Mantra::Wind]);
            role_with(self.world.me, o, its_third, self.sees_mantra(o, &[Mantra::Revival]))
        });
        if self.mantras.turn(role, now) {
            let name = other.and_then(|o| self.world.group.as_ref()?.members.get(&o)?.info.name.as_deref()).unwrap_or("?");
            info!(?role, other = %BotName(name), "mantras: another Chanter in the group");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mantra::*;
    use super::*;

    const ALL: [Situation; 6] = [Situation::Travel, Situation::Flee, Situation::FightPlayer, Situation::FightMonster, Situation::Rest, Situation::Fly];

    /// By the level each is learned at (`skill_tree.xml`); the ids stand for the ranks.
    fn learned(level: u32) -> Vec<(u16, Mantra)> {
        [(10, 1809, Celerity), (13, 1657, Shield), (22, 1746, Revival), (25, 1648, Wind), (28, 1714, Invincibility), (39, 1899, Hit)]
            .into_iter()
            .filter(|(at, ..)| *at <= level)
            .map(|(_, id, m)| (id, m))
            .collect()
    }

    fn set(level: u32, situation: Situation, role: Role) -> Vec<Mantra> {
        let known: Vec<Mantra> = learned(level).iter().map(|(_, m)| *m).collect();
        let mut w = wanted(&known, situation, role);
        w.sort();
        w
    }

    fn sorted<const N: usize>(mut m: [Mantra; N]) -> Vec<Mantra> {
        m.sort();
        m.to_vec()
    }

    /// Takes the steps to the wanted set as the server would, and returns them.
    fn settle(on: &mut Vec<(u16, Mantra)>, best: &[(u16, Mantra)], situation: Situation, role: Role) -> Vec<Change> {
        let mut steps = Vec::new();
        while let Some(c) = next_change(on, best, situation, role) {
            match c {
                Change::Off { id, .. } => on.retain(|(o, _)| *o != id),
                Change::Cast(m) => {
                    assert!(!on.iter().any(|(_, o)| *o == m), "{m:?} is on already");
                    assert!(on.len() < MOST, "a fourth");
                    assert!(!on.iter().any(|(_, o)| rival(m) == Some(*o)), "{m:?} would end its rival");
                    on.push(*best.iter().find(|(_, b)| *b == m).unwrap());
                }
            }
            steps.push(c);
            assert!(steps.len() < 10, "no end: {steps:?}");
        }
        steps
    }

    #[test]
    fn sets_by_level() {
        for s in ALL {
            assert_eq!(set(10, s, Role::Alone), [Celerity]);
            assert_eq!(set(13, s, Role::Alone), sorted([Celerity, Shield]));
            assert_eq!(set(22, s, Role::Alone), sorted([Celerity, Shield, Revival]));
            let at_25 = if s == Situation::Fly { [Wind, Shield, Revival] } else { [Celerity, Shield, Revival] };
            assert_eq!(set(25, s, Role::Alone), sorted(at_25), "{s:?}");
            let third = |hit| match s {
                Situation::Travel | Situation::Flee | Situation::FightPlayer => Celerity,
                Situation::FightMonster => hit,
                Situation::Rest => Revival,
                Situation::Fly => Wind,
            };
            assert_eq!(set(28, s, Role::Alone), sorted([Invincibility, Shield, third(Revival)]), "{s:?}");
            assert_eq!(set(39, s, Role::Alone), sorted([Invincibility, Shield, third(Hit)]), "{s:?}");
        }
        assert!(set(9, Situation::Travel, Role::Alone).is_empty());
    }

    #[test]
    fn one_swap_a_change() {
        let best = learned(39);
        let mut on = Vec::new();
        // (after a login or a death: three casts, nothing to turn off)
        let first = settle(&mut on, &best, Situation::Travel, Role::Alone);
        assert_eq!(first, [Change::Cast(Celerity), Change::Cast(Invincibility), Change::Cast(Shield)]);
        for (to, off, cast) in [
            (Situation::FightMonster, Celerity, Hit),
            (Situation::FightPlayer, Hit, Celerity),
            (Situation::Fly, Celerity, Wind),
            (Situation::Rest, Wind, Revival),
            (Situation::Flee, Revival, Celerity),
        ] {
            let steps = settle(&mut on, &best, to, Role::Alone);
            assert!(matches!(steps[..], [Change::Off { mantra, then, .. }, Change::Cast(c)] if mantra == off && then == Some(cast) && c == cast), "{to:?}: {steps:?}");
        }
        assert!(settle(&mut on, &best, Situation::Travel, Role::Alone).is_empty());
    }

    #[test]
    fn unwanted_ones_stay_while_there_is_room() {
        let best = learned(39);
        let mut on = vec![(1899, Hit)];
        assert_eq!(settle(&mut on, &best[..2], Situation::Travel, Role::Alone), [Change::Cast(Celerity), Change::Cast(Shield)]);
        assert!(on.contains(&(1899, Hit)));
        // (but Wind goes before Celerity comes: the server would end it)
        let mut on = vec![(1648, Wind)];
        let steps = settle(&mut on, &learned(25), Situation::Travel, Role::Alone);
        assert_eq!(steps[..2], [Change::Off { id: 1648, mantra: Wind, then: Some(Celerity) }, Change::Cast(Celerity)]);
    }

    #[test]
    fn an_old_rank_goes_off_first() {
        let best = [(1809, Celerity), (1658, Shield), (1746, Revival)];
        let mut on = vec![(1809, Celerity), (1657, Shield), (1746, Revival)];
        // (not in a fight: it works as well)
        assert_eq!(next_change(&on, &best, Situation::FightMonster, Role::Alone), None);
        let steps = settle(&mut on, &best, Situation::Travel, Role::Alone);
        assert_eq!(steps, [Change::Off { id: 1657, mantra: Shield, then: Some(Shield) }, Change::Cast(Shield)]);
        assert!(on.contains(&(1658, Shield)) && on.len() == 3);
    }

    #[test]
    fn two_chanters_give_four() {
        for (a, b) in [(28, 28), (39, 39), (28, 55), (39, 22), (55, 25)] {
            for s in [Situation::Travel, Situation::FightMonster, Situation::Rest, Situation::Fly] {
                let mut both = set(a, s, Role::First);
                both.extend(set(b, s, Role::Second));
                both.sort();
                both.dedup();
                assert_eq!(both.len(), 4, "levels {a} and {b}, {s:?}: {both:?}");
            }
            let mut fight = set(a, Situation::FightPlayer, Role::First);
            fight.extend(set(b, Situation::FightPlayer, Role::Second));
            assert!([Celerity, Shield, Revival, Invincibility].iter().all(|m| fight.contains(m)));
        }
        // the second turns off what would be a fifth, once it has the others
        let mut on = vec![(1809, Celerity), (1657, Shield), (1746, Revival)];
        settle(&mut on, &learned(22), Situation::Travel, Role::Second);
        assert_eq!(on, [(1657, Shield), (1746, Revival)]);
        // fleeing, everyone for themselves; without Revival there is nothing to share
        assert!(set(39, Situation::Flee, Role::Second).contains(&Celerity));
        assert_eq!(set(13, Situation::Travel, Role::Second), sorted([Celerity, Shield]));
    }

    #[test]
    fn roles() {
        // not before the other's are seen
        assert_eq!((role_with(1, 2, true, false), role_with(2, 1, false, true)), (Role::Alone, Role::Alone));
        assert_eq!((role_with(1, 2, false, true), role_with(2, 1, true, false)), (Role::First, Role::Second));
        let (mut p, t) = (MantraPlan::default(), Instant::now());
        let at = |s| t + Duration::from_secs(s);
        assert!(!p.turn(Role::Second, at(0)) && !p.turn(Role::Second, at(4)));
        // a moment without: the clock starts anew
        assert!(!p.turn(Role::Alone, at(5)) && !p.turn(Role::Second, at(6)) && !p.turn(Role::Second, at(10)));
        assert!(p.turn(Role::Second, at(11)) && p.role == Role::Second);
        assert!(!p.turn(Role::Alone, at(12)) && p.role == Role::Second);
    }

    #[test]
    fn situations() {
        use Situation::*;
        let (long, short) = (Duration::from_secs(60), Duration::from_secs(1));
        let engaging = |d| Signs { engaging: Some(d), ..Default::default() };
        assert_eq!(judge(Travel, &engaging(30.0), long), Travel);
        assert_eq!(judge(Travel, &engaging(14.0), long), FightMonster);
        // players first, and running before anything
        let player = Signs { player: true, fighting: true, engaging: Some(3.0), ..Default::default() };
        assert_eq!(judge(FightMonster, &player, short), FightPlayer);
        assert_eq!(judge(FightPlayer, &Signs { fleeing: true, ..player }, short), Flee);
        assert_eq!(judge(Flee, &Signs::default(), short), Travel);
        // between fights
        assert_eq!(judge(FightMonster, &Signs::default(), short), FightMonster);
        assert_eq!(judge(FightMonster, &engaging(18.0), long), FightMonster);
        assert_eq!(judge(FightMonster, &Signs::default(), CALM_AFTER), Travel);
        // a rest at once; a hop through the air isn't worth it
        assert_eq!(judge(FightMonster, &Signs { resting: true, ..Default::default() }, short), Rest);
        let flight = |left| Signs { flying: true, air_left: left, ..Default::default() };
        assert_eq!((judge(Travel, &flight(20.0), long), judge(Travel, &flight(100.0), long), judge(Fly, &flight(0.0), long)), (Travel, Fly, Fly));
    }

    /// Fights 4 s apart, 20 s each: one swap at the first, none after it until it has been quiet.
    #[test]
    fn no_flip_flop_between_fights() {
        let (best, t) = (learned(39), Instant::now());
        let mut on = vec![(1809, Celerity), (1657, Shield), (1714, Invincibility)];
        let mut p = MantraPlan::default();
        let mut casts = Vec::new();
        for tenth in 0..1100u64 {
            let (now, sec) = (t + Duration::from_millis(tenth * 100), tenth / 10);
            let signs = Signs { fighting: sec < 96 && sec % 24 < 20, ..Default::default() };
            p.see(&signs, now);
            if p.waits(&on, now) {
                continue;
            }
            let Some(c) = p.next(&on, &best, now) else { continue };
            p.sent(&c, now);
            match c {
                Change::Off { id, .. } => on.retain(|(o, _)| *o != id),
                Change::Cast(m) => {
                    casts.push((sec, m));
                    on.push(*best.iter().find(|(_, b)| *b == m).unwrap());
                }
            }
        }
        assert_eq!(casts.iter().map(|(_, m)| *m).collect::<Vec<_>>(), [Hit, Celerity], "{casts:?}");
        assert!(casts[0].0 == 0 && casts[1].0 >= 96);
    }

    #[test]
    fn not_in_the_middle_of_a_fight() {
        let off = Change::Off { id: 1, mantra: Celerity, then: Some(Hit) };
        let (early, late) = (Duration::from_secs(1), Duration::from_secs(10));
        assert!(in_time(&off, Situation::FightMonster, early, None, None));
        assert!(!in_time(&off, Situation::FightMonster, late, None, None));
        // a free slot (after a death, say) is filled all the same, one now and then
        assert!(in_time(&Change::Cast(Hit), Situation::FightMonster, late, None, Some(late)));
        assert!(!in_time(&Change::Cast(Hit), Situation::FightMonster, late, None, Some(early)));
        // a player turning up, or a flight, whenever
        assert!(in_time(&off, Situation::FightPlayer, late, Some(early), None) && in_time(&off, Situation::Flee, late, Some(early), Some(early)));
        assert!(!in_time(&off, Situation::Travel, late, Some(early), None));
    }

    /// A server that answers nothing is asked less and less.
    #[test]
    fn refusals_back_off() {
        let (best, t) = (learned(10), Instant::now());
        let mut p = MantraPlan::default();
        let mut tries = 0;
        for tenth in 0..36_000u64 {
            let now = t + Duration::from_millis(tenth * 100);
            p.see(&Signs::default(), now);
            if !p.waits(&[], now) {
                if let Some(c) = p.next(&[], &best, now) {
                    p.sent(&c, now);
                    tries += 1;
                }
            }
        }
        assert!((10..25).contains(&tries), "{tries} in an hour");
        assert_eq!((retry_wait(1), retry_wait(2), retry_wait(40)), (RETRY, RETRY * 2, RETRY_MOST));
        // an answer ends that, a death too
        p.pending = Some((Sent::Cast(Celerity), t));
        assert!(!p.waits(&[(1809, Celerity)], t) && p.failures == 0);
        p.pending = Some((Sent::Off(1809), t));
        p.died();
        assert!(!p.waits(&[(1809, Celerity)], t) && p.retry_at.is_none());
    }

    /// Against the server data: what the sets are built on.
    #[test]
    fn mantras_of_the_server() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        assert_eq!(crate::quests::class_name(CHANTER), "CHANTER");
        let mut cooldowns = Vec::new();
        for (id, m) in learned(39) {
            let t = data.skills.get(id).unwrap();
            assert_eq!(t.mantra, Some(m), "{}", t.name);
            assert_eq!(t.cooldown > 0, m == Wind, "{}", t.name);
            assert_eq!(t.aura.map(|a| (a.range, a.altitude)), Some((AURA_REACH, AURA_HEIGHT)));
            cooldowns.push(t.cooldown_key());
        }
        cooldowns.dedup();
        assert_eq!(cooldowns.len(), 1, "one cooldown for all");
    }
}
