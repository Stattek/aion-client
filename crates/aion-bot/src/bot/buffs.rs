//! Long buffs for other players of our race.
//!
//! Out of a fight, whoever of our race comes by (bots and players alike, in our group or not) gets
//! the long buff we have for others, if they lack it: the blessings of Clerics and Chanters, the
//! Bards' Etudes. They are instant, so a walk goes on. All of them share one effect, of which a
//! player holds the strongest; the server refuses a weaker one without a word and keeps the mana.
//!
//! Our bots share a `Board`: one buffer per target and effect (`CLAIM`), a weaker buffer leaves
//! the target to a stronger one near it for a moment (`YIELD`), and a target on which a buff didn't
//! show (hidden, protected) is left alone for a while by all (`SKIP`). One the server refused (out of
//! sight, too far) says nothing about the others: only the bot refused leaves the target, and
//! shortly (`REFUSED_SKIP`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use aion_client::combat::{Refusal, BUFF_REFRESH};
use aion_client::world::{Effect, Friend};
use aion_client::{ClientError, Session};
use aion_data::SkillTemplate;
use aion_proto::game::cm;
use aion_proto::game::types::{Position, Race};
use tracing::debug;

use super::{Bot, Goal, State, FIGHT_FRESH};
use crate::coord::BotName;
use crate::quests::class_name;
use crate::stats::Stats;

const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Kept from the buffs' range: they walk, and we may too.
const RANGE_MARGIN: f32 = 2.0;
/// Mana kept (percent), and while a siege gathers for its boss.
const KEEP_MANA: u32 = 60;
const KEEP_MANA_REGROUP: u32 = 40;
/// A target just come into range: its effects come in a packet of their own.
const SETTLE: Duration = Duration::from_millis(800);
/// A stronger buffer near the target has this long to go first.
const YIELD: Duration = Duration::from_secs(3);
const CLAIM: Duration = Duration::from_secs(5);
/// The effect shows on the target within this, or it was refused.
const SHOWS_WITHIN: Duration = Duration::from_secs(3);
/// A target the buff didn't show on is left alone this long, twice as long each time, up to `SKIP_MOST`.
const SKIP: Duration = Duration::from_secs(60);
const SKIP_MOST: Duration = Duration::from_secs(30 * 60);
/// The server refused it: we alone leave the target this long.
const REFUSED_SKIP: Duration = Duration::from_secs(5);
/// A refusal comes this soon after the cast (within 10 ms in the log of 2026-12-25).
const REFUSED_WITHIN: Duration = Duration::from_millis(1500);
/// What a buffer published counts this long (one in a fight stops publishing).
const BUFFER_FRESH: Duration = Duration::from_secs(3);
/// `unbuffed_near` was asked this recently: they still gather.
const GATHER_FRESH: Duration = Duration::from_secs(5);
/// Hand of Reincarnation (a resurrection in advance, 10 min cooldown): not for passers-by (`rescue` casts it on members).
const HAND_OF_REINCARNATION: u16 = 4005;

/// `(effectid, basiclvl)`, as `SkillTemplate::conflicts`.
type Levels = Vec<(u32, u16)>;

/// A buff one of our bots has for others.
#[derive(Debug, Clone, PartialEq)]
struct Gift {
    skill: u16,
    effects: Levels,
    range: f32,
    mp: u32,
}

impl Gift {
    fn of(t: &SkillTemplate) -> Self {
        // (one without an effect id gets in the way of itself only)
        let effects = if t.conflicts.is_empty() { vec![(own_id(t.id), 0)] } else { t.conflicts.clone() };
        Self { skill: t.id, effects, range: t.range.unwrap_or(15.0), mp: t.mp_cost }
    }

    fn reaches(&self, distance: f32) -> bool {
        distance <= self.range - RANGE_MARGIN
    }

    /// Whether someone holding `held` lacks it: neither it nor its equal or better is on.
    fn lacked(&self, held: &[(u32, u16)]) -> bool {
        !self.effects.iter().any(|(id, lvl)| held.iter().any(|(h, l)| h == id && l >= lvl))
    }

    fn beaten_by(&self, other: &Gift) -> bool {
        self.effects.iter().any(|(id, lvl)| other.effects.iter().any(|(o, l)| o == id && l > lvl))
    }
}

/// Stands for a skill without effect ids (those are all below).
fn own_id(skill: u16) -> u32 {
    0x8000_0000 | skill as u32
}

/// A bot with buffs for others, as it published itself: free to cast when it did.
#[derive(Debug, Clone)]
struct Buffer {
    at: Position,
    map: u32,
    race: Race,
    mp: u32,
    max_mp: u32,
    gifts: Vec<Gift>,
    seen: Instant,
}

impl Buffer {
    fn can_give(&self, gift: &Gift, to: &Position, keep: u32) -> bool {
        gift.reaches(self.at.distance(to)) && self.mp >= gift.mp + kept(self.max_mp, keep)
    }
}

fn kept(max_mp: u32, percent: u32) -> u32 {
    (max_mp as u64 * percent as u64 / 100) as u32
}

#[derive(Debug, Clone, Copy)]
struct Skip {
    tries: u32,
    until: Instant,
}

/// Where bots of a race gather before a siege's boss.
#[derive(Debug, Clone, Copy)]
struct Gathering {
    map: u32,
    race: Race,
    at: Position,
    radius: f32,
    seen: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Give,
    /// Another bot has just cast it.
    Claimed,
    /// It didn't show on them lately.
    Skipped,
    /// A stronger buffer is near them.
    Yield,
}

/// What our bots share about buffs (one process).
#[derive(Debug, Default)]
struct Board {
    /// By the bots' object ids.
    buffers: HashMap<u32, Buffer>,
    /// (target, effect id) → until when nobody else casts it.
    claims: HashMap<(u32, u32), Instant>,
    skips: HashMap<(u32, u32), Skip>,
    /// (buffer, target) → until when that buffer leaves it: refused from where it stood.
    refused: HashMap<(u32, u32), Instant>,
    gatherings: Vec<Gathering>,
}

static BOARD: LazyLock<Mutex<Board>> = LazyLock::new(Default::default);

fn board() -> MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(|e| e.into_inner())
}

impl Board {
    fn publish(&mut self, bot: u32, b: Buffer) {
        let now = b.seen;
        self.buffers.retain(|_, b| now.saturating_duration_since(b.seen) < BUFFER_FRESH);
        self.buffers.insert(bot, b);
    }

    /// The buffers of our side on this map that are free now.
    fn free(&self, map: u32, race: Race, now: Instant) -> impl Iterator<Item = (&u32, &Buffer)> {
        self.buffers.iter().filter(move |(_, b)| b.map == map && b.race == race && now.saturating_duration_since(b.seen) < BUFFER_FRESH)
    }

    fn gathers(&mut self, g: Gathering) {
        self.gatherings.retain(|o| g.seen.saturating_duration_since(o.seen) < GATHER_FRESH && !(o.map == g.map && o.race == g.race && o.at.distance(&g.at) < g.radius));
        self.gatherings.push(g);
    }

    /// Mana kept (percent) by a buffer there.
    fn keep(&self, map: u32, race: Race, at: &Position, now: Instant) -> u32 {
        let regroup = self
            .gatherings
            .iter()
            .any(|g| g.map == map && g.race == race && now.saturating_duration_since(g.seen) < GATHER_FRESH && g.at.distance(at) <= g.radius);
        if regroup { KEEP_MANA_REGROUP } else { KEEP_MANA }
    }

    fn skipped(&self, target: u32, gift: &Gift, now: Instant) -> bool {
        gift.effects.iter().any(|(id, _)| self.skips.get(&(target, *id)).is_some_and(|s| now < s.until))
    }

    fn refused_to(&self, bot: u32, target: u32, now: Instant) -> bool {
        self.refused.get(&(bot, target)).is_some_and(|until| now < *until)
    }

    /// Whether bot `me` gives `gift` to `target` at `to`, who has lacked it within our reach for `waited`.
    fn verdict(&self, me: u32, gift: &Gift, target: u32, to: &Position, waited: Duration, now: Instant) -> Verdict {
        if self.skipped(target, gift, now) || self.refused_to(me, target, now) {
            return Verdict::Skipped;
        }
        if gift.effects.iter().any(|(id, _)| self.claims.get(&(target, *id)).is_some_and(|until| now < *until)) {
            return Verdict::Claimed;
        }
        let Some(us) = self.buffers.get(&me) else { return Verdict::Give };
        let better = |b: &Buffer| b.gifts.iter().any(|g| gift.beaten_by(g) && b.can_give(g, to, self.keep(b.map, b.race, &b.at, now)));
        if waited < YIELD && self.free(us.map, us.race, now).any(|(id, b)| *id != me && *id != target && !self.refused_to(*id, target, now) && better(b)) {
            return Verdict::Yield;
        }
        Verdict::Give
    }

    fn claim(&mut self, gift: &Gift, target: u32, now: Instant) {
        self.claims.retain(|_, until| now < *until);
        self.claims.extend(gift.effects.iter().map(|(id, _)| ((target, *id), now + CLAIM)));
    }

    /// The server refused `bot` the buff: another may give it at once.
    fn refuse(&mut self, bot: u32, gift: &Gift, target: u32, now: Instant) {
        for (id, _) in &gift.effects {
            self.claims.remove(&(target, *id));
        }
        self.refused.retain(|_, until| now < *until);
        self.refused.insert((bot, target), now + REFUSED_SKIP);
    }

    /// The buff is on.
    fn showed(&mut self, gift: &Gift, target: u32) {
        for (id, _) in &gift.effects {
            self.skips.remove(&(target, *id));
        }
    }

    /// The buff didn't show: how long the target is left alone.
    fn missed(&mut self, gift: &Gift, target: u32, now: Instant) -> Duration {
        // (long over: forgotten)
        self.skips.retain(|_, s| now < s.until + SKIP_MOST);
        let mut longest = SKIP;
        for (id, _) in &gift.effects {
            let s = self.skips.entry((target, *id)).or_insert(Skip { tries: 0, until: now });
            let wait = (SKIP * (1 << s.tries.min(5))).min(SKIP_MOST);
            *s = Skip { tries: s.tries + 1, until: now + wait };
            longest = longest.max(wait);
        }
        longest
    }

    /// Whether a free buffer could give someone at `to` with `held` a buff they lack, from where it stands.
    fn could_get(&self, map: u32, race: Race, target: u32, to: &Position, held: &[(u32, u16)], now: Instant) -> bool {
        self.free(map, race, now).any(|(bot, b)| {
            let keep = self.keep(map, race, &b.at, now);
            b.gifts.iter().any(|g| g.lacked(held) && b.can_give(g, to, keep) && !self.skipped(target, g, now)) && !self.refused_to(*bot, target, now)
        })
    }
}

/// Our own situation, for `may_buff`.
#[derive(Debug, Clone, Copy, Default)]
struct Calm {
    /// Hit, or losing HP, or targeted by something lately.
    attacked: bool,
    /// Walking to a fight, or away from one.
    fight_ahead: bool,
    /// Flying, dead, on a transport.
    away: bool,
    /// Sitting for our own HP or mana (not just along with the leader), or about to.
    resting: bool,
}

fn may_buff(c: &Calm) -> bool {
    !(c.attacked || c.fight_ahead || c.away || c.resting)
}

/// In a fight lately: a buff would put its hate on us.
fn fights(f: &Friend, now: Instant) -> bool {
    let fresh = |at: Instant| now.saturating_duration_since(at) < FIGHT_FRESH;
    f.last_fight.is_some_and(fresh) || f.attacked_by.is_some_and(|(_, at)| fresh(at)) || f.damage.iter().any(|(at, _)| fresh(*at))
}

/// Someone a buff could go to.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Passer {
    id: u32,
    distance: f32,
    member: bool,
}

/// Group members first, then the nearest.
fn in_order(mut p: Vec<Passer>) -> Vec<Passer> {
    p.sort_by(|a, b| b.member.cmp(&a.member).then(a.distance.total_cmp(&b.distance)));
    p
}

/// A buff that went out and hasn't shown on its target yet.
#[derive(Debug)]
struct Sent {
    target: u32,
    name: String,
    skill: String,
    gift: Gift,
    due: Instant,
    /// A refusal until then answers it.
    answer: Instant,
}

/// Which of the buffs `sent` a refusal that came now answers: the last one, with its target still
/// selected (whatever we cast at an enemy or a friend since has selected that one).
fn refused_buff(sent: &[Sent], selected: Option<u32>, now: Instant) -> Option<usize> {
    let last = sent.len().checked_sub(1)?;
    (now < sent[last].answer && selected == Some(sent[last].target)).then_some(last)
}

#[derive(Debug, Default)]
pub(super) struct BuffPlan {
    looked: Option<Instant>,
    /// Who lacks a buff of ours within reach, since when.
    lacking: HashMap<u32, Instant>,
    sent: Vec<Sent>,
}

impl Bot<'_> {
    /// The effects of the skills in `effects` that run on for a while.
    fn held_levels(&self, effects: &[Effect], now: Instant) -> Levels {
        let Some(t) = self.travel.as_ref() else { return Vec::new() };
        let runs = effects.iter().filter(|e| e.left(now).is_none_or(|l| l > BUFF_REFRESH));
        let mut held = Levels::new();
        for e in runs {
            held.push((own_id(e.skill), 0));
            held.extend(t.data.skills.get(e.skill).into_iter().flat_map(|t| t.conflicts.iter().copied()));
        }
        held
    }

    /// The server refused our last cast: whether that was a buff for another player, which says
    /// nothing about the enemy we fight. Ask `heal_refused` first.
    pub(super) fn buff_refused(&mut self, reason: Refusal) -> bool {
        let now = Instant::now();
        let Some(i) = refused_buff(&self.buffs.sent, self.world.target, now) else { return false };
        let sent = self.buffs.sent.remove(i);
        debug!(skill = sent.gift.skill, name = sent.skill, target = %BotName(&sent.name), ?reason, "buff for another player refused");
        board().refuse(self.world.me, &sent.gift, sent.target, now);
        true
    }

    /// Which of the buffs sent show on their targets, and which got no answer and don't.
    fn check_buffs_sent(&mut self, now: Instant) {
        for sent in std::mem::take(&mut self.buffs.sent) {
            // (out of sight or dead: it says nothing)
            let Some(f) = self.world.friends.get(&sent.target).filter(|f| !f.dead) else { continue };
            if !sent.gift.lacked(&self.held_levels(&f.effects, now)) {
                board().showed(&sent.gift, sent.target);
            } else if now >= sent.due {
                let wait = board().missed(&sent.gift, sent.target, now);
                debug!(skill = sent.gift.skill, name = sent.skill, target = %BotName(&sent.name), skip_s = wait.as_secs(), "a buff for another player didn't show: leaving them a while");
            } else {
                self.buffs.sent.push(sent);
            }
        }
    }

    /// No fight, nowhere to hurry and no rest to take: time for a buff for somebody.
    pub(super) fn calm_enough(&self) -> bool {
        may_buff(&self.buff_calm())
    }

    fn buff_calm(&self) -> Calm {
        Calm {
            attacked: self.world.attacked_by.is_some_and(|(_, at)| at.elapsed() < FIGHT_FRESH)
                || self.world.damaged_within(FIGHT_FRESH)
                || self.world.targeting_me(FIGHT_FRESH).next().is_some(),
            fight_ahead: !matches!(self.state, State::Idle { .. } | State::Moving { .. })
                || matches!(self.state, State::Moving { goal: Goal::Attack(_) | Goal::Lure(_) | Goal::Flee { .. } | Goal::Dodge { .. }, .. }),
            away: self.world.flying || self.world.dead || self.world.on_transport,
            resting: self.resting_for_ourselves() || self.wants_rest(),
        }
    }

    /// True when it took the turn.
    pub(super) fn buff_others_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let now = Instant::now();
        if self.buffs.looked.is_some_and(|t| now.duration_since(t) < LOOK_EVERY) {
            return Ok(false);
        }
        let Some(book) = self.skills.as_ref().filter(|b| !b.busy()) else { return Ok(false) };
        let gifts: Vec<Gift> = book.friend_buffs().filter(|t| t.id != HAND_OF_REINCARNATION).map(Gift::of).collect();
        self.buffs.looked = Some(now);
        // (without the skill data we couldn't tell what they have)
        if gifts.is_empty() || self.travel.is_none() {
            return Ok(false);
        }
        self.check_buffs_sent(now);
        if !may_buff(&self.buff_calm()) {
            board().buffers.remove(&self.world.me);
            self.buffs.lacking.clear();
            return Ok(false);
        }
        let (here, map, race) = (self.world.position, self.world.world_id, self.race);
        let (mp, max_mp) = (self.world.stats.mp, self.world.stats.max_mp);
        let keep = {
            let mut b = board();
            b.publish(self.world.me, Buffer { at: here, map, race, mp, max_mp, gifts: gifts.clone(), seen: now });
            kept(max_mp, b.keep(map, race, &here, now))
        };

        let member = |id: u32| self.world.group.as_ref().is_some_and(|g| g.members.contains_key(&id));
        let near: Vec<Passer> = self
            .world
            .friends
            .values()
            .map(|f| Passer { id: f.object_id, distance: f.position.distance(&here), member: member(f.object_id) })
            .filter(|p| gifts.iter().any(|g| g.reaches(p.distance)))
            .filter(|p| self.world.friends.get(&p.id).is_some_and(|f| !f.dead && !fights(f, now)))
            .filter(|p| {
                let held = self.world.friends.get(&p.id).map(|f| self.held_levels(&f.effects, now)).unwrap_or_default();
                gifts.iter().any(|g| g.reaches(p.distance) && g.lacked(&held))
            })
            .collect();
        self.buffs.lacking.retain(|id, _| near.iter().any(|p| p.id == *id));
        for p in &near {
            self.buffs.lacking.entry(p.id).or_insert(now);
        }

        for p in in_order(near) {
            let waited = self.buffs.lacking.get(&p.id).map_or(Duration::ZERO, |t| now.duration_since(*t));
            if waited < SETTLE {
                continue;
            }
            let (Some(book), Some(f)) = (self.skills.as_ref(), self.world.friends.get(&p.id)) else { continue };
            let mut on: Vec<(u16, Duration)> = f.effects.iter().map(|e| (e.skill, e.left(now).unwrap_or(Duration::MAX))).collect();
            // (as if they had it: never chosen)
            on.push((HAND_OF_REINCARNATION, Duration::MAX));
            let Some(choice) = book.choose_friend_buff(mp, keep, p.distance + RANGE_MARGIN, &on, &self.world.inventory) else { continue };
            let Some(gift) = gifts.iter().find(|g| g.skill == choice.skill_id) else { continue };
            {
                let mut b = board();
                if b.verdict(self.world.me, gift, p.id, &f.position, waited, now) != Verdict::Give {
                    continue;
                }
                b.claim(gift, p.id, now);
            }
            let (name, class) = (f.name.clone(), class_name(f.class_id));
            if choice.cast_ms > 0 {
                // moving cancels a cast
                self.stop_moving(s)?;
                self.state = State::Idle { until: now + Duration::from_millis(choice.cast_ms as u64 + 300) };
            }
            // the server casts at the selected target; `retarget` selects the monster again afterwards
            let before = self.world.target.filter(|t| self.world.npcs.contains_key(t));
            if self.world.target != Some(p.id) {
                s.send(cm::target_select(p.id, false))?;
                self.world.target = Some(p.id);
            }
            self.retarget = before.or(self.retarget);
            debug!(skill = choice.skill_id, name = choice.name, target = %BotName(&name), class, member = p.member, mp_percent = self.mp_percent(), "buff for another player");
            self.stand_up(s)?;
            s.send(cm::cast_spell(choice.skill_id, choice.level, p.id, choice.hit_time_ms))?;
            if let Some(book) = self.skills.as_mut() {
                book.on_sent(&choice);
            }
            Stats::inc(&self.stats.casts);
            let cast = Duration::from_millis(choice.cast_ms as u64);
            self.buffs.sent.push(Sent { target: p.id, name, skill: choice.name, gift: gift.clone(), due: now + cast + SHOWS_WITHIN, answer: now + cast + REFUSED_WITHIN });
            return Ok(true);
        }
        Ok(false)
    }

    /// How many of ours within `radius` (we included) lack a buff that one of our bots could give
    /// them now, from where it stands. For the wait before a boss; asking in a siege also lets the
    /// buffers there spend more of their mana.
    pub(super) fn unbuffed_near(&self, radius: f32) -> usize {
        let now = Instant::now();
        let (me, here, map, race) = (self.world.me, self.world.position, self.world.world_id, self.race);
        let near: Vec<(u32, Position, Levels)> = self
            .world
            .friends
            .values()
            .filter(|f| !f.dead && f.position.distance(&here) <= radius && !fights(f, now))
            .map(|f| (f.object_id, f.position, self.held_levels(&f.effects, now)))
            .chain((!self.world.dead).then(|| (me, here, self.held_levels(&self.world.effects, now))))
            .collect();
        let siege = self.siege_goes_on() == Some(map);
        let mut b = board();
        if siege {
            b.gathers(Gathering { map, race, at: here, radius, seen: now });
        }
        near.iter().filter(|(id, at, held)| b.could_get(map, race, *id, at, held, now)).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HP: u32 = 916601;
    const MAP: u32 = 400010000;
    const TARGET: u32 = 77;

    fn at(x: f32) -> Position {
        Position { x, y: 0.0, z: 0.0, heading: 0 }
    }

    fn gift(skill: u16, lvl: u16, range: f32) -> Gift {
        Gift { skill, effects: vec![(HP, lvl)], range, mp: 100 }
    }

    fn etude() -> Gift {
        gift(4449, 15, 25.0)
    }

    fn prayer() -> Gift {
        gift(1689, 115, 15.0)
    }

    fn buffer(x: f32, mp: u32, gift: Gift, seen: Instant) -> Buffer {
        Buffer { at: at(x), map: MAP, race: Race::Elyos, mp, max_mp: 1000, gifts: vec![gift], seen }
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn two_bots_one_target() {
        let now = Instant::now();
        let mut b = Board::default();
        b.publish(1, buffer(0.0, 1000, prayer(), now));
        b.publish(2, buffer(1.0, 1000, prayer(), now));
        let verdict = |b: &Board, me, target, now| b.verdict(me, &prayer(), target, &at(5.0), SETTLE, now);
        assert_eq!(verdict(&b, 1, TARGET, now), Verdict::Give, "as strong as the other: no waiting");
        b.claim(&prayer(), TARGET, now);
        assert_eq!(verdict(&b, 2, TARGET, now), Verdict::Claimed);
        assert_eq!(b.verdict(3, &etude(), TARGET, &at(5.0), LONG, now), Verdict::Claimed, "the same effect");
        assert_eq!(verdict(&b, 2, 78, now), Verdict::Give, "someone else");
        assert_eq!(verdict(&b, 2, TARGET, now + CLAIM), Verdict::Give);
    }

    #[test]
    fn the_weaker_yields_then_gives() {
        let now = Instant::now();
        let mut b = Board::default();
        b.publish(1, buffer(0.0, 1000, etude(), now));
        let verdict = |b: &Board, x, waited| b.verdict(1, &etude(), TARGET, &at(x), waited, now);
        assert_eq!(verdict(&b, 5.0, SETTLE), Verdict::Give, "alone");
        b.publish(2, buffer(0.0, 1000, prayer(), now));
        assert_eq!(verdict(&b, 5.0, SETTLE), Verdict::Yield);
        assert_eq!(verdict(&b, 5.0, YIELD), Verdict::Give, "it didn't come");
        assert_eq!(verdict(&b, 14.0, SETTLE), Verdict::Give, "out of its reach");
        assert_eq!(b.verdict(2, &prayer(), TARGET, &at(5.0), SETTLE, now), Verdict::Give, "the stronger goes at once");
        // low on mana, on another map, of the other race, or not heard of lately
        b.publish(2, buffer(0.0, 690, prayer(), now));
        assert_eq!(verdict(&b, 5.0, SETTLE), Verdict::Give);
        b.publish(2, Buffer { map: 1, ..buffer(0.0, 1000, prayer(), now) });
        assert_eq!(verdict(&b, 5.0, SETTLE), Verdict::Give);
        b.publish(2, Buffer { race: Race::Asmodian, ..buffer(0.0, 1000, prayer(), now) });
        assert_eq!(verdict(&b, 5.0, SETTLE), Verdict::Give);
        b.publish(2, buffer(0.0, 1000, prayer(), now));
        assert_eq!(b.verdict(1, &etude(), TARGET, &at(5.0), SETTLE, now + BUFFER_FRESH), Verdict::Give);
    }

    /// 45 of 53 failures were refusals (2026-12-25), and each kept all our buffers off the target.
    #[test]
    fn a_refusal_is_one_buffers_own() {
        let now = Instant::now();
        let mut b = Board::default();
        b.publish(1, buffer(0.0, 1000, prayer(), now));
        b.publish(2, buffer(1.0, 1000, etude(), now));
        b.claim(&prayer(), TARGET, now);
        b.refuse(1, &prayer(), TARGET, now);
        let verdict = |b: &Board, me, gift: Gift, target, now| b.verdict(me, &gift, target, &at(5.0), SETTLE, now);
        assert_eq!(verdict(&b, 1, prayer(), TARGET, now), Verdict::Skipped);
        assert_eq!(verdict(&b, 1, prayer(), 78, now), Verdict::Give, "someone else");
        assert_eq!(verdict(&b, 2, etude(), TARGET, now), Verdict::Give, "at once, and the stronger one isn't waited for");
        assert_eq!(verdict(&b, 1, prayer(), TARGET, now + REFUSED_SKIP), Verdict::Give);
        // nobody waits for a buff its only giver can't get to them
        b.buffers.remove(&2);
        assert!(!b.could_get(MAP, Race::Elyos, TARGET, &at(5.0), &[], now));
        assert!(b.could_get(MAP, Race::Elyos, 78, &at(5.0), &[], now));
    }

    #[test]
    fn whose_refusal_it_is() {
        let now = Instant::now();
        let sent = |target, at: Instant| Sent {
            target,
            name: String::new(),
            skill: String::new(),
            gift: prayer(),
            due: at + SHOWS_WITHIN,
            answer: at + REFUSED_WITHIN,
        };
        let two = [sent(TARGET, now), sent(78, now)];
        assert_eq!(refused_buff(&two, Some(78), now), Some(1));
        assert_eq!(refused_buff(&two, Some(TARGET), now), None, "only the last cast is answered");
        assert_eq!(refused_buff(&two, Some(5), now), None, "an attack since");
        assert_eq!(refused_buff(&two, Some(78), now + REFUSED_WITHIN), None, "too late");
        assert_eq!(refused_buff(&[], Some(78), now), None);
    }

    #[test]
    fn targets_it_never_shows_on_wait_longer_each_time() {
        let mut now = Instant::now();
        let mut b = Board::default();
        let verdict = |b: &Board, now| b.verdict(1, &prayer(), TARGET, &at(5.0), LONG, now);
        for secs in [60, 120, 240, 480, 960, 1800, 1800] {
            let wait = b.missed(&prayer(), TARGET, now);
            assert_eq!(wait.as_secs(), secs);
            assert_eq!(verdict(&b, now + wait - Duration::from_secs(1)), Verdict::Skipped);
            now += wait;
            assert_eq!(verdict(&b, now), Verdict::Give);
        }
        // it worked: from the start again
        b.showed(&prayer(), TARGET);
        assert_eq!(b.missed(&prayer(), TARGET, now), SKIP);
    }

    #[test]
    fn mana_is_kept() {
        let now = Instant::now();
        let mut b = Board::default();
        let could = |b: &Board| b.could_get(MAP, Race::Elyos, TARGET, &at(5.0), &[], now);
        b.publish(1, buffer(0.0, 700, prayer(), now));
        assert!(could(&b));
        b.publish(1, buffer(0.0, 699, prayer(), now));
        assert!(!could(&b), "60 % and the buff's cost");
        // gathering for the boss: 40 %, there only and while it lasts
        b.gathers(Gathering { map: MAP, race: Race::Elyos, at: at(20.0), radius: 60.0, seen: now });
        assert!(could(&b));
        assert_eq!(b.keep(MAP, Race::Elyos, &at(90.0), now), KEEP_MANA);
        assert_eq!(b.keep(MAP, Race::Asmodian, &at(0.0), now), KEEP_MANA);
        assert_eq!(b.keep(MAP, Race::Elyos, &at(0.0), now + GATHER_FRESH), KEEP_MANA);
        b.publish(1, buffer(0.0, 499, prayer(), now));
        assert!(!could(&b));
    }

    #[test]
    fn who_lacks_a_buff() {
        assert!(prayer().lacked(&[]) && prayer().lacked(&[(HP, 15)]), "a weaker one is replaced");
        assert!(!prayer().lacked(&[(HP, 115)]) && !prayer().lacked(&[(HP, 150)]));
        assert!(prayer().lacked(&[(112302, 200)]), "another effect");
        assert!(etude().beaten_by(&prayer()) && !prayer().beaten_by(&etude()) && !prayer().beaten_by(&prayer()));
        let now = Instant::now();
        let mut b = Board::default();
        b.publish(1, buffer(0.0, 1000, prayer(), now));
        let could = |b: &Board, x, held: &[(u32, u16)]| b.could_get(MAP, Race::Elyos, TARGET, &at(x), held, now);
        assert!(could(&b, 13.0, &[]) && !could(&b, 14.0, &[]) && !could(&b, 5.0, &[(HP, 150)]));
        b.missed(&prayer(), TARGET, now);
        assert!(!could(&b, 5.0, &[]), "nobody waits for one it never shows on");
    }

    #[test]
    fn not_in_a_fight() {
        let calm = Calm::default();
        assert!(may_buff(&calm));
        assert!(!may_buff(&Calm { attacked: true, ..calm }));
        assert!(!may_buff(&Calm { fight_ahead: true, ..calm }));
        assert!(!may_buff(&Calm { away: true, ..calm }));
        assert!(!may_buff(&Calm { resting: true, ..calm }));

        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        let ago = |secs| now - Duration::from_secs(secs);
        let idle = Friend {
            object_id: TARGET,
            name: "Someone".into(),
            race: 0,
            class_id: 1,
            level: 40,
            position: at(5.0),
            hp_percent: 100,
            max_hp: 0,
            dead: false,
            flying: false,
            resting: false,
            effects: Vec::new(),
            abnormals: 0,
            seen: start,
            last_fight: None,
            attacked_by: None,
            damage: Vec::new(),
        };
        assert!(!fights(&idle, now));
        assert!(fights(&Friend { last_fight: Some(ago(9)), ..idle.clone() }, now));
        assert!(!fights(&Friend { last_fight: Some(ago(10)), ..idle.clone() }, now));
        assert!(fights(&Friend { attacked_by: Some((5, ago(2))), ..idle.clone() }, now));
        assert!(fights(&Friend { damage: vec![(ago(3), 10)], ..idle }, now));
    }

    #[test]
    fn members_first_then_the_nearest() {
        let p = |id, distance, member| Passer { id, distance, member };
        let order: Vec<u32> = in_order(vec![p(1, 3.0, false), p(2, 9.0, true), p(3, 1.0, false), p(4, 4.0, true)]).iter().map(|p| p.id).collect();
        assert_eq!(order, [4, 2, 3, 1]);
    }

    /// Against the server data: the blessings and Etudes are one effect, Blessing of Rock the strongest.
    #[test]
    fn the_real_blessings() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = aion_data::GameData::load(std::path::Path::new(&dir)).unwrap();
        let g = |id: u16| {
            let t = data.skills.get(id).unwrap();
            assert!(t.is_friend_buff() && t.cast_ms == 0, "{id}");
            Gift::of(t)
        };
        let weakest_first = [4444, 4449, 1684, 1685, 1689, 1756].map(g);
        for w in weakest_first.windows(2) {
            assert!(w[0].beaten_by(&w[1]) && !w[1].beaten_by(&w[0]));
            assert!(!w[0].lacked(&w[1].effects) && w[1].lacked(&w[0].effects));
        }
        assert_eq!((weakest_first[2].range, weakest_first[5].range), (15.0, 25.0));
    }
}
