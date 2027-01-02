//! Elite packs and bosses: who starts a fight with a tough monster, and when.
//!
//! Tough = rated ELITE, HERO or LEGENDARY (`npc_templates.xml` `rating`) and not far below our
//! level; a boss = HERO or LEGENDARY. Every fight starts in `Bot::engage`, which asks
//! `pull_gate` first:
//! - a fight that is already on (the monster attacks us or a member, a member attacks it, it is
//!   hurt) is always joined: that is how the others assist whoever pulled, so the puller has the
//!   monster's attention first;
//! - nobody pulls a tough monster alone: a bot without a group leaves it be;
//! - a party of bots pulls when it is together and rested: every member on the map within
//!   `GATHERED` of the puller, alive, with enough HP (and the puller enough MP), a boss with
//!   three or more and nearly full. Until then the puller waits where it stands, which is the
//!   rest between pulls and the regrouping after a wipe (members revive at the instance's start
//!   and walk back). After `ELITE_WAIT` / `BOSS_WAIT` it pulls with whoever is there if they are
//!   enough, else leaves the monster be for a while (the target blacklist);
//! - in a party a player leads the player decides: bots assist, and pull what their own goals
//!   need without waiting.
//!
//! Who pulls: the party's puller, its best tank on the map (`pick_puller`: templar, gladiator,
//! warrior, chanter, …, healers last), the same choice on every bot. A member whose goal the
//! monster is calls the pull (`COORD.call_pull`), walks up to `STANDOFF` from it and waits; the
//! puller comes over (`pull_call_step`), the party gathers around it, and it starts the fight
//! when the gate above says so. The call carries the clock, so the wait is one wait for the
//! whole party. A puller that doesn't get there in time (`PULLER_GRACE` past the wait) is not
//! waited for: the caller decides for itself, as before.
//!
//! A pack is one pull: the monster and the aggressive ones standing with it (`pack_of`) come
//! together, so the toughest of them decides, and each tough one asks for one more member.
//!
//! A crowd of ordinary monsters that come together (`CROWD`: the target and who comes along where we fight
//! it from, `aggro::come_along`) is pulled like an elite from `CROWD_LEVEL` on: with the party gathered and
//! rested, a member for every two of them (2027-01-01: three or more attackers in half of the deaths).
//! Without a member on our map it is an ordinary fight (`aggro::too_many_at` has a say before).
//!
//! Healers (priests, clerics, artists, bards) stay `HEALER_RANGE` back in a tough fight and keep their mana
//! for heals below `HEALER_MANA` %. Waiting members sit (`rest`), and so do the others of the
//! party who are there when a pull is called, until they are rested.
//!
//! Fortress gates, guards and bosses (`abyss_type`) are the siege's business, not this.

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use tracing::{debug, info, warn};

use aion_client::World;
use aion_proto::game::types::Position;

use super::{aggro, Bot, Goal, State, PACK_RADIUS};
use crate::coord::COORD;
use crate::quests::{EASY_BELOW, PARTY_MIN};

/// Members within this distance of the puller are with it.
const GATHERED: f32 = 25.0;
/// Where the party waits for a pull: this far from the monster, outside its aggro range.
const STANDOFF: f32 = 20.0;
/// A puller farther away than this isn't asked to come.
const PULLER_REACH: f32 = 150.0;
/// How long past the wait a caller gives the puller before it decides for itself.
const PULLER_GRACE: Duration = Duration::from_secs(15);
/// The most monsters counted as one pack, and the most members a pack asks for.
const PACK_MAX: usize = 6;
const PACK_PARTY_MAX: usize = 4;
/// This many ordinary monsters at once are a party's pull, from this level.
const CROWD: usize = 3;
const CROWD_LEVEL: u8 = 40;
/// How far healers stay from a tough monster.
const HEALER_RANGE: f32 = 20.0;
/// Below this much mana (%) a healer in a tough fight only heals.
const HEALER_MANA: u32 = 40;
/// Waiting for a pull below this (HP or MP %): sit down.
const SIT_BELOW: u32 = 98;
/// How long the puller waits for the party to gather and rest.
const ELITE_WAIT: Duration = Duration::from_secs(60);
const BOSS_WAIT: Duration = Duration::from_secs(150);
/// HP the party needs for an elite pull (%): the puller, each member.
const ELITE_HP: (u32, u32) = (70, 60);
/// … and for a boss, with the puller's MP.
const BOSS_HP: (u32, u32) = (90, 85);
const BOSS_MP: u32 = 70;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Toughness {
    Normal,
    Elite,
    Boss,
}

/// From the template's rating and level against ours.
pub(super) fn toughness(rating: &str, npc_level: u8, my_level: u8) -> Toughness {
    if npc_level.saturating_add(EASY_BELOW) <= my_level {
        return Toughness::Normal;
    }
    match rating {
        "ELITE" => Toughness::Elite,
        "HERO" | "LEGENDARY" => Toughness::Boss,
        _ => Toughness::Normal,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Tank,
    Healer,
    Other,
}

/// By class id (`quests::class_name`'s order).
pub(super) fn role_of(class_id: u32) -> Role {
    match class_id {
        0..=2 => Role::Tank,
        9 | 10 | 15 | 16 => Role::Healer,
        _ => Role::Other,
    }
}

/// Who should take the first hit: lower is better. Plate and shields first, then chain, the
/// other melee classes, ranged ones, casters, and healers last.
pub(super) fn pull_rank(class_id: u32) -> u8 {
    match class_id {
        2 => 0,           // templar
        1 => 1,           // gladiator
        0 => 2,           // warrior
        11 => 3,          // chanter
        4 | 3 => 4,       // assassin, scout
        13 => 5,          // aethertech
        5 | 14 | 12 => 6, // ranger, gunner, engineer
        7 | 8 | 6 => 8,   // sorcerer, spiritmaster, mage
        _ => 9,           // cleric, priest, bard, artist
    }
}

/// The party's puller among `(object id, class id)`: the best rank, the lowest object id among
/// equals, so every member picks the same one.
pub(super) fn pick_puller(members: &[(u32, u32)]) -> Option<u32> {
    members.iter().min_by_key(|(id, class)| (pull_rank(*class), *id)).map(|(id, _)| *id)
}

/// The monster and the live aggressive ones standing with it (within `PACK_RADIUS` of one
/// another, at most `PACK_MAX`): they come together.
pub(super) fn pack_of(world: &World, id: u32) -> Vec<u32> {
    let mut pack = vec![id];
    let mut next = 0;
    while next < pack.len() && pack.len() < PACK_MAX {
        let Some(at) = world.npcs.get(&pack[next]).map(|n| n.position) else { break };
        next += 1;
        let mut more: Vec<u32> = world
            .npcs
            .values()
            .filter(|n| n.info.creature_type == 8 && !n.dead && n.hp_percent > 0 && n.position.distance(&at) <= PACK_RADIUS && !pack.contains(&n.info.object_id))
            .map(|n| n.info.object_id)
            .collect();
        more.sort_unstable();
        more.truncate(PACK_MAX - pack.len());
        pack.extend(more);
    }
    pack
}

/// How a healer fights a tough monster: from how far, and whether it still attacks with skills.
pub(super) fn healer_stance(longest_attack: Option<f32>, usual: f32, mp_percent: u32) -> (f32, bool) {
    let range = longest_attack.map_or(HEALER_RANGE, |r| HEALER_RANGE.min(r - 2.0)).max(usual);
    (range, mp_percent >= HEALER_MANA)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pull {
    Go,
    Wait,
    /// Leave the monster be.
    Skip,
}

/// The party as the puller sees it (members on its map, not the puller).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PartyNow {
    /// Members online on our map.
    pub expected: usize,
    /// Of those, alive and within `GATHERED`.
    pub near: usize,
    /// The lowest HP % among the near ones (100 with none).
    pub lowest_hp: u32,
    pub my_hp: u32,
    pub my_mp: u32,
    pub player_led: bool,
}

/// A crowd of `coming` ordinary monsters: how many elites it counts for; `None`: no crowd, below `CROWD_LEVEL`, or
/// nobody of our party (`members` on our map) to wait for.
fn crowd_count(tough: Toughness, coming: usize, level: u8, members: usize) -> Option<usize> {
    (tough == Toughness::Normal && coming >= CROWD && level >= CROWD_LEVEL && members > 0).then_some(coming / 2)
}

/// How long the party is waited for.
fn wait_for(tough: Toughness) -> Duration {
    if tough == Toughness::Boss { BOSS_WAIT } else { ELITE_WAIT }
}

/// Whether to start a fight with a pack nobody fights yet: its toughest monster's kind, and how
/// many tough ones it has.
pub(super) fn pull_decision(tough: Toughness, tough_count: usize, party: Option<PartyNow>, waited: Duration) -> Pull {
    let (boss, wait, (my_hp, their_hp)) = match tough {
        Toughness::Normal => return Pull::Go,
        Toughness::Elite => (false, ELITE_WAIT, ELITE_HP),
        Toughness::Boss => (true, BOSS_WAIT, BOSS_HP),
    };
    let Some(p) = party else { return Pull::Skip };
    if p.player_led {
        return Pull::Go;
    }
    let needed = (tough_count + 1).clamp(2, PACK_PARTY_MAX).max(if boss { PARTY_MIN } else { 2 });
    let enough = p.near + 1 >= needed;
    let rested = p.my_hp >= my_hp && p.lowest_hp >= their_hp && (!boss || p.my_mp >= BOSS_MP);
    if enough && rested && p.near >= p.expected {
        Pull::Go
    } else if waited < wait {
        Pull::Wait
    } else if enough && p.my_hp >= my_hp {
        // whoever is here, as they are
        Pull::Go
    } else {
        Pull::Skip
    }
}

/// What a member who isn't the party's puller does about a pull nobody started: wait for the
/// puller until `PULLER_GRACE` past the party's wait, then decide for itself.
pub(super) fn caller_decision(tough: Toughness, tough_count: usize, party: Option<PartyNow>, waited: Duration) -> Pull {
    if waited < wait_for(tough) + PULLER_GRACE {
        Pull::Wait
    } else {
        pull_decision(tough, tough_count, party, waited)
    }
}

#[derive(Debug, Default)]
pub(super) struct PullPlan {
    /// The pull (pack key) we wait for, since.
    waiting: Option<(u32, Instant)>,
    /// `--elite-first`: this bot hunts the nearest elite of its level with its party.
    pub(super) elite_first: bool,
    /// … and the spawn points it found nothing at.
    elite_seen: Vec<Position>,
}

impl PullPlan {
    pub(super) fn new(elite_first: bool) -> Self {
        Self { elite_first, ..Default::default() }
    }
}

impl Bot<'_> {
    pub(super) fn toughness_of(&self, id: u32) -> Toughness {
        let Some(npc) = self.world.npcs.get(&id) else { return Toughness::Normal };
        let Some(t) = self.travel.as_ref().and_then(|t| t.data.quests.npc(npc.info.template_id)) else { return Toughness::Normal };
        // (the guards of some upper fortresses have no type)
        if !t.abyss_type.is_empty() || self.siege_fighter(id) {
            return Toughness::Normal;
        }
        toughness(&t.rating, npc.info.level, self.my_level())
    }

    /// The pack's toughest kind, and how many tough monsters it has.
    fn pack_toughness(&self, pack: &[u32]) -> (Toughness, usize) {
        let kinds: Vec<Toughness> = pack.iter().map(|&m| self.toughness_of(m)).collect();
        (kinds.iter().copied().max().unwrap_or(Toughness::Normal), kinds.iter().filter(|k| **k != Toughness::Normal).count())
    }

    /// The fight with it is on already: it is hurt, hits us or a member, or a member is at it.
    fn fight_is_on(&self, id: u32) -> bool {
        self.world.npcs.get(&id).is_some_and(|n| n.hp_percent < 100)
            || self.world.attacked_by.is_some_and(|(n, at)| n == id && at.elapsed() < super::FIGHT_FRESH)
            || self.member_fights(id)
    }

    /// A member of our group is at `id`, or `id` at a member.
    pub(super) fn member_fights(&self, id: u32) -> bool {
        let fresh = |t: &Option<(u32, Instant)>| t.is_some_and(|(n, at)| n == id && at.elapsed() < super::FIGHT_FRESH);
        self.world.group.as_ref().is_some_and(|g| g.members.values().any(|m| fresh(&m.attacked_by) || fresh(&m.target)))
    }

    pub(super) fn mp_percent(&self) -> u32 {
        if self.world.stats.max_mp == 0 { 100 } else { self.world.stats.mp * 100 / self.world.stats.max_mp }
    }

    fn party_now(&self) -> Option<PartyNow> {
        let g = self.world.group.as_ref()?;
        let here = self.world.position;
        let on_map: Vec<_> = g.members.values().filter(|m| m.online && m.info.map_id == self.world.world_id).collect();
        let near: Vec<_> = on_map.iter().filter(|m| m.info.hp > 0 && m.info.position.distance(&here) <= GATHERED).collect();
        Some(PartyNow {
            expected: on_map.len(),
            near: near.len(),
            lowest_hp: near.iter().map(|m| m.hp_percent()).min().unwrap_or(100),
            my_hp: self.world.hp_percent(),
            my_mp: self.mp_percent(),
            player_led: self.player_led(),
        })
    }

    /// The party's puller: the best tank among its bots alive on our map and not too far off,
    /// us included. `None` without a group.
    pub(super) fn puller(&self) -> Option<u32> {
        let g = self.world.group.as_ref()?;
        let here = self.world.position;
        let mut members: Vec<(u32, u32)> = g
            .members
            .values()
            .filter(|m| m.online && m.info.hp > 0 && m.info.map_id == self.world.world_id && m.info.position.distance(&here) <= PULLER_REACH)
            .filter(|m| COORD.is_bot(g.id, m.info.object_id) && !COORD.away(g.id, m.info.object_id))
            .map(|m| (m.info.object_id, m.info.class_id as u32))
            .collect();
        if !self.world.dead {
            members.push((self.world.me, self.class_now()));
        }
        pick_puller(&members)
    }

    /// A healer of a party, facing a tough monster: the distance it keeps and whether it still
    /// attacks with skills. `None` for everyone else.
    pub(super) fn healer_stance_at(&self, id: u32) -> Option<(f32, bool)> {
        if self.world.group.is_none() || role_of(self.class_now()) != Role::Healer || !self.skills.as_ref().is_some_and(|b| b.has_friend_heal()) {
            return None;
        }
        if !self.siege_fighter(id) && self.pack_toughness(&pack_of(&self.world, id)).0 == Toughness::Normal {
            return None;
        }
        Some(healer_stance(self.skills.as_ref().and_then(|b| b.preferred_range()), self.engage_range(), self.mp_percent()))
    }

    /// The distance we fight `id` from: `engage_range`, healers farther back from tough monsters.
    pub(super) fn engage_range_for(&self, id: u32) -> f32 {
        // (a melee class past its opener: right up to it)
        let usual = || if self.opened_on(id) { self.attack_range() * 0.7 } else { self.engage_range() };
        self.healer_stance_at(id).map_or_else(usual, |(range, _)| range)
    }

    /// Asked by `engage` before a fight starts.
    pub(super) fn pull_gate(&mut self, id: u32, at: Position) -> Pull {
        let mut pack = pack_of(&self.world, id);
        // (of the pack alone: which friends hear us depends on where we stand, and changes as they walk)
        let key = pack.iter().copied().min().unwrap_or(id);
        // (nor is a friend in a fight of its own, with a stranger say, this pack's fight)
        let fight_on = pack.iter().any(|&m| self.fight_is_on(m));
        let party = self.party_now();
        let (mut tough, mut count) = (Toughness::Normal, 0);
        if !fight_on {
            let engage = self.engage_range_for(id);
            let stand = self.pull_point(id, engage).unwrap_or_else(|| aggro::approach(at, self.world.position, engage));
            let friends = self.friends_called(id, &stand);
            pack.extend(friends.into_iter().filter(|f| !pack.contains(f)).collect::<Vec<_>>());
            (tough, count) = self.pack_toughness(&pack);
            let members = party.filter(|p| !p.player_led && !self.siege_fighter(id)).map_or(0, |p| p.expected);
            // (not the whole pack: some of it may neither see us there nor help the target)
            if let Some(n) = crowd_count(tough, 1 + self.come_along(id, &stand).len(), self.my_level(), members) {
                (tough, count) = (Toughness::Elite, n);
            }
        }
        if tough == Toughness::Normal {
            self.pulls.waiting = None;
            // a call for this pack is over too: resting members kept it alive past the fight, and
            // every later call waited behind it (TODO 34.29)
            if let Some(group) = self.world.group.as_ref().map(|g| g.id) {
                COORD.end_pull(group, key, false);
            }
            return Pull::Go;
        }
        let mut toughs: Vec<u32> = pack.iter().copied().filter(|&m| self.toughness_of(m) != Toughness::Normal).collect();
        if toughs.is_empty() {
            toughs.clone_from(&pack);
        }
        if self.guide_wants(id, &toughs) {
            info!(target = id, ?tough, pack = pack.len(), "pulling: a step of the guide");
            self.pulls.waiting = None;
            return Pull::Go;
        }
        let now = Instant::now();
        let first = self.pulls.waiting.is_none_or(|(k, _)| k != key);
        let mut since = match self.pulls.waiting {
            Some((k, since)) if k == key => since,
            _ => now,
        };
        // a party of bots: one clock for all of it (the call's), and its puller starts the fight
        let bots = self.world.group.as_ref().filter(|_| party.is_some_and(|p| !p.player_led)).map(|g| g.id);
        let mut by_puller = true;
        if let Some(group) = bots {
            match COORD.call_pull(group, key, id, self.world.world_id, at) {
                None => {
                    debug!(target = id, ?tough, "a tough monster the party left be");
                    self.pulls.waiting = None;
                    return Pull::Skip;
                }
                // another pull is called: that one first
                Some(c) if c.key != key => {
                    self.pulls.waiting = Some((key, since));
                    return Pull::Wait;
                }
                Some(c) => since = c.since,
            }
            by_puller = self.puller() == Some(self.world.me);
        }
        let waited = now.duration_since(since);
        let decision = if by_puller { pull_decision(tough, count, party, waited) } else { caller_decision(tough, count, party, waited) };
        match decision {
            Pull::Wait => {
                if first {
                    info!(target = id, ?tough, pack = pack.len(), ?party, puller = by_puller, "a tough monster: waiting for the party to gather and rest");
                }
                self.pulls.waiting = Some((key, since));
            }
            Pull::Go => {
                info!(target = id, ?tough, pack = pack.len(), ?party, puller = by_puller, waited_s = waited.as_secs(), "pulling");
                crate::stats::Stats::inc(&self.stats.pulls);
                self.pulls.waiting = None;
            }
            Pull::Skip => {
                debug!(target = id, ?tough, pack = pack.len(), ?party, "a tough monster and no party for it: leaving it be");
                self.pulls.waiting = None;
            }
        }
        if let (Some(group), true) = (bots, decision != Pull::Wait) {
            COORD.end_pull(group, key, decision == Pull::Skip);
            if decision == Pull::Skip {
                // (the next one of the same crowd may have another key: no second wait for it)
                COORD.skip_pulls(group, &pack);
            }
        }
        decision
    }

    /// Waiting for a pull: up to `STANDOFF` from the monster, no closer, sitting until rested.
    pub(super) fn hold_for_pull(&mut self, s: &Session, at: Position) -> Result<(), ClientError> {
        if at.distance(&self.world.position) > STANDOFF + 3.0 {
            self.move_to(s, at, STANDOFF, Goal::Rally)?;
            if self.on_the_way() {
                return Ok(());
            }
        }
        self.stop_moving(s)?;
        if self.world.hp_percent() < SIT_BELOW || self.mp_percent() < SIT_BELOW {
            self.sit_down(s)?;
        }
        self.state = State::Idle { until: Instant::now() + Duration::from_secs(2) };
        Ok(())
    }

    /// The puller's turn when a member called a pull: go there and start it (through the gate).
    /// Returns true when it took the turn.
    pub(super) fn pull_call_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        let Some(group) = self.world.group.as_ref().map(|g| g.id) else { return Ok(false) };
        if self.player_led() {
            return Ok(false);
        }
        let Some(call) = COORD.pull_call(group) else { return Ok(false) };
        if call.map != self.world.world_id || self.blacklisted(call.target) {
            return Ok(false);
        }
        if self.puller() != Some(self.world.me) {
            // the others, when they are with the party there: rested before it starts
            let low = self.world.hp_percent() < SIT_BELOW || self.mp_percent() < SIT_BELOW;
            let there = call.at.distance(&self.world.position) <= STANDOFF + GATHERED;
            if low && there && !self.world.flying {
                COORD.keep_pull(group, call.key);
                self.stop_moving(s)?;
                self.sit_down(s)?;
                self.state = State::Idle { until: Instant::now() + Duration::from_secs(2) };
                return Ok(self.sitting());
            }
            return Ok(false);
        }
        match self.world.npcs.get(&call.target).map(|n| (n.position, n.dead || n.hp_percent == 0)) {
            Some((at, false)) => {
                self.engage(s, call.target, at)?;
                Ok(true)
            }
            Some((_, true)) => {
                COORD.end_pull(group, call.key, false);
                Ok(false)
            }
            // not in sight yet: towards where it stood
            None if call.at.distance(&self.world.position) > STANDOFF + 3.0 => {
                debug!(target = call.target, "a pull was called: going there");
                self.move_to(s, call.at, STANDOFF, Goal::Rally)?;
                Ok(self.on_the_way())
            }
            None => Ok(false),
        }
    }

    /// `--elite-first`: with a group, the first bot goes for the nearest ELITE of its level on
    /// the map (the party's puller then pulls it). Returns true when it took the turn.
    pub(super) fn elite_first_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if !self.pulls.elite_first || self.world.group.is_none() || self.guide.is_some() {
            return Ok(false);
        }
        let level = self.my_level();
        let fits = |l: u8| l <= level.saturating_add(1) && l.saturating_add(3) >= level;
        let here = self.world.position;
        // one in sight: fight it
        let seen = self
            .world
            .npcs
            .values()
            .filter(|n| n.info.is_attackable() && !n.dead && n.hp_percent > 0 && fits(n.info.level) && !self.blacklisted(n.info.object_id))
            .filter(|n| self.toughness_of(n.info.object_id) == Toughness::Elite)
            .min_by(|a, b| a.position.distance(&here).total_cmp(&b.position.distance(&here)))
            .map(|n| (n.info.object_id, n.position));
        if let Some((id, at)) = seen {
            self.engage(s, id, at)?;
            return Ok(true);
        }
        // else to the nearest spawn point of one that we haven't been to
        let Some(data) = self.travel.as_ref().map(|t| t.data.clone()) else { return Ok(false) };
        let map = self.world.world_id;
        let visited = &self.pulls.elite_seen;
        let spot = data
            .quests
            .spawns
            .iter()
            .filter(|(npc, _)| data.quests.npc(**npc).is_some_and(|t| t.monster && t.rating == "ELITE" && t.abyss_type.is_empty() && fits(t.level)))
            .flat_map(|(_, spots)| spots.iter().filter(|p| p.map_id == map).map(|p| Position { x: p.x, y: p.y, z: p.z, heading: 0 }))
            .filter(|p| !visited.iter().any(|v| v.distance(p) < 30.0))
            .min_by(|a, b| a.distance(&here).total_cmp(&b.distance(&here)));
        let Some(spot) = spot else {
            warn!(level, map, "--elite-first: no elite of our level left to look for on this map");
            self.pulls.elite_first = false;
            return Ok(false);
        };
        if spot.distance(&here) <= STANDOFF + 5.0 {
            self.pulls.elite_seen.push(spot);
            return Ok(false);
        }
        info!(distance = spot.distance(&here) as u32, "--elite-first: to an elite's spawn point");
        self.move_to(s, spot, STANDOFF, Goal::Rally)?;
        if !self.on_the_way() {
            self.pulls.elite_seen.push(spot);
        }
        Ok(self.on_the_way())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(expected: usize, near: usize, lowest_hp: u32, my_hp: u32, my_mp: u32) -> Option<PartyNow> {
        Some(PartyNow { expected, near, lowest_hp, my_hp, my_mp, player_led: false })
    }

    #[test]
    fn what_is_tough() {
        assert_eq!(toughness("NORMAL", 30, 30), Toughness::Normal);
        assert_eq!(toughness("ELITE", 30, 30), Toughness::Elite);
        assert_eq!(toughness("HERO", 30, 30), Toughness::Boss);
        assert_eq!(toughness("LEGENDARY", 32, 30), Toughness::Boss);
        // far below us: like any monster
        assert_eq!(toughness("ELITE", 24, 30), Toughness::Normal);
        assert_eq!(toughness("ELITE", 25, 30), Toughness::Elite);
    }

    #[test]
    fn when_to_pull() {
        let s = Duration::from_secs;
        assert_eq!(pull_decision(Toughness::Normal, 1, None, s(0)), Pull::Go);
        // nobody pulls alone
        assert_eq!(pull_decision(Toughness::Elite, 1, None, s(0)), Pull::Skip);
        // an elite: a pair is enough, together and rested
        assert_eq!(pull_decision(Toughness::Elite, 1, party(1, 1, 90, 90, 50), s(0)), Pull::Go);
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 1, 90, 90, 50), s(10)), Pull::Wait, "a member is on the way");
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 2, 40, 90, 50), s(10)), Pull::Wait, "a member is hurt");
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 2, 90, 50, 50), s(10)), Pull::Wait, "we are hurt");
        // the wait is over: with whoever is here, if we are fit ourselves
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 1, 40, 90, 50), ELITE_WAIT), Pull::Go);
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 0, 100, 90, 50), ELITE_WAIT), Pull::Skip);
        assert_eq!(pull_decision(Toughness::Elite, 1, party(2, 2, 90, 50, 50), ELITE_WAIT), Pull::Skip);
        // a boss: three or more, nearly full, mana too
        assert_eq!(pull_decision(Toughness::Boss, 1, party(1, 1, 100, 100, 100), s(0)), Pull::Wait);
        assert_eq!(pull_decision(Toughness::Boss, 1, party(1, 1, 100, 100, 100), BOSS_WAIT), Pull::Skip);
        assert_eq!(pull_decision(Toughness::Boss, 1, party(2, 2, 100, 100, 100), s(0)), Pull::Go);
        assert_eq!(pull_decision(Toughness::Boss, 1, party(2, 2, 100, 100, 40), s(0)), Pull::Wait);
        assert_eq!(pull_decision(Toughness::Boss, 1, party(2, 2, 80, 100, 100), s(0)), Pull::Wait);
        // a player's party: the player decides
        let led = Some(PartyNow { player_led: true, ..party(3, 0, 100, 20, 0).unwrap() });
        assert_eq!(pull_decision(Toughness::Boss, 1, led, s(0)), Pull::Go);
    }

    #[test]
    fn a_pack_asks_for_more() {
        let s = Duration::from_secs;
        // two elites together: three of us; three or more: four at most
        assert_eq!(pull_decision(Toughness::Elite, 2, party(1, 1, 90, 90, 50), s(0)), Pull::Wait);
        assert_eq!(pull_decision(Toughness::Elite, 2, party(1, 1, 90, 90, 50), ELITE_WAIT), Pull::Skip);
        assert_eq!(pull_decision(Toughness::Elite, 2, party(2, 2, 90, 90, 50), s(0)), Pull::Go);
        assert_eq!(pull_decision(Toughness::Elite, 5, party(3, 3, 90, 90, 50), s(0)), Pull::Go);
        // a boss with an elite at its side still takes the boss's three
        assert_eq!(pull_decision(Toughness::Boss, 2, party(2, 2, 100, 100, 100), s(0)), Pull::Go);
    }

    #[test]
    fn who_pulls() {
        // templar before gladiator before warrior before chanter, healers last
        assert_eq!(pick_puller(&[(5, 10), (9, 1), (7, 2), (3, 11)]), Some(7));
        assert_eq!(pick_puller(&[(5, 10), (9, 1), (3, 11)]), Some(9));
        assert_eq!(pick_puller(&[(5, 10), (3, 11), (4, 7)]), Some(3));
        assert_eq!(pick_puller(&[(5, 10), (4, 7)]), Some(4));
        assert_eq!(pick_puller(&[(5, 10), (2, 9)]), Some(2));
        // equals: the lowest object id, whatever the order
        assert_eq!(pick_puller(&[(8, 1), (6, 1)]), Some(6));
        assert_eq!(pick_puller(&[(6, 1), (8, 1)]), Some(6));
        assert_eq!(pick_puller(&[]), None);
        assert_eq!((role_of(2), role_of(10), role_of(16), role_of(11), role_of(7)), (Role::Tank, Role::Healer, Role::Healer, Role::Other, Role::Other));
    }

    #[test]
    fn callers_wait_for_the_puller() {
        let s = Duration::from_secs;
        let ready = party(2, 2, 100, 100, 100);
        // everyone is here and rested, and still the puller starts it
        assert_eq!(caller_decision(Toughness::Elite, 1, ready, s(0)), Pull::Wait);
        assert_eq!(caller_decision(Toughness::Elite, 1, ready, ELITE_WAIT), Pull::Wait);
        // it never did: on our own, if we are enough
        assert_eq!(caller_decision(Toughness::Elite, 1, ready, ELITE_WAIT + PULLER_GRACE), Pull::Go);
        assert_eq!(caller_decision(Toughness::Elite, 1, party(2, 0, 100, 100, 100), ELITE_WAIT + PULLER_GRACE), Pull::Skip);
        assert_eq!(caller_decision(Toughness::Boss, 1, ready, ELITE_WAIT + PULLER_GRACE), Pull::Wait);
    }

    /// Three ordinary monsters at once want two of us, four to five three, six and more four.
    #[test]
    fn crowds_are_a_partys_pull() {
        assert_eq!([2, 3, 4, 6].map(|n| crowd_count(Toughness::Normal, n, 48, 1)), [None, Some(1), Some(2), Some(3)]);
        assert_eq!(crowd_count(Toughness::Normal, 5, 39, 1), None);
        assert_eq!(crowd_count(Toughness::Normal, 5, 48, 0), None, "the rest of the group is on another map");
        assert_eq!(crowd_count(Toughness::Elite, 5, 48, 1), None, "elites have their own rule");
        let party = |near| Some(PartyNow { expected: 5, near, lowest_hp: 90, my_hp: 90, my_mp: 90, player_led: false });
        let waited = ELITE_WAIT;
        assert_eq!(pull_decision(Toughness::Elite, crowd_count(Toughness::Normal, 6, 48, 5).unwrap(), party(3), waited), Pull::Go);
        assert_eq!(pull_decision(Toughness::Elite, crowd_count(Toughness::Normal, 6, 48, 5).unwrap(), party(2), waited), Pull::Skip);
    }

    #[test]
    fn healers_stay_back() {
        // 25 m spells: 20 m away; short ones: just inside them; never closer than usual
        assert_eq!(healer_stance(Some(25.0), 15.0, 80), (20.0, true));
        assert_eq!(healer_stance(Some(15.0), 12.0, 80), (13.0, true));
        assert_eq!(healer_stance(Some(15.0), 14.0, 80).0, 14.0);
        assert_eq!(healer_stance(None, 1.4, 80).0, 20.0);
        // low on mana: heals only
        assert!(!healer_stance(Some(25.0), 15.0, 39).1 && healer_stance(Some(25.0), 15.0, 40).1);
    }

    #[test]
    fn packs() {
        use aion_proto::game::sm::NpcInfo;
        let mut world = World::default();
        let mut add = |id: u32, x: f32, aggressive: bool| {
            let position = Position { x, y: 0.0, z: 0.0, heading: 0 };
            let info = NpcInfo { object_id: id, template_id: 1, creature_type: if aggressive { 8 } else { 2 }, state: 0, position, hp_percent: 100, max_hp: 100, level: 10, player: false, creator: 0, speed: 0.0, attack_speed: 0 };
            world.npcs.insert(id, aion_client::world::Npc { info, position, destination: None, target: None, hp_percent: 100, dead: false, lootable: false, abnormals: 0, effects: Vec::new(), moved: Instant::now(), seen: Instant::now() });
        };
        add(1, 0.0, true);
        add(2, 6.0, true);
        // (a chain: 3 is within reach of 2, not of 1)
        add(3, 12.0, true);
        add(4, 3.0, false);
        add(5, 40.0, true);
        assert_eq!(pack_of(&world, 1), vec![1, 2, 3]);
        assert_eq!(pack_of(&world, 5), vec![5]);
        // a peaceful target still brings the aggressive ones around it
        assert_eq!(pack_of(&world, 4), vec![4, 1, 2, 3]);
        assert_eq!(pack_of(&world, 99), vec![99]);
    }
}
