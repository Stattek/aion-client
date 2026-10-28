//! One bot: connect, make sure a character exists, enter the world and play.

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aion_client::movement::{approach_point, Mover, RUN_SPEED};
use aion_client::{ClientError, Identity, Session, World, WorldEvent};
use aion_proto::game::cm;
use aion_proto::game::sm::PlayMovie;
use aion_proto::game::types::{Gender, Position, Race, StartClass};
use rand::Rng;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::stats::Stats;
use crate::{Args, Behavior, RaceChoice};

const MAP_LOAD: Duration = Duration::from_secs(3);
const HUNT_RADIUS: f32 = 30.0;
const WANDER_RADIUS: f32 = 15.0;
const TARGET_TIMEOUT: Duration = Duration::from_secs(60);
const BLACKLIST_FOR: Duration = Duration::from_secs(120);
/// Run time before a bot gives up waiting for the server to answer a revive.
const REVIVE_RETRY: Duration = Duration::from_secs(30);

pub async fn run(args: Arc<Args>, index: u32, stats: Arc<Stats>, mut stop: watch::Receiver<bool>) {
    let identity = Identity::for_bot(&args.prefix, index, &args.password);
    loop {
        let result = session(&args, index, identity.clone(), &stats, &mut stop).await;
        match &result {
            Ok(()) => return,
            Err(e) => warn!(account = %identity.account, "bot stopped: {e}"),
        }
        if *stop.borrow() || !args.reconnect {
            return;
        }
        // the login server keeps a play key alive for a while after a dropped game connection
        let wait = if matches!(result, Err(ClientError::LoginFailed(ref m)) if m.contains("reason 7")) { 60 } else { 10 };
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
            _ = stop.changed() => return,
        }
    }
}

/// Character name for bot `index`: "Bot" + the index in base 26 letters (names are [a-zA-Z]{2,16}).
fn character_name(index: u32, attempt: u32) -> String {
    let mut n = index;
    let mut letters = String::new();
    loop {
        letters.insert(0, (b'a' + (n % 26) as u8) as char);
        n /= 26;
        if n == 0 {
            break;
        }
    }
    let suffix: String = (0..attempt).map(|i| (b'a' + ((index + i * 7) % 26) as u8) as char).collect();
    format!("Bot{letters}{suffix}")
}

async fn session(
    args: &Args,
    index: u32,
    identity: Identity,
    stats: &Stats,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), ClientError> {
    let account = identity.account.clone();
    let mut s = match Session::connect(&args.login, identity, args.server).await {
        Ok(s) => s,
        Err(e) => {
            Stats::inc(&stats.login_failures);
            return Err(e);
        }
    };
    Stats::inc(&stats.logins);

    let character = match s.characters.iter().find(|c| c.deletion_time == 0).cloned() {
        Some(c) => c,
        None => {
            let race = match args.race {
                RaceChoice::Elyos => Race::Elyos,
                RaceChoice::Asmodian => Race::Asmodian,
                RaceChoice::Mixed if index % 2 == 0 => Race::Elyos,
                RaceChoice::Mixed => Race::Asmodian,
            };
            let mut created = None;
            for attempt in 0..4 {
                let name = character_name(index, attempt);
                match s.create_character(&name, Gender::Male, race, StartClass::Warrior).await {
                    Ok(c) => {
                        info!(%account, name, "created character");
                        created = Some(c);
                        break;
                    }
                    Err(e) => warn!(%account, name, "character creation failed: {e}"),
                }
            }
            created.ok_or_else(|| ClientError::LoginFailed("could not create a character".into()))?
        }
    };

    let (world_id, spawn) = s.enter_world(character.object_id, MAP_LOAD).await?;
    stats.in_world.fetch_add(1, Relaxed);
    let result = play(args, &mut s, World::new(character.object_id, world_id, spawn), stats, stop).await;
    stats.in_world.fetch_sub(1, Relaxed);
    match result {
        Ok(()) => {
            info!(%account, "logging out");
            s.quit(false).await
        }
        Err(e) => {
            Stats::inc(&stats.disconnects);
            Err(e)
        }
    }
}

#[derive(Debug)]
enum Goal {
    Attack(u32),
    Loot(u32),
    Wander,
}

#[derive(Debug)]
enum State {
    Idle { until: Instant },
    Moving { mover: Mover, goal: Goal },
    Attacking { target: u32, since: Instant, next_hit: Instant },
    Looting { corpse: u32, since: Instant },
    Dead { since: Instant, revive_sent: Option<Instant> },
}

struct Bot<'a> {
    behavior: Behavior,
    world: World,
    home: Position,
    state: State,
    attack_no: u8,
    blacklist: HashMap<u32, Instant>,
    /// SM_ATTACK_RESPONSE rejections per target.
    rejects: HashMap<u32, u32>,
    /// Cutscene being "watched" and when to send CM_PLAY_MOVIE_END.
    movie: Option<(PlayMovie, Instant)>,
    stats: &'a Stats,
}

async fn play(
    args: &Args,
    s: &mut Session,
    world: World,
    stats: &Stats,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), ClientError> {
    let mut bot = Bot {
        behavior: args.behavior,
        home: world.position,
        world,
        state: State::Idle { until: Instant::now() + Duration::from_secs(2) },
        attack_no: 0,
        blacklist: HashMap::new(),
        rejects: HashMap::new(),
        movie: None,
        stats,
    };
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            p = s.next_packet() => {
                let p = p?;
                Stats::inc(&stats.packets_in);
                match p.decode() {
                    Ok(packet) => {
                        if let Some(ev) = bot.world.apply(&packet) {
                            bot.on_event(s, ev)?;
                        }
                    }
                    Err(e) => debug!(name = p.name(), "undecodable packet: {e}"),
                }
            }
            _ = tick.tick() => {
                if s.conn.ms_since_last_packet() > aion_client::game::SILENCE_TIMEOUT.as_millis() as u64 {
                    // retail: g_auto_disconnect after 300 s without any server packet
                    let _ = s.send(cm::disconnect());
                    return Err(ClientError::Timeout("server packets (300 s silence)"));
                }
                bot.step(s).await?;
            }
            _ = stop.changed() => return Ok(()),
        }
    }
}

impl Bot<'_> {
    fn my_level(&self) -> u8 {
        self.world.stats.level.clamp(1, 255) as u8
    }

    fn attack_range(&self) -> f32 {
        let r = self.world.stats.attack_range;
        if r > 0.5 {
            r
        } else {
            1.5
        }
    }

    fn blacklisted(&self, id: u32) -> bool {
        self.blacklist.get(&id).is_some_and(|t| t.elapsed() < BLACKLIST_FOR)
    }

    fn move_to(&mut self, s: &Session, to: Position, goal: Goal) -> Result<(), ClientError> {
        let (mover, packet) = Mover::start(self.world.position, to, RUN_SPEED);
        s.send(packet)?;
        Stats::inc(&self.stats.moves);
        self.state = State::Moving { mover, goal };
        Ok(())
    }

    fn stop_moving(&mut self, s: &Session) -> Result<(), ClientError> {
        if let State::Moving { mover, .. } = &self.state {
            let (pos, packet) = mover.stop_here();
            self.world.position = pos;
            s.send(packet)?;
        }
        Ok(())
    }

    fn on_event(&mut self, s: &Session, ev: WorldEvent) -> Result<(), ClientError> {
        match ev {
            WorldEvent::IDied => {
                self.stop_moving(s)?;
                Stats::inc(&self.stats.deaths);
                self.state = State::Dead { since: Instant::now(), revive_sent: None };
            }
            WorldEvent::NpcDied(id) => {
                if matches!(self.state, State::Attacking { target, .. } if target == id)
                    || matches!(self.state, State::Moving { goal: Goal::Attack(t), .. } if t == id)
                {
                    Stats::inc(&self.stats.kills);
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(800) };
                }
            }
            WorldEvent::NpcRemoved(id) => {
                let current = match &self.state {
                    State::Attacking { target, .. } => Some(*target),
                    State::Moving { goal: Goal::Attack(t) | Goal::Loot(t), .. } => Some(*t),
                    State::Looting { corpse, .. } => Some(*corpse),
                    _ => None,
                };
                if current == Some(id) {
                    self.stop_moving(s)?;
                    self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                }
            }
            WorldEvent::LootListOpened(corpse) => {
                if let Some((c, items)) = self.world.open_loot.take() {
                    for index in items {
                        s.send(cm::loot_item(c, index))?;
                        Stats::inc(&self.stats.loots);
                    }
                }
                s.send(cm::start_loot(corpse, true))?;
                if let Some(npc) = self.world.npcs.get_mut(&corpse) {
                    npc.lootable = false;
                }
                self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
            }
            WorldEvent::AttackRejected(message) => {
                Stats::inc(&self.stats.attack_rejects);
                let target = match self.state {
                    State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => target,
                    _ => return Ok(()),
                };
                let rejects = self.rejects.entry(target).or_insert(0);
                *rejects += 1;
                debug!(
                    message,
                    target,
                    rejects = *rejects,
                    me = ?self.world.position,
                    npc = ?self.world.npcs.get(&target).map(|n| (n.position, n.info.level, n.info.creature_type)),
                    "attack rejected"
                );
                // SM_ATTACK_RESPONSE: 4 too far, 7 too fast (wait), else obstacle/invalid/other area/too close
                match message {
                    7 if *rejects < 10 => {}
                    4 if *rejects < 3 => {
                        if let Some(npc) = self.world.npcs.get(&target) {
                            let to = approach_point(&self.world.position, &npc.position, self.attack_range() * 0.5);
                            self.move_to(s, to, Goal::Attack(target))?;
                        }
                    }
                    _ => {
                        self.stop_moving(s)?;
                        self.blacklist.insert(target, Instant::now());
                        self.state = State::Idle { until: Instant::now() + Duration::from_millis(500) };
                    }
                }
            }
            WorldEvent::Respawned => {
                self.state = State::Idle { until: Instant::now() + MAP_LOAD };
            }
            WorldEvent::MovieStarted(movie) => {
                // retail plays the cutscene, then sends CM_PLAY_MOVIE_END; moves are dropped meanwhile
                self.stop_moving(s)?;
                let watch = if movie.no_skip == 0 { Duration::from_secs(5) } else { Duration::from_secs(20) };
                debug!(movie = movie.movie_id, quest = movie.quest_id, "watching cutscene");
                self.movie = Some((movie, Instant::now() + watch));
                self.state = State::Idle { until: Instant::now() + watch + Duration::from_secs(1) };
            }
            WorldEvent::LootAvailable(_) | WorldEvent::HpChanged => {}
        }
        Ok(())
    }

    async fn step(&mut self, s: &mut Session) -> Result<(), ClientError> {
        if self.world.respawned {
            // revived or teleported: the client reloads the map and reports ready again
            self.world.respawned = false;
            self.home = self.world.position;
            tokio::time::sleep(MAP_LOAD).await;
            s.send(cm::level_ready())?;
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
            return Ok(());
        }
        let now = Instant::now();
        if let Some((movie, due)) = self.movie {
            if now >= due {
                s.send(cm::play_movie_end(&movie))?;
                self.movie = None;
            }
            return Ok(());
        }
        let range = self.attack_range();
        match &mut self.state {
            State::Dead { since, revive_sent } => {
                if since.elapsed() > Duration::from_secs(5) && revive_sent.is_none_or(|t| t.elapsed() > REVIVE_RETRY) {
                    s.send(cm::revive(cm::revive_type::BIND_POINT))?;
                    *revive_sent = Some(now);
                }
            }
            State::Idle { until } => {
                if now >= *until {
                    self.choose_next(s)?;
                }
            }
            State::Moving { mover, goal } => {
                // follow a target that moved away from the point we are walking to
                if let Goal::Attack(t) = goal {
                    let t = *t;
                    match self.world.npcs.get(&t) {
                        Some(npc) if !npc.dead => {
                            if npc.position.distance_2d(&mover.destination()) > range + 2.0 {
                                let here = mover.position();
                                self.world.position = here;
                                let to = approach_point(&here, &npc.position, range * 0.7);
                                return self.move_to(s, to, Goal::Attack(t));
                            }
                        }
                        _ => {
                            self.stop_moving(s)?;
                            self.state = State::Idle { until: now };
                            return Ok(());
                        }
                    }
                }
                self.world.position = mover.position();
                let (packet, finished) = mover.tick();
                if let Some(p) = packet {
                    s.send(p)?;
                }
                if finished {
                    self.world.position = mover.destination();
                    let goal = std::mem::replace(goal, Goal::Wander);
                    self.state = match goal {
                        Goal::Attack(target) => {
                            s.send(cm::target_select(target, false))?;
                            self.world.target = Some(target);
                            State::Attacking { target, since: now, next_hit: now }
                        }
                        Goal::Loot(corpse) => {
                            s.send(cm::start_loot(corpse, false))?;
                            State::Looting { corpse, since: now }
                        }
                        Goal::Wander => State::Idle { until: now + Duration::from_millis(rand::thread_rng().gen_range(1000..4000)) },
                    };
                }
            }
            State::Attacking { target, since, next_hit } => {
                let target = *target;
                let Some(npc) = self.world.npcs.get(&target).cloned() else {
                    self.state = State::Idle { until: now };
                    return Ok(());
                };
                if npc.dead || since.elapsed() > TARGET_TIMEOUT {
                    if !npc.dead {
                        self.blacklist.insert(target, now);
                    }
                    self.state = State::Idle { until: now + Duration::from_millis(500) };
                    return Ok(());
                }
                if npc.position.distance(&self.world.position) > range + 1.5 {
                    debug!(dist = npc.position.distance(&self.world.position), range, me = ?self.world.position, npc = ?npc.position, "re-approach");
                    let to = approach_point(&self.world.position, &npc.position, range * 0.7);
                    return self.move_to(s, to, Goal::Attack(target));
                }
                if now >= *next_hit {
                    let speed = self.world.stats.attack_speed.clamp(500, 5000);
                    self.attack_no = self.attack_no.wrapping_add(1);
                    s.send(cm::attack(target, self.attack_no, speed))?;
                    Stats::inc(&self.stats.attacks);
                    *next_hit = now + Duration::from_millis(speed as u64 + 50);
                }
            }
            State::Looting { corpse, since } => {
                if since.elapsed() > Duration::from_secs(3) {
                    let corpse = *corpse;
                    s.send(cm::start_loot(corpse, true))?;
                    if let Some(npc) = self.world.npcs.get_mut(&corpse) {
                        npc.lootable = false;
                    }
                    self.state = State::Idle { until: now };
                }
            }
        }
        Ok(())
    }

    fn choose_next(&mut self, s: &Session) -> Result<(), ClientError> {
        let mut rng = rand::thread_rng();
        if self.behavior == Behavior::Idle {
            self.state = State::Idle { until: Instant::now() + Duration::from_secs(10) };
            return Ok(());
        }
        if self.behavior == Behavior::Hunt {
            if let Some(corpse) = self.world.nearest_lootable(20.0).map(|n| (n.info.object_id, n.position)) {
                let to = approach_point(&self.world.position, &corpse.1, 1.5);
                return self.move_to(s, to, Goal::Loot(corpse.0));
            }
            let max_level = self.my_level().saturating_add(2);
            let skip = |id: u32| self.blacklisted(id);
            let target = self.world.nearest_attackable(HUNT_RADIUS, max_level, &skip).map(|n| (n.info.object_id, n.position));
            if let Some((id, pos)) = target {
                debug!(target = id, "hunting");
                s.send(cm::target_select(id, false))?;
                let to = approach_point(&self.world.position, &pos, self.attack_range() * 0.7);
                return self.move_to(s, to, Goal::Attack(id));
            }
        }
        let angle = rng.gen_range(0.0..std::f32::consts::TAU);
        let r = rng.gen_range(3.0..WANDER_RADIUS);
        let to = Position {
            x: self.home.x + r * angle.cos(),
            y: self.home.y + r * angle.sin(),
            z: self.home.z,
            heading: 0,
        };
        self.move_to(s, to, Goal::Wander)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_letters_only() {
        assert_eq!(character_name(0, 0), "Bota");
        assert_eq!(character_name(27, 0), "Botbb");
        assert!(character_name(123456, 2).chars().all(|c| c.is_ascii_alphabetic()));
        assert!(character_name(123456, 3).len() <= 16);
    }
}
