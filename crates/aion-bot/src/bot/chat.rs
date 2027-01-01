//! Small talk (`--chat`): every bot says something now and then, says "ding" and "omg lag" when
//! things happen, and answers what other bots and players say nearby, with the lines in
//! `chat_lines`.
//!
//! CM_CHAT_MESSAGE_PUBLIC (u8 chat type, wstr text) goes to everyone in sight for SAY, to the group
//! for GROUP; the server sends it back to us too (SM_MESSAGE). Players who whisper us get a whisper
//! back (CM_CHAT_MESSAGE_WHISPER), from level `WHISPER_LEVEL` on. Players of the other race see our
//! words garbled (cross-faction chat is off on the server), so we only answer our own race.
//! Conversations stay short: the first bot free to answer a line claims it and rolls once
//! (`ChatBoard::claim`), so each line gets at most one answer however many bots hear it; the chance
//! halves with every line of a conversation, and a bot answers at most once per `REPLY_EVERY`.
//! Whispers starting with `\\` are commands (`commands`), handled with or without `--chat`.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aion_client::{ClientError, Session};
use aion_proto::game::cm::{self, chat};
use aion_proto::game::sm::ServerPacket;
use rand::Rng;
use tracing::{debug, info};

use super::chat_lines::{Topic, DIED, DING, GROUP_HI, IDLE, MENTIONED, NEW_YEAR, NEW_YEARS_EVE, RESSED, TOPICS, WHISPERED};
use super::commands::{self, WHISPER_LEVEL};
use super::Bot;
use crate::coord::COORD;
use crate::stats::Stats;

/// Time between unprompted lines of one bot.
const IDLE_EVERY: std::ops::Range<u64> = 5 * 60..15 * 60;
/// The first one after login (spread so bots that log in together don't all talk at once).
const FIRST_IDLE: std::ops::Range<u64> = 60..10 * 60;
/// Try again this much later when the process used up its unprompted lines for the minute.
const IDLE_RETRY: std::ops::Range<u64> = 30..90;
/// One answer per bot per this long, or this when spoken to (by name, or by a player we are
/// talking with).
const REPLY_EVERY: Duration = Duration::from_secs(45);
const ADDRESSED_REPLY_EVERY: Duration = Duration::from_secs(12);
/// A player who said our name is talking to us for this long after their last line to us.
const TALKING_FOR: Duration = Duration::from_secs(90);
/// Wait before greeting a new group (everyone in it doesn't type at once).
const GROUP_HI_DELAY: std::ops::Range<u64> = 1..12;
/// Lines waiting to be "typed" at most.
const MAX_PENDING: usize = 2;
/// No answers to lines this deep in a conversation (0 = the line that started it).
const MAX_DEPTH: u8 = 3;
/// Answer chances by who spoke.
const FROM_BOT: f32 = 0.6;
const FROM_PLAYER: f32 = 0.35;
/// Spoken to by name: a player always gets an answer, a bot nearly always.
const ADDRESSED_BY_PLAYER: f32 = 1.0;
const ADDRESSED_BY_BOT: f32 = 0.9;
const DING_CHANCE: f64 = 0.8;
const DIED_CHANCE: f64 = 0.5;
const GROUP_HI_CHANCE: f64 = 0.7;
const RESSED_CHANCE: f64 = 0.8;
/// Unprompted lines on the group channel this often while grouped.
const IDLE_IN_GROUP: f64 = 1.0 / 3.0;
/// Around New Year: a bot's first unprompted line is about it, and this many of the others.
const SEASON_CHANCE: f64 = 0.25;
/// "Happy new year" is said until this day of January.
const NEW_YEAR_UNTIL: u32 = 7;

#[derive(Debug)]
struct Line {
    due: Instant,
    chat_type: u8,
    /// Whisper target.
    to: Option<String>,
    text: String,
    /// The table entry (for the no-repeat window).
    line: &'static str,
    depth: u8,
}

#[derive(Debug)]
pub(super) struct ChatPlan {
    me: String,
    next_idle: Instant,
    pending: VecDeque<Line>,
    last_reply: Option<Instant>,
    level_seen: Option<u8>,
    group_seen: Option<u32>,
    /// The player talking to us, until when.
    talking_to: Option<(String, Instant)>,
    /// We said something about New Year.
    season_said: bool,
}

impl ChatPlan {
    pub(super) fn new(me: String) -> Self {
        let first = rand::thread_rng().gen_range(FIRST_IDLE);
        Self {
            me,
            next_idle: Instant::now() + Duration::from_secs(first),
            pending: VecDeque::new(),
            last_reply: None,
            level_seen: None,
            group_seen: None,
            talking_to: None,
            season_said: false,
        }
    }

    /// Queues `line` to go out after `wait` and a typing delay (dropped when enough is queued already).
    fn queue(&mut self, chat_type: u8, line: &'static str, text: String, depth: u8, wait: Duration, rng: &mut impl Rng) {
        self.queue_to(chat_type, None, line, text, depth, wait, rng);
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_to(&mut self, chat_type: u8, to: Option<String>, line: &'static str, text: String, depth: u8, wait: Duration, rng: &mut impl Rng) {
        if self.pending.len() >= MAX_PENDING {
            return;
        }
        let after = self.pending.back().map_or(Instant::now(), |l| l.due.max(Instant::now()));
        let due = after + wait + typing_delay(text.chars().count(), rng);
        self.pending.push_back(Line { due, chat_type, to, text, line, depth });
    }
}

/// Whether `trigger` appears in `text` (lowercase): a word trigger as a whole word, others anywhere.
fn has_trigger(text: &str, trigger: &str) -> bool {
    if trigger.chars().all(|c| c.is_ascii_alphanumeric()) {
        text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == trigger)
    } else {
        text.contains(trigger)
    }
}

/// The topic a line is about, if any.
fn topic_for(text: &str) -> Option<&'static Topic> {
    let lower = text.to_lowercase();
    TOPICS.iter().find(|t| t.triggers.iter().any(|tr| has_trigger(&lower, tr)))
}

/// Year, month and day, `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn date_of(days: u64) -> (u64, u32, u32) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + u64::from(month <= 2), month, day)
}

/// Today, UTC (the standard library knows no time zone).
fn today() -> (u64, u32, u32) {
    date_of(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400))
}

/// The unprompted lines of the season, around New Year.
fn season((_, month, day): (u64, u32, u32)) -> Option<&'static [&'static str]> {
    match (month, day) {
        (12, 31) => Some(NEW_YEARS_EVE),
        (1, 1..=NEW_YEAR_UNTIL) => Some(NEW_YEAR),
        _ => None,
    }
}

/// `{year}`: the new one, in December the next.
fn new_year((year, month, _): (u64, u32, u32)) -> u64 {
    year + u64::from(month == 12)
}

/// Fills in the placeholders.
fn fill(line: &str, name: &str, me: &str, level: u8) -> String {
    line.replace("{year}", &new_year(today()).to_string()).replace("{name}", name).replace("{me}", me).replace("{level}", &level.to_string())
}

/// How long typing `chars` characters takes: 1.5 s to read and start, 60-120 ms a character, at
/// most 10 s.
fn typing_delay(chars: usize, rng: &mut impl Rng) -> Duration {
    let per_char = rng.gen_range(60..=120u64);
    Duration::from_millis((1500 + per_char * chars as u64).min(10_000))
}

/// A line from `pool` nobody said lately (any line if all were).
fn pick(pool: &'static [&'static str], rng: &mut impl Rng, recent: impl Fn(&str) -> bool) -> &'static str {
    let fresh: Vec<&'static str> = pool.iter().copied().filter(|l| !recent(l)).collect();
    if fresh.is_empty() {
        pool[rng.gen_range(0..pool.len())]
    } else {
        fresh[rng.gen_range(0..fresh.len())]
    }
}

/// The chance to answer a line `depth` lines into a conversation.
fn reply_chance(topic_chance: f32, from_bot: bool, addressed: bool, depth: u8) -> f32 {
    if depth >= MAX_DEPTH {
        return 0.0;
    }
    let base = match (addressed, from_bot) {
        (true, false) => ADDRESSED_BY_PLAYER,
        (true, true) => ADDRESSED_BY_BOT,
        (false, true) => topic_chance * FROM_BOT,
        (false, false) => topic_chance * FROM_PLAYER,
    };
    base * 0.5f32.powi(depth as i32)
}

/// A player who wishes everyone a happy new year gets an answer for sure, as if they had said our name.
fn wished(topic: &str, from_bot: bool) -> bool {
    topic == "newyear" && !from_bot
}

/// Whether a line speaks to us: it has our name in it (`named`), or comes from the player we are
/// talking with and names none of our other bots (`names_other`).
fn addressed(lower: &str, me: &str, named_other: bool, speaker: &str, talking_to: Option<&(String, Instant)>, now: Instant) -> (bool, bool) {
    let named = me.len() >= 3 && lower.contains(&me.to_lowercase());
    let talking = talking_to.is_some_and(|(who, until)| who == speaker && now < *until);
    (named, named || (talking && !named_other))
}

/// Whether a chat line is one we may answer: SAY, SHOUT or GROUP from someone else of our race
/// (`race` byte = race + 1; 0 for staff).
fn answerable(chat_type: u8, race: u8, own_race: u8, from_me: bool) -> bool {
    !from_me && matches!(chat_type, chat::SAY | chat::SHOUT | chat::GROUP | chat::ALLIANCE) && (race == 0 || race == own_race + 1)
}

impl Bot<'_> {
    /// SM_MESSAGE: log what we hear and maybe answer it.
    pub(super) fn on_chat_packet(&mut self, packet: &ServerPacket) {
        let ServerPacket::Message { chat_type, race, sender, name, text } = packet else { return };
        if self.on_noexp_reply(*chat_type, *sender, text) {
            return;
        }
        // a player's whispered command (`commands`), with or without small talk
        if *chat_type == chat::WHISPER && *sender != self.world.me && !COORD.is_bot_name(name) {
            // (a few at most: whispers come faster than steps, TODO 34.28)
            if let Some(command) = commands::parse(text).filter(|_| self.commands.len() < commands::QUEUE_MAX) {
                self.commands.push_back((name.clone(), command));
                return;
            }
        }
        let level = self.my_level();
        let own_race = self.race as u8;
        let me_id = self.world.me;
        let Some(plan) = self.chat.as_mut() else { return };
        let from_me = *sender == me_id || *name == plan.me;
        if from_me {
            return;
        }
        debug!(from = %crate::coord::BotName(name), channel = chat_type, %text, "heard");
        if *chat_type == chat::WHISPER {
            return self.on_whisper(name, text);
        }
        if !answerable(*chat_type, *race, own_race, from_me) {
            return;
        }
        let now = Instant::now();
        let lower = text.to_lowercase();
        let from_bot = COORD.is_bot_name(name);
        let named_other = COORD.names_other_bot(&lower, &plan.me);
        let (named, to_us) = addressed(&lower, &plan.me, named_other, name, plan.talking_to.as_ref(), now);
        if !to_us && named_other {
            return; // talking to another of our bots
        }
        if named && !from_bot {
            plan.talking_to = Some((name.clone(), now + TALKING_FOR));
        } else if to_us {
            if let Some((_, until)) = plan.talking_to.as_mut() {
                *until = now + TALKING_FOR;
            }
        }
        let every = if to_us { ADDRESSED_REPLY_EVERY } else { REPLY_EVERY };
        if plan.last_reply.is_some_and(|t| now.duration_since(t) < every) {
            return;
        }
        let (topic, pool, topic_chance) = match topic_for(text) {
            Some(t) => (t.name, t.replies, t.chance),
            None if to_us => ("addressed", MENTIONED, 1.0),
            None => return,
        };
        let depth = COORD.chat().depth(name, text);
        // the first bot free to answer decides for all, so a crowd answers no more often than one bot
        let mut rng = rand::thread_rng();
        let line = {
            let mut board = COORD.chat();
            if !board.claim(name, text, now) || rng.gen::<f32>() >= reply_chance(topic_chance, from_bot, to_us || wished(topic, from_bot), depth) {
                return;
            }
            pick(pool, &mut rng, |l| board.is_recent(l))
        };
        let channel = if matches!(*chat_type, chat::GROUP | chat::ALLIANCE) { chat::GROUP } else { chat::SAY };
        let reply = fill(line, name, &plan.me, level);
        debug!(to = %crate::coord::BotName(name), topic, depth, %reply, "answering");
        plan.last_reply = Some(now);
        plan.queue(channel, line, reply, depth + 1, Duration::ZERO, &mut rng);
        Stats::inc(&self.stats.chat_replies);
    }

    /// A player whispered us: always answer (a whisper is meant for us), by whisper, unless we just
    /// did or are too low to whisper. Other bots never whisper, so a bot's whisper is ignored.
    fn on_whisper(&mut self, name: &str, text: &str) {
        let level = self.my_level();
        let Some(plan) = self.chat.as_mut() else { return };
        if COORD.is_bot_name(name) {
            return;
        }
        if level < WHISPER_LEVEL {
            debug!(from = %crate::coord::BotName(name), level, "whispered, too low to whisper back");
            return;
        }
        let now = Instant::now();
        if plan.last_reply.is_some_and(|t| now.duration_since(t) < ADDRESSED_REPLY_EVERY) {
            return;
        }
        let (topic, pool) = topic_for(text).map_or(("whisper", WHISPERED), |t| (t.name, t.replies));
        let mut rng = rand::thread_rng();
        let line = pick(pool, &mut rng, |l| COORD.chat().is_recent(l));
        let reply = fill(line, name, &plan.me, level);
        debug!(to = %crate::coord::BotName(name), topic, %reply, "answering whisper");
        plan.last_reply = Some(now);
        plan.queue_to(chat::WHISPER, Some(name.to_string()), line, reply, 1, Duration::ZERO, &mut rng);
        Stats::inc(&self.stats.chat_replies);
    }

    /// Says a line from `pool` with probability `chance` after `wait` (level ups, deaths, joining a
    /// group).
    fn chat_event(&mut self, pool: &'static [&'static str], chance: f64, chat_type: u8, wait: Duration) {
        let level = self.my_level();
        let Some(plan) = self.chat.as_mut() else { return };
        let mut rng = rand::thread_rng();
        if !rng.gen_bool(chance) {
            return;
        }
        let line = pick(pool, &mut rng, |l| COORD.chat().is_recent(l));
        let text = fill(line, "", &plan.me, level);
        plan.queue(chat_type, line, text, 0, wait, &mut rng);
    }

    /// Whispers a line from `pool` to `to` (a player), when we may whisper.
    pub(super) fn chat_whisper_line(&mut self, to: &str, pool: &'static [&'static str]) {
        let level = self.my_level();
        if level < WHISPER_LEVEL {
            return;
        }
        let Some(plan) = self.chat.as_mut() else { return };
        let mut rng = rand::thread_rng();
        let line = pick(pool, &mut rng, |l| COORD.chat().is_recent(l));
        let text = fill(line, to, &plan.me, level);
        plan.queue_to(chat::WHISPER, Some(to.to_string()), line, text, 1, Duration::ZERO, &mut rng);
    }

    /// Thanks `by` for the resurrection we took (on the group channel when grouped).
    pub(super) fn chat_thank_res(&mut self, by: &str) {
        let level = self.my_level();
        let channel = if self.world.group.is_some() { chat::GROUP } else { chat::SAY };
        let Some(plan) = self.chat.as_mut() else { return };
        let mut rng = rand::thread_rng();
        if !rng.gen_bool(RESSED_CHANCE) {
            return;
        }
        let line = pick(RESSED, &mut rng, |l| COORD.chat().is_recent(l));
        let text = fill(line, by, &plan.me, level);
        // (typed once we are back on our feet)
        plan.queue(channel, line, text, 0, Duration::from_secs(2), &mut rng);
    }

    pub(super) fn chat_died(&mut self) {
        self.chat_event(DIED, DIED_CHANCE, chat::SAY, Duration::ZERO);
    }

    /// Every tick: sends what is due, says something unprompted when it's time, notices level ups
    /// and new groups.
    pub(super) fn chat_step(&mut self, s: &Session) -> Result<(), ClientError> {
        if self.chat.is_none() {
            return Ok(());
        }
        let level = self.my_level();
        let group = self.world.group.as_ref().map(|g| g.id);
        let now = Instant::now();
        let Some(plan) = self.chat.as_mut() else { return Ok(()) };
        // level ups (the first level we see is the one we logged in with)
        let dinged = self.world.stats.level > 0 && plan.level_seen.is_some_and(|l| level > l);
        if self.world.stats.level > 0 {
            plan.level_seen = Some(level);
        }
        // one of our bots greets a group (they all join it at once after logging in)
        let joined = group.is_some_and(|g| plan.group_seen != Some(g) && COORD.chat().claim("#group", &g.to_string(), now));
        plan.group_seen = group;
        if now >= plan.next_idle {
            let mut rng = rand::thread_rng();
            if COORD.chat().idle_slot(now) {
                plan.next_idle = now + Duration::from_secs(rng.gen_range(IDLE_EVERY));
                let pool = season(today()).filter(|_| !plan.season_said || rng.gen_bool(SEASON_CHANCE));
                plan.season_said |= pool.is_some();
                let line = pick(pool.unwrap_or(IDLE), &mut rng, |l| COORD.chat().is_recent(l));
                let text = fill(line, "", &plan.me, level);
                let channel = if group.is_some() && rng.gen_bool(IDLE_IN_GROUP) { chat::GROUP } else { chat::SAY };
                plan.queue(channel, line, text, 0, Duration::ZERO, &mut rng);
            } else {
                plan.next_idle = now + Duration::from_secs(rng.gen_range(IDLE_RETRY));
            }
        }
        while plan.pending.front().is_some_and(|l| l.due <= now) {
            let Some(l) = plan.pending.pop_front() else { break };
            // the server drops group chat without a group
            if l.chat_type == chat::GROUP && group.is_none() {
                continue;
            }
            match (l.chat_type, &l.to) {
                (chat::WHISPER, Some(to)) => s.send(cm::chat_whisper(to, &l.text))?,
                // (in an alliance the party's channel is the alliance's)
                (chat::GROUP, _) if self.world.group.as_ref().is_some_and(|g| g.alliance) => s.send(cm::chat_public(chat::ALLIANCE, &l.text))?,
                _ => s.send(cm::chat_public(l.chat_type, &l.text))?,
            }
            COORD.chat().note_said(&plan.me, &l.text, l.depth, l.line, now);
            info!(channel = l.chat_type, to = l.to.as_deref().unwrap_or(""), text = %l.text, "said");
            Stats::inc(&self.stats.chat_said);
        }
        if dinged {
            self.chat_event(DING, DING_CHANCE, chat::SAY, Duration::ZERO);
        }
        if joined {
            let wait = Duration::from_secs(rand::thread_rng().gen_range(GROUP_HI_DELAY));
            self.chat_event(GROUP_HI, GROUP_HI_CHANCE, chat::GROUP, wait);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::chat_lines::{ABYSS_LOCKED, ABYSS_UNLOCKING, CANT_FOLLOW, QUEST_LOCKED, QUEST_UNLOCKING};
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    fn all_lines() -> impl Iterator<Item = &'static str> {
        [IDLE, NEW_YEARS_EVE, NEW_YEAR, DING, DIED, GROUP_HI, MENTIONED, WHISPERED, CANT_FOLLOW, ABYSS_LOCKED, ABYSS_UNLOCKING, QUEST_LOCKED, QUEST_UNLOCKING, RESSED].into_iter().chain(TOPICS.iter().map(|t| t.replies)).flatten().copied()
    }

    #[test]
    fn topics() {
        let name = |t: &str| topic_for(t).map(|t| t.name);
        assert_eq!(name("LOL"), Some("laugh"));
        assert_eq!(name("hi Bob"), Some("greeting"));
        assert_eq!(name("a/s/l?"), Some("asl"));
        assert_eq!(name("DING 12!!"), Some("ding"));
        assert_eq!(name("where is the bank?"), Some("question"));
        assert_eq!(name("this is fine"), None); // "hi" inside "this" is not a word
        assert_eq!(name("lfg pst"), Some("group"));
        assert_eq!(name("*hugs*"), Some("cute"));
        assert_eq!(name("aww ur so cute ^_^"), Some("cute"));
        assert_eq!(name("<3"), Some("cute"));
        assert_eq!(name("hi how r u"), Some("howareyou"));
        assert_eq!(name("can any1 help me?"), Some("help"));
        assert_eq!(name("where do i turn in this quest"), Some("quest"));
        assert_eq!(name("my dog is so cute"), Some("pets"));
        assert_eq!(name("oops sry"), Some("sorry"));
        assert_eq!(name("omg"), Some("surprise"));
        assert_eq!(name("ya same"), Some("agree"));
    }

    #[test]
    fn new_years() {
        assert_eq!((date_of(0), date_of(11_016), date_of(20_453), date_of(20_454)), ((1970, 1, 1), (2000, 2, 29), (2025, 12, 31), (2026, 1, 1)));
        let on = |month, day| season((2026, month, day)).map(|p| p[0]);
        assert_eq!((on(12, 31), on(1, 1), on(1, 7)), (Some(NEW_YEARS_EVE[0]), Some(NEW_YEAR[0]), Some(NEW_YEAR[0])));
        assert_eq!((on(12, 30), on(1, 8), on(7, 1)), (None, None, None));
        assert_eq!((new_year((2026, 12, 31)), new_year((2027, 1, 1))), (2027, 2027));
        for t in ["Happy New Year!!", "hny all", "happy new years", "Happy New Year's everyone", "happy newyears", "happy new yrs lol", "hi, happy new years :D"] {
            let topic = topic_for(t).unwrap();
            assert_eq!(topic.name, "newyear", "{t}");
            assert_eq!(reply_chance(topic.chance, false, wished(topic.name, false), 0), 1.0, "a player always gets an answer");
        }
        assert!(!wished("newyear", true) && !wished("greeting", false));
    }

    #[test]
    fn lines_follow_the_rules() {
        let forbidden = ["dam", "stfu", "rape", "dik", "fuk", "fuq", "jew", "kkk", "suckit", "biteme", "lickit", "snatch", "screwyou", "nipple"];
        for l in all_lines() {
            assert!(!l.starts_with('/') && !l.starts_with('.'), "command prefix: {l}");
            assert!(l.chars().count() < 255, "too long: {l}");
            for w in l.split(' ') {
                assert!(!forbidden.iter().any(|f| f.eq_ignore_ascii_case(w)), "filtered word {w}: {l}");
            }
            let rest = fill(l, "N", "M", 1);
            assert!(!rest.contains('{') && !rest.contains('}'), "unknown placeholder: {l}");
        }
        // no speaker to name in lines nobody prompted
        for l in [IDLE, NEW_YEARS_EVE, NEW_YEAR, DING, DIED, GROUP_HI].into_iter().flatten() {
            assert!(!l.contains("{name}"), "{l}");
        }
        assert!(TOPICS.iter().all(|t| !t.replies.is_empty() && !t.triggers.is_empty()));
    }

    #[test]
    fn no_line_twice_in_a_pool() {
        for pool in [IDLE, NEW_YEARS_EVE, NEW_YEAR, DING, DIED, GROUP_HI, MENTIONED, WHISPERED, RESSED].into_iter().chain(TOPICS.iter().map(|t| t.replies)) {
            let mut seen = std::collections::HashSet::new();
            for l in pool {
                assert!(seen.insert(l), "twice: {l}");
            }
        }
    }

    /// Against the server's own filter list, when the server config is around.
    #[test]
    fn lines_pass_the_server_filter() {
        let Ok(data) = std::env::var("AION_STATIC_DATA") else { return };
        let path = std::path::Path::new(&data).join("../../config/main/name.properties");
        let Ok(props) = std::fs::read_to_string(path) else { return };
        let Some(words) = props.lines().find_map(|l| l.strip_prefix("gameserver.name.forbidden_words")) else { return };
        let words: Vec<&str> = words.trim_start_matches([' ', '=']).split(',').map(str::trim).filter(|w| !w.is_empty()).collect();
        assert!(words.len() > 100);
        for l in all_lines() {
            for w in fill(l, "Bob", "Al", 10).split(' ') {
                assert!(!words.iter().any(|f| f.eq_ignore_ascii_case(w)), "filtered word {w}: {l}");
            }
        }
    }

    #[test]
    fn conversations_end() {
        // the chance halves per line and stops at MAX_DEPTH
        let c: Vec<f32> = (0..=MAX_DEPTH).map(|d| reply_chance(1.0, true, false, d)).collect();
        assert!(c.windows(2).all(|w| w[1] < w[0]));
        assert_eq!(c[MAX_DEPTH as usize], 0.0);
        assert_eq!(reply_chance(1.0, true, true, MAX_DEPTH), 0.0);
        assert!(reply_chance(0.5, false, false, 0) < reply_chance(0.5, true, false, 0));
        // laughs and goodbyes are mostly answered with lines that start nothing new
        for t in TOPICS.iter().filter(|t| matches!(t.name, "laugh" | "bye")) {
            for r in t.replies {
                assert!(topic_for(r).is_none_or(|n| n.name == t.name), "{r}");
            }
        }
    }

    #[test]
    fn spoken_to() {
        let t = Instant::now();
        let talk = ("Stattek".to_string(), t + TALKING_FOR);
        // our name anywhere, any case
        assert_eq!(addressed("hey botpn", "Botpn", false, "Stattek", None, t), (true, true));
        // the player we talk with goes on without our name, unless they name another bot
        assert_eq!(addressed("yeah you", "Botpn", false, "Stattek", Some(&talk), t), (false, true));
        assert_eq!(addressed("hey botpk", "Botpn", true, "Stattek", Some(&talk), t), (false, false));
        assert_eq!(addressed("yeah you", "Botpn", false, "Someone", Some(&talk), t), (false, false));
        assert_eq!(addressed("yeah you", "Botpn", false, "Stattek", Some(&talk), t + TALKING_FOR), (false, false));
        // a player speaking to us always gets an answer
        assert_eq!(reply_chance(0.1, false, true, 0), 1.0);
        assert_eq!(topic_for("why are you standing still").map(|t| t.name), Some("doing"));
        assert_eq!(topic_for("hey u afk?").map(|t| t.name), Some("doing"));
        assert_eq!(topic_for("brb").map(|t| t.name), Some("bye"));
    }

    #[test]
    fn who_we_answer() {
        assert!(answerable(chat::SAY, 1, 0, false));
        assert!(answerable(chat::GROUP, 2, 1, false));
        assert!(answerable(chat::SHOUT, 0, 1, false)); // staff
        assert!(!answerable(chat::SAY, 2, 0, false)); // the other race
        assert!(!answerable(chat::SAY, 1, 0, true)); // our own echo
        assert!(!answerable(chat::WHISPER, 1, 0, false));
    }

    #[test]
    fn picking_and_typing() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..50 {
            assert_ne!(pick(&["a", "b", "c"], &mut rng, |l| l != "b"), "a");
        }
        assert_eq!(pick(&["a"], &mut rng, |_| true), "a");
        for n in [0, 5, 40, 500] {
            let d = typing_delay(n, &mut rng);
            assert!(d >= Duration::from_millis(1500) && d <= Duration::from_secs(10));
        }
        assert_eq!(fill("ding {level} gz {name}, {me}", "Bob", "Al", 12), "ding 12 gz Bob, Al");
    }
}
