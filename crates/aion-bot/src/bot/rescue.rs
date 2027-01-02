//! What we do for members besides healing: bringing the dead back, cleansing, protecting, and a resurrection in advance
//! (Hand of Reincarnation). Who gets what is in the client's `combat/rescue.rs`; here is who is around, who does it
//! (`Coordinator::claim_aid`: one of us for each) and what came of it.
//!
//! A dead bot says through `COORD` that it waits (`RES_WAIT`), and waits longer while somebody is on the way.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::combat::{Ailment, Body, Choice, Context, Heir, Kind, Plight, Purse, Refusal, Relief, SkillBook, SkillTarget, Sufferer, Ward};
use aion_client::movement::RUN_SPEED;
use aion_client::world::{Effect, DISEASE};
use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::group::{along, heals};
use super::pulls::Toughness;
use super::{kisk, Bot, Goal, State, FIGHT_FRESH, HIT_LATELY, RES_WAIT};
use crate::coord::{Aid, BotName, COORD, HELP_MOST};

/// The longest walk to a body (m).
const RAISE_WALK: f32 = 30.0;
/// This much nearer than the skill reaches.
const RAISE_NEARER: f32 = 2.0;
/// A claim on a body lasts this long after the cast: the offer has to get there, and the answer back.
const RAISE_AFTER: Duration = Duration::from_secs(3);
/// To spare before a dead bot waits no more.
const RAISE_MARGIN: Duration = Duration::from_secs(2);
/// Nobody is raised while one of us is below this HP percent.
const RAISE_HP: u32 = 50;
/// A raise takes a tenth of our mana: no walk to a body with less than this percent.
const RAISE_MANA: u32 = 12;
/// A dead player gets this long to see what happened, and is gone or not interested after that.
const PLAYER_DEAD_FROM: Duration = Duration::from_secs(2);
const PLAYER_DEAD_TO: Duration = Duration::from_secs(5 * 60);
/// It has our offer: not again for this long.
const RAISED_WAIT: Duration = Duration::from_secs(60);
/// After a refusal.
const REFUSED_WAIT: Duration = Duration::from_secs(15);
const REFUSED_WAIT_SHORT: Duration = Duration::from_secs(3);
const REFUSED_WAIT_REBIRTH: Duration = Duration::from_secs(60);
/// A rebirth takes us up once the death animation is over …
const RISE_FROM: Duration = Duration::from_secs(7);
/// … and nothing is near, or this long before we would go to where we are bound.
const RISE_BEFORE: Duration = Duration::from_secs(2);
/// A cleansing shows within this.
const CLEANSE_SHOWS: Duration = Duration::from_millis(700);
/// So many casts at one effect without it going: it stays.
const CLEANSE_TRIES: u32 = 3;
/// A rebirth on somebody with less than this left may be renewed.
const REBIRTH_LEFT: Duration = Duration::from_secs(5 * 60);
/// A tank this near without one: it will come into reach.
const TANK_COMES: f32 = 60.0;
/// A tough foe with this much of its HP (percent) has only begun.
const OPENING_FROM: u8 = 70;
/// Below this HP percent somebody counts as hurt for Noble Grace, and it reaches this far.
const GRACE_BELOW: u32 = 60;
const GRACE_REACH: f32 = 25.0;
/// Below this one of us dies without a heal at once.
const DYING: u32 = 35;

#[derive(Debug, Default)]
pub(super) struct RescuePlan {
    /// Our last cast, until it is answered.
    sent: Option<Sent>,
    /// Since when we see each dead player dead.
    bodies: HashMap<u32, Instant>,
    /// Those we offered a resurrection, and when.
    raised: HashMap<u32, Instant>,
    /// Bodies we didn't see from where we were, and how near we have to be.
    hidden: HashMap<u32, f32>,
    /// Nothing of this kind for that one before then.
    leave: HashMap<(Kind, u32), Instant>,
    /// Our casts at each effect on somebody, and the last of them.
    tries: HashMap<(u32, u16), (u32, Instant)>,
    /// Dead: we said that we wait, and asked to rise by a rebirth.
    fell: bool,
    risen: bool,
}

#[derive(Debug)]
struct Sent {
    kind: Kind,
    whom: Vec<u32>,
    at: Instant,
    cast: Duration,
}

/// Somebody dead we could bring back.
#[derive(Debug, Clone, Copy)]
struct Fallen {
    body: Body,
    at: Position,
    healer: bool,
    tank: bool,
    /// We have to be this near to see it.
    within: f32,
}

/// Healers first, then tanks, then the nearest.
fn in_raise_order(mut v: Vec<Fallen>) -> Vec<Fallen> {
    v.sort_by(|a, b| (!a.healer, !a.tank).cmp(&(!b.healer, !b.tank)).then(a.body.distance.total_cmp(&b.body.distance)));
    v
}

/// How long we take to get there.
fn walk_time(metres: f32) -> Duration {
    Duration::from_secs_f32(metres.max(0.0) / RUN_SPEED)
}

/// Whether a bot dead for so long is still there when we have walked `way` and cast.
fn in_time(dead: Duration, way: f32, cast: Duration) -> bool {
    dead + walk_time(way) + cast + RAISE_MARGIN <= HELP_MOST
}

/// Whether to rise by a rebirth now: dead for `dead`, until `wait` at most, with so many `monsters` near.
fn rises(dead: Duration, wait: Duration, monsters: usize) -> bool {
    dead >= RISE_FROM && (monsters == 0 || dead + RISE_BEFORE >= wait)
}

/// Whether an effect is left alone after `tries` of ours: for good after `CLEANSE_TRIES`, else until the last one shows.
fn leaves_it(tries: Option<&(u32, Instant)>, now: Instant) -> bool {
    tries.is_some_and(|(n, last)| *n >= CLEANSE_TRIES || now.saturating_duration_since(*last) < CLEANSE_SHOWS)
}

/// Classes that have to stand next to what they fight.
fn fights_close(class_id: u32) -> bool {
    matches!(class_id, 0..=4 | 11)
}

/// How long to leave somebody alone after a refusal. `nearer`: we go nearer to it first.
fn refused_wait(kind: Kind, nearer: bool, reason: Option<Refusal>) -> Duration {
    match kind {
        // (no hurry, it lasts 30 min: 2027-01-02 Cleric 537 tried it at somebody behind a wall every 3 s)
        Kind::Rebirth => REFUSED_WAIT_REBIRTH,
        Kind::Raise if !nearer && matches!(reason, Some(Refusal::InvalidTarget | Refusal::Obstacle)) => REFUSED_WAIT,
        _ => REFUSED_WAIT_SHORT,
    }
}

fn aid_of(kind: Kind) -> Aid {
    match kind {
        Kind::Raise => Aid::Raise,
        Kind::Rebirth => Aid::Rebirth,
        Kind::Cleanse => Aid::Cleanse,
        _ => Aid::Protect,
    }
}

impl Bot<'_> {
    fn purse(&self) -> Purse<'_> {
        Purse { mp: self.world.stats.mp, mp_percent: self.mp_percent(), dp: self.world.dp, abnormals: self.world.abnormals, inventory: &self.world.inventory }
    }

    /// The HP percent of one of us.
    pub(super) fn hp_of(&self, id: u32) -> u32 {
        if id == self.world.me {
            return self.world.hp_percent();
        }
        let member = self.world.group.as_ref().and_then(|g| g.members.get(&id)).map(|m| m.hp_percent());
        member.or_else(|| self.world.friends.get(&id).map(|f| f.hp_percent)).unwrap_or(100)
    }

    /// No heal works on it.
    pub(super) fn is_diseased(&self, id: u32) -> bool {
        if id == self.world.me {
            return self.world.abnormals & u64::from(DISEASE) != 0;
        }
        self.world.friends.get(&id).is_some_and(|f| f.abnormals & DISEASE != 0)
    }

    /// The lowest HP percent among us here.
    fn lowest_hp(&self) -> u32 {
        self.members_here().filter(|(_, _, d)| *d <= RAISE_WALK).map(|(id, ..)| self.hp_of(id)).fold(self.world.hp_percent(), u32::min)
    }

    /// Nothing is after us, and nothing about to land on us: time for a long cast.
    fn nothing_on_us(&self) -> bool {
        let w = &self.world;
        !w.attacked_by.is_some_and(|(_, at)| at.elapsed() < HIT_LATELY)
            && !w.damaged_within(HIT_LATELY)
            && w.targeting_me(FIGHT_FRESH).next().is_none()
            && self.area_hits_soon(w.me).is_none()
    }

    /// Whether we leave that one alone with `kind` for now: refused, or another of us is at it.
    fn leaves_to_others(&self, kind: Kind, id: u32) -> bool {
        self.rescue.leave.get(&(kind, id)).is_some_and(|until| Instant::now() < *until) || !COORD.aid_free(aid_of(kind), id, self.world.me)
    }

    /// Monsters that would be on somebody standing at `at`: `idle`, only those that have no fight.
    fn monsters_by(&self, at: &Position, idle: bool) -> usize {
        let on = |n: &aion_client::world::Npc| {
            let fights = self.foe_target(n.info.object_id).is_some();
            if idle { n.info.creature_type == 8 && !fights } else { n.info.creature_type == 8 || fights || n.info.is_enemy_player() }
        };
        self.world.npcs.values().filter(|n| !n.dead && on(n) && n.position_now().distance(at) <= self.reach_of(n) + 1.0).count()
    }

    /// The dead within `reach` we could bring back, the first to come back first: members, and with `others` our bots outside
    /// our group too.
    fn fallen(&self, others: bool, reach: f32) -> Vec<Fallen> {
        let w = &self.world;
        let Some((range, cast)) = self.skills.as_ref().and_then(|b| b.raise_reach()) else { return Vec::new() };
        let found = w.friends.values().filter(|f| f.dead).filter_map(|f| {
            let id = f.object_id;
            let group = w.group.as_ref().filter(|g| g.members.contains_key(&id));
            let bot = COORD.is_bot_name(&f.name);
            let distance = f.position.distance(&w.position);
            if !(group.is_some() || (others && bot)) || distance > reach || self.leaves_to_others(Kind::Raise, id) {
                return None;
            }
            if bot {
                // (not one that is about to rise by itself)
                COORD.dead_for(id).filter(|dead| in_time(*dead, distance - range, cast))?;
            } else {
                self.rescue.bodies.get(&id).filter(|t| (PLAYER_DEAD_FROM..PLAYER_DEAD_TO).contains(&t.elapsed()))?;
            }
            Some(Fallen {
                // (in an alliance we don't know who is in our group of six)
                body: Body { id, party: group.is_some_and(|g| !g.alliance), distance, among_monsters: self.monsters_by(&f.position, true) > 0 },
                at: f.position,
                healer: heals(f.class_id),
                tank: self.is_tank(id),
                within: self.rescue.hidden.get(&id).copied().unwrap_or(f32::INFINITY),
            })
        });
        in_raise_order(found.collect())
    }

    /// Somebody dead in reach, ours from here on.
    fn raise_choice(&self, book: &SkillBook, others: bool) -> Option<Choice> {
        if book.of_kind(Kind::Raise).next().is_none() || self.world.dead || !self.nothing_on_us() || self.lowest_hp() < RAISE_HP {
            return None;
        }
        let bodies: Vec<Body> = self.fallen(others, RAISE_WALK).iter().filter(|f| f.body.distance <= f.within).map(|f| f.body).collect();
        if bodies.is_empty() {
            return None;
        }
        let (choice, id) = book.choose_raise(&self.purse(), &bodies)?;
        COORD.claim_aid(Aid::Raise, id, self.world.me, Duration::from_millis(choice.cast_ms as u64) + RAISE_AFTER).then_some(choice)
    }

    /// We and the members near who have debuffs.
    fn sufferers(&self) -> Vec<Sufferer> {
        let (w, now) = (&self.world, Instant::now());
        let debuffs = |effects: &[Effect]| -> Vec<(u16, Duration)> { effects.iter().filter(|e| e.is_debuff()).map(|e| (e.skill, e.left(now).unwrap_or(Duration::MAX))).collect() };
        let mut v = Vec::new();
        let on = debuffs(&w.effects);
        if !on.is_empty() {
            let class = self.class_now();
            v.push(Sufferer {
                id: w.me,
                me: true,
                party: true,
                distance: 0.0,
                hp: w.hp_percent(),
                losing: w.recent_damage() * 100 / w.stats.max_hp.max(1),
                casts: aion_data::items::uses_mana(class),
                moves: matches!(self.state, State::Moving { goal: Goal::Attack(_) | Goal::Lure(_) | Goal::Flee { .. } | Goal::Dodge { .. }, .. }) || self.area_hits_soon(w.me).is_some(),
                on,
            });
        }
        let Some(g) = w.group.as_ref() else { return v };
        for (id, class, distance) in self.members_here().filter(|(_, _, d)| *d <= RAISE_WALK) {
            let Some(f) = w.friends.get(&id).filter(|f| !f.dead) else { continue };
            let on = debuffs(&f.effects);
            if on.is_empty() {
                continue;
            }
            let foe = g.members.get(&id).and_then(|m| m.target).filter(|(_, at)| at.elapsed() < FIGHT_FRESH).and_then(|(t, _)| w.npcs.get(&t)).filter(|n| !n.dead);
            let away = fights_close(class) && foe.is_some_and(|n| n.position_now().distance(&f.position) > 5.0);
            v.push(Sufferer {
                id,
                me: false,
                party: !g.alliance,
                distance,
                hp: self.hp_of(id),
                losing: f.recent_damage(),
                casts: aion_data::items::uses_mana(class),
                moves: away || COORD.is_fleeing(id) || self.area_hits_soon(id).is_some(),
                on,
            });
        }
        v
    }

    fn relief(&self, book: &SkillBook) -> Option<Relief> {
        if book.busy() {
            return None;
        }
        let who = self.sufferers();
        if who.is_empty() {
            return None;
        }
        let now = Instant::now();
        let left_alone = |id: u32, effect: u16| leaves_it(self.rescue.tries.get(&(id, effect)), now) || self.leaves_to_others(Kind::Cleanse, id);
        book.choose_cleanse(&self.purse(), &who, &left_alone)
    }

    /// A shield or the like for a member about to die.
    pub(super) fn protect_member(&self, book: &SkillBook, _ctx: &Context) -> Option<Choice> {
        self.protection(book)
    }

    fn protection(&self, book: &SkillBook) -> Option<Choice> {
        let w = &self.world;
        if w.dead || !self.in_party() || book.of_kind(Kind::Protect).next().is_none() {
            return None;
        }
        let lowest = self.lowest_hp();
        let foe = if let State::Attacking { target, .. } = self.state { Some(target) } else { None };
        let opening = lowest >= RAISE_HP
            && foe.is_some_and(|t| (self.toughness_of(t) == Toughness::Boss || self.siege_fighter(t)) && w.npcs.get(&t).is_some_and(|n| !n.dead && n.hp_percent >= OPENING_FROM));
        let mut hurt = usize::from(w.hp_percent() < GRACE_BELOW && w.recent_damage() > 0);
        let mut wards = Vec::new();
        for (id, class, distance) in self.members_here() {
            let Some(f) = w.friends.get(&id).filter(|f| !f.dead) else { continue };
            let hp = self.hp_of(id);
            hurt += usize::from(hp < GRACE_BELOW && distance <= GRACE_REACH && f.recent_damage() > 0);
            if self.leaves_to_others(Kind::Protect, id) {
                continue;
            }
            wards.push(Ward {
                id,
                me: false,
                distance,
                hp,
                hit: f.attacked_by.is_some_and(|(_, at)| at.elapsed() < HIT_LATELY),
                healer: heals(class),
                flees: COORD.is_fleeing(id),
                on: f.effects.iter().map(|e| e.skill).collect(),
            });
        }
        let on_me: Vec<u16> = w.effects.iter().map(|e| e.skill).collect();
        // (someone dying needs a heal now, not a better one next)
        let hurt = if lowest < DYING { 0 } else { hurt };
        let us = Plight { hp: w.hp_percent(), on_me: &on_me, opening, near: self.party_near().members, hurt };
        book.choose_protect(&self.purse(), &us, &wards).map(|(choice, _)| choice)
    }

    /// A debuff to take off somebody.
    pub(super) fn cleanse(&self, book: &SkillBook, _ctx: &Context) -> Option<Choice> {
        self.relief(book).map(|r| r.choice)
    }

    /// Somebody dead in reach to bring back.
    pub(super) fn raise_dead(&self, book: &SkillBook, _ctx: &Context) -> Option<Choice> {
        self.raise_choice(book, false)
    }

    /// A healer's turn, nobody about to die: what goes before the next heal. True when something went out.
    pub(super) fn aid_before_heals(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(book) = self.skills.as_ref() else { return Ok(false) };
        let in_a_hurry = matches!(self.state, State::Moving { goal: Goal::Flee { .. } | Goal::Dodge { .. } | Goal::Lure(_), .. });
        // (roots and damage over time wait for a turn without a heal: `cleanse`)
        let relief = self.relief(book).filter(|r| r.ailment <= Ailment::Helpless).map(|r| (Kind::Cleanse, r.choice));
        let aid = relief
            .or_else(|| self.protection(book).map(|c| (Kind::Protect, c)))
            .or_else(|| if in_a_hurry { None } else { self.raise_choice(book, false).map(|c| (Kind::Raise, c)) });
        let Some((kind, choice)) = aid else { return Ok(false) };
        self.cast_aid(s, kind, &choice)?;
        Ok(true)
    }

    /// Casts one of these outside of `try_skill`.
    fn cast_aid(&mut self, s: &Session, kind: Kind, choice: &Choice) -> Result<(), ClientError> {
        let whom = if let SkillTarget::Player(id) = choice.target { id } else { self.world.me };
        debug!(skill = choice.skill_id, name = choice.name, cast = choice.cast_ms, ?choice.target, who = %BotName(self.name_of(whom)), mp = self.world.stats.mp, ?kind, "cast");
        self.cast_aid_on(s, choice, whom)?;
        self.rescue_sent(kind, choice);
        Ok(())
    }

    pub(super) fn rescue_sent(&mut self, kind: Kind, choice: &Choice) {
        let (now, me) = (Instant::now(), self.world.me);
        let cast = Duration::from_millis(choice.cast_ms as u64);
        let mut whom = vec![if let SkillTarget::Player(id) = choice.target { id } else { me }];
        self.note_aid(whom[0], cast);
        let template = self.skills.as_ref().and_then(|b| b.special().chain(b.known()).find(|t| t.id == choice.skill_id));
        let for_all = template.is_some_and(|t| t.target_relation == "MYPARTY" && (t.resurrects || t.first_target == "ME"));
        match kind {
            Kind::Raise if for_all => {
                let more: Vec<u32> = self.fallen(false, RAISE_WALK).iter().filter(|f| f.body.party && f.body.id != whom[0]).map(|f| f.body.id).collect();
                whom.extend(more);
            }
            Kind::Cleanse => {
                let who: Vec<Sufferer> = self.sufferers().into_iter().filter(|s| s.id == whom[0] || (for_all && s.party)).collect();
                let on = who.iter().flat_map(|s| s.on.iter().map(move |(effect, _)| (s.id, *effect)));
                let tried: Vec<(u32, u16)> = on.filter(|(_, effect)| self.skills.as_ref().is_some_and(|b| b.cleans_off(choice.skill_id, *effect))).collect();
                for key in tried {
                    let t = self.rescue.tries.entry(key).or_insert((0, now));
                    *t = (t.0 + 1, now);
                }
            }
            _ => {}
        }
        let lasts = cast + if kind == Kind::Raise { RAISE_AFTER } else { Duration::from_secs(1) };
        for id in &whom {
            COORD.claim_aid(aid_of(kind), *id, me, lasts);
        }
        self.rescue.sent = Some(Sent { kind, whom, at: now, cast });
    }

    /// The server took our last cast.
    pub(super) fn aid_landed(&mut self) {
        let Some(sent) = self.rescue.sent.take() else { return };
        if sent.kind == Kind::Raise {
            let now = Instant::now();
            for id in sent.whom {
                info!(who = %BotName(self.name_of(id)), "offered a resurrection");
                self.rescue.raised.insert(id, now);
                self.rescue.leave.insert((Kind::Raise, id), now + RAISED_WAIT);
            }
        }
    }

    /// The server refused it, a hit broke it off, or nothing came of it.
    pub(super) fn aid_failed(&mut self, reason: Option<Refusal>) {
        let Some(sent) = self.rescue.sent.take() else { return };
        COORD.drop_aid(aid_of(sent.kind), self.world.me);
        let (raise, here) = (sent.kind == Kind::Raise, self.world.position);
        for id in sent.whom {
            let hidden = self.world.position_of(id).map(|at| at.distance(&here) * 0.5).filter(|d| raise && reason == Some(Refusal::Obstacle) && *d >= 3.0);
            if let Some(near) = hidden {
                self.rescue.hidden.insert(id, near);
            }
            self.rescue.leave.insert((sent.kind, id), Instant::now() + refused_wait(sent.kind, hidden.is_some(), reason));
            debug!(who = %BotName(self.name_of(id)), kind = ?sent.kind, ?reason, "no help for it");
        }
    }

    /// Every step, dead or alive.
    pub(super) fn rescue_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let (now, me) = (Instant::now(), self.world.me);
        if let State::Dead { since, revive_sent, res_taken } = &self.state {
            let (since, waits) = (*since, revive_sent.is_none() && res_taken.is_none());
            return self.lie_dead(s, since, waits);
        }
        self.rescue.risen = false;
        if std::mem::take(&mut self.rescue.fell) {
            COORD.rose(me);
        }
        if matches!(self.state, State::Moving { goal: Goal::Flee { .. }, .. }) {
            COORD.flees(me);
        }
        let over = self.rescue.sent.as_ref().is_some_and(|x| now.duration_since(x.at) >= x.cast + Duration::from_millis(300));
        if over && self.skills.as_ref().is_some_and(|b| !b.busy()) {
            self.aid_landed();
            self.aid_answered();
        }
        let friends = &self.world.friends;
        let plan = &mut self.rescue;
        plan.bodies.retain(|id, _| friends.get(id).is_some_and(|f| f.dead));
        for f in friends.values().filter(|f| f.dead) {
            plan.bodies.entry(f.object_id).or_insert(now);
        }
        plan.hidden.retain(|id, _| plan.bodies.contains_key(id));
        plan.leave.retain(|_, until| now < *until);
        let effects = &self.world.effects;
        plan.tries.retain(|(id, skill), _| {
            let on = if *id == me { Some(effects) } else { friends.get(id).map(|f| &f.effects) };
            on.is_some_and(|on| on.iter().any(|e| e.skill == *skill))
        });
        plan.raised.retain(|_, at| now.duration_since(*at) < RAISED_WAIT * 2);
        let up: Vec<u32> = plan.raised.keys().copied().filter(|id| friends.get(id).is_some_and(|f| !f.dead)).collect();
        for id in up {
            self.rescue.raised.remove(&id);
            self.rescue.leave.remove(&(Kind::Raise, id));
            info!(who = %BotName(self.name_of(id)), "back to life by our resurrection");
            // (the server takes everybody's selection off whoever comes back: the next heal has to select it again)
            if self.world.target == Some(id) {
                self.world.target = None;
            }
        }
        Ok(())
    }

    /// Dead: up again by a rebirth, or we say that we wait for somebody to raise us.
    fn lie_dead(&mut self, s: &Session, since: Instant, waits: bool) -> Result<(), ClientError> {
        let me = self.world.me;
        if waits && !self.world.can_rise {
            self.rescue.fell = true;
            COORD.fell(me, since);
            return Ok(());
        }
        if std::mem::take(&mut self.rescue.fell) {
            COORD.rose(me);
        }
        if !waits || self.rescue.risen {
            return Ok(());
        }
        let wait = if self.revives_at_kisk() { kisk::REVIVE_WAIT } else { RES_WAIT };
        let monsters = self.monsters_by(&self.world.position, false);
        if rises(since.elapsed(), wait, monsters) {
            info!(monsters, after = since.elapsed().as_secs(), "rising where we fell, by a rebirth");
            s.send(cm::revive(cm::revive_type::REBIRTH))?;
            self.rescue.risen = true;
            // (like a resurrection we took: `Resurrected` brings us back, and without it we are revived after all)
            if let State::Dead { res_taken, .. } = &mut self.state {
                *res_taken = Some(Instant::now());
            }
        }
        Ok(())
    }

    /// Out of fights (`choose_turn`): up to a dead member to bring it back. True when it acted.
    pub(super) fn raise_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some((range, cast)) = self.skills.as_ref().filter(|b| !b.busy()).and_then(|b| b.raise_reach()) else { return Ok(false) };
        if !self.nothing_on_us() || self.lowest_hp() < RAISE_HP {
            return Ok(false);
        }
        // (the group's fight first)
        let others = self.group_enemy().is_none();
        if let Some(choice) = self.skills.as_ref().and_then(|b| self.raise_choice(b, others)) {
            self.cast_aid(s, Kind::Raise, &choice)?;
            self.state = State::Idle { until: Instant::now() + Duration::from_millis(300) };
            return Ok(true);
        }
        let ready = self.skills.as_ref().is_some_and(|b| b.of_kind(Kind::Raise).any(|t| t.target_relation != "MYPARTY" && b.ready_to_cast(t.id)));
        if ready && self.mp_percent() >= RAISE_MANA && !self.world.held() {
            for f in self.fallen(others, RAISE_WALK + range) {
                if self.walk_to_body(s, &f, range, cast)? {
                    return Ok(true);
                }
            }
        }
        self.hand_step(s)
    }

    /// Towards a body, as far as our resurrection reaches it. True when we set out.
    fn walk_to_body(&mut self, s: &Session, f: &Fallen, range: f32, cast: Duration) -> Result<bool, ClientError> {
        let (id, me) = (f.body.id, self.world.position);
        let near = f.within.min(range - RAISE_NEARER);
        if f.body.distance <= near || f.body.among_monsters {
            return Ok(false);
        }
        let Some(nav) = self.nav_map() else { return Ok(false) };
        let Some(way) = nav.find_path([me.x, me.y, me.z], [f.at.x, f.at.y, f.at.z]) else { return Ok(false) };
        let points = along(&me, &way);
        let Some(end) = points.iter().position(|(at, _)| at.distance(&f.at) <= near) else { return Ok(false) };
        let (spot, walk) = points[end];
        let late = COORD.dead_for(id).is_some_and(|dead| !in_time(dead, walk, cast));
        if walk > RAISE_WALK || late || points[..=end].iter().any(|(at, _)| self.wakes_monsters(at)) || self.route_blocked(me, &way) {
            return Ok(false);
        }
        if !COORD.claim_aid(Aid::Raise, id, self.world.me, walk_time(walk) + cast + RAISE_AFTER) {
            return Ok(false);
        }
        debug!(who = %BotName(self.name_of(id)), distance = f.body.distance, walk, "to a body, to raise it");
        self.move_to(s, spot, 0.5, Goal::Rally)?;
        if self.on_the_way() {
            return Ok(true);
        }
        COORD.drop_aid(Aid::Raise, self.world.me);
        self.rescue.leave.insert((Kind::Raise, id), Instant::now() + REFUSED_WAIT);
        Ok(false)
    }

    /// Hand of Reincarnation for whoever needs it most, whenever it is ready and there is time. True when it went out.
    fn hand_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(book) = self.skills.as_ref().filter(|b| b.of_kind(Kind::Rebirth).any(|t| b.ready_to_cast(t.id))) else { return Ok(false) };
        if !self.calm_enough() || self.group_enemy().is_some() {
            return Ok(false);
        }
        let Some(data) = self.travel.as_ref().map(|t| &t.data) else { return Ok(false) };
        let now = Instant::now();
        let has = |on: &[Effect]| on.iter().any(|e| data.skills.get(e.skill).is_some_and(|t| t.rebirth.is_some()) && e.left(now).is_none_or(|l| l > REBIRTH_LEFT));
        let me = self.world.me;
        let (tank, healer) = (self.is_tank(me), heals(self.class_now()));
        let has_mine = has(&self.world.effects) || self.leaves_to_others(Kind::Rebirth, me);
        let mut heirs = vec![Heir { id: me, me: true, distance: 0.0, tank, healer, has: has_mine }];
        for (id, class, distance) in self.members_here() {
            let Some(f) = self.world.friends.get(&id).filter(|f| !f.dead) else { continue };
            if !self.leaves_to_others(Kind::Rebirth, id) {
                heirs.push(Heir { id, me: false, distance, tank: self.is_tank(id), healer: heals(class), has: has(&f.effects) });
            }
        }
        let range = book.of_kind(Kind::Rebirth).find_map(|t| t.range).unwrap_or(25.0);
        if heirs.iter().any(|h| h.tank && !h.has && h.distance > range && h.distance <= TANK_COMES) {
            return Ok(false);
        }
        let Some((choice, id)) = book.choose_rebirth(&self.purse(), &heirs) else { return Ok(false) };
        if !COORD.claim_aid(Aid::Rebirth, id, me, Duration::from_millis(choice.cast_ms as u64) + RAISE_AFTER) {
            return Ok(false);
        }
        self.cast_aid(s, Kind::Rebirth, &choice)?;
        self.state = State::Idle { until: now + Duration::from_millis(300) };
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn healers_come_back_first() {
        let f = |id, distance, healer, tank| Fallen {
            body: Body { id, party: true, distance, among_monsters: false },
            at: Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 },
            healer,
            tank,
            within: f32::INFINITY,
        };
        let v = in_raise_order(vec![f(1, 3.0, false, false), f(2, 9.0, false, true), f(3, 20.0, true, false), f(4, 2.0, false, false), f(5, 8.0, true, false)]);
        assert_eq!(v.iter().map(|f| f.body.id).collect::<Vec<_>>(), [5, 3, 2, 4, 1]);
    }

    #[test]
    fn a_raise_that_comes_in_time() {
        assert!(in_time(S(20), 0.0, S(6)) && in_time(S(28), 20.0, S(6)));
        assert!(in_time(S(52), -5.0, S(6)) && !in_time(S(53), 0.0, S(6)));
        assert!(!in_time(S(50), 30.0, S(6)));
    }

    #[test]
    fn up_again_once_the_monsters_left() {
        assert!(!rises(S(5), S(30), 0), "still falling");
        assert!(rises(S(7), S(30), 0) && !rises(S(20), S(30), 2));
        assert!(rises(S(28), S(30), 2), "better than where we are bound");
    }

    #[test]
    fn refused() {
        assert_eq!(refused_wait(Kind::Rebirth, false, Some(Refusal::Obstacle)), S(60));
        assert_eq!(refused_wait(Kind::Raise, false, Some(Refusal::Obstacle)), S(15));
        assert_eq!(refused_wait(Kind::Raise, true, Some(Refusal::Obstacle)), S(3));
        assert_eq!(refused_wait(Kind::Cleanse, false, None), S(3));
    }

    #[test]
    fn what_doesnt_come_off_stays() {
        let now = Instant::now();
        assert!(!leaves_it(None, now));
        assert!(leaves_it(Some(&(1, now)), now), "it may not show yet");
        assert!(!leaves_it(Some(&(2, now)), now + S(1)) && leaves_it(Some(&(3, now)), now + S(1)));
    }
}
