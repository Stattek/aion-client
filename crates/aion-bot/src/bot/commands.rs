//! Commands players whisper to a bot (`\\help` lists them), with or without `--chat`. A new one goes
//! into `Command` and `COMMANDS`.
//!
//! `\\` isn't a server command prefix (`ChatProcessor` takes `//` and `.`), so the whisper reaches
//! us like any other (SM_MESSAGE type WHISPER). The packet loop has no session, so a command is
//! queued there and carried out on the next step. Answers go back by whisper, from level
//! `WHISPER_LEVEL` on (below it the server refuses our whispers; the command is still carried out,
//! and the list of commands is said aloud, for a player next to us).
//!
//! `\\noexp` uses the server's own `.noexp` and passes its answer on. Any other message may come in
//! between, so the answer is known by its channel, sender and words (`noexp_reply`), not by being
//! the next one. Packets and steps run on one task, and only one `.noexp` is under way at a time.

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::cm::{self, chat};
use tracing::{debug, info};

use super::Bot;

/// The server's `gameserver.chat.whisper.level`: below it our whispers are refused
/// (STR_CANT_WHISPER_LEVEL).
pub(super) const WHISPER_LEVEL: u8 = 10;
/// After `\\leaveparty`, bots' invites are refused and the group board left alone this long, so the
/// player who asked can invite us.
const INVITE_WINDOW: Duration = Duration::from_secs(3 * 60);
/// One answer per this long (a command is carried out either way).
const ANSWER_EVERY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    /// Leave our group for `INVITE_WINDOW`, keeping out of bots' groups meanwhile.
    LeaveParty,
    /// Turn our experience gain off or on with the server's `.noexp`, and tell what it said.
    NoExp,
    /// The list of commands.
    Help,
    /// Any other word after `\\`: the list as well, saying so.
    Unknown,
}

/// The commands: what they are, their words (the first is the one we tell), what they do.
const COMMANDS: &[(Command, &[&str], &str)] = &[
    (Command::Help, &["help", "commands", "h", "?", ""], "this list"),
    (Command::LeaveParty, &["leaveparty", "leavegroup", "leave"], "i leave my group so u can inv me"),
    (Command::NoExp, &["noexp"], "turns my xp on/off"),
];

/// The server's command (`playercommands/NoExp.java`): each use turns the setting over.
const SERVER_NOEXP: &str = ".noexp";
/// What the server's messages to one player come as (`PacketSendUtility.sendMessage`).
const GOLDEN_YELLOW: u8 = 25;
/// How long the server gets to answer. Loading a map holds our packets up for some seconds.
const SERVER_ANSWER: Duration = Duration::from_secs(20);

/// A `.noexp` we sent for a player.
pub(super) struct NoExpAsked {
    from: String,
    at: Instant,
    /// What to tell the player, once the server has answered.
    answer: Option<String>,
}

/// What to tell the player if this message is the server's answer to our `.noexp`; `None` for any
/// other message. A server that doesn't let us use the command says our line aloud instead, and we
/// hear it ourselves.
fn noexp_reply(chat_type: u8, sender: u32, me: u32, text: &str) -> Option<String> {
    if chat_type == chat::SAY && sender == me && text == SERVER_NOEXP {
        return Some(format!("the server doesnt let me use {SERVER_NOEXP}"));
    }
    let ours = text.starts_with("Experience rewards are now ")
        || text.starts_with("<Error while executing command")
        || (text.starts_with("<You need membership level") && text.contains(SERVER_NOEXP));
    (chat_type == GOLDEN_YELLOW && sender == 0 && ours).then(|| format!("server says: {}", without_colors(text)))
}

/// The text without its color tags: `[color:inactive;1 0 0]` is `inactive`.
fn without_colors(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, tag)) = rest.split_once("[color:") {
        let Some((inner, after)) = tag.split_once(']') else { break };
        out.push_str(before);
        out.push_str(inner.rsplit_once(';').map_or(inner, |(words, _)| words));
        rest = after;
    }
    out + rest
}

/// What a command starts with, as we tell it. A single backslash works too.
const PREFIX: &str = r"\\";

/// The command a whisper is, if any: `PREFIX` and a word, any case. What follows the word doesn't matter.
pub(super) fn parse(text: &str) -> Option<Command> {
    let rest = text.trim().strip_prefix('\\')?.trim_start_matches('\\').to_lowercase();
    let word = rest.split_whitespace().next().unwrap_or("");
    Some(COMMANDS.iter().find(|(_, words, _)| words.contains(&word)).map_or(Command::Unknown, |c| c.0))
}

/// What `\\help` answers.
fn help() -> String {
    let list: Vec<String> = COMMANDS.iter().map(|(_, words, what)| format!("{PREFIX}{} ({what})", words[0])).collect();
    format!("commands: {}", list.join(", "))
}

/// Whispered commands waiting for the next step, at most.
pub(super) const QUEUE_MAX: usize = 4;

impl Bot<'_> {
    /// SM_MESSAGE: takes the server's answer to our `.noexp`. False if it is anything else.
    pub(super) fn on_noexp_reply(&mut self, chat_type: u8, sender: u32, text: &str) -> bool {
        let Some(asked) = self.noexp_asked.as_mut().filter(|a| a.answer.is_none()) else { return false };
        asked.answer = noexp_reply(chat_type, sender, self.world.me, text);
        asked.answer.is_some()
    }

    /// Tells the player who asked for `.noexp` what came of it.
    fn noexp_step(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(asked) = self.noexp_asked.take_if(|a| a.answer.is_some() || a.at.elapsed() >= SERVER_ANSWER) else {
            return Ok(());
        };
        let text = asked.answer.unwrap_or_else(|| format!("i used {SERVER_NOEXP} but the server didnt answer"));
        // (never dropped for an answer given just before: it is what the player asked for)
        self.command_answered = None;
        self.answer(s, &asked.from, &text, true)
    }

    /// Carries out the commands whispered since the last step.
    pub(super) fn command_step(&mut self, s: &Session) -> Result<(), ClientError> {
        // one leave per step: the group is still ours until the server answers, and ten queued
        // `\\leave`s sent ten leave packets at once (TODO 34.28)
        let mut left = false;
        self.noexp_step(s)?;
        while let Some((from, command)) = self.commands.pop_front() {
            // one `.noexp` at a time, so each answer goes to who asked for it, and no faster than we
            // answer; the commands after it wait too
            let busy = self.noexp_asked.is_some() || self.command_answered.is_some_and(|t| t.elapsed() < ANSWER_EVERY);
            if command == Command::NoExp && busy {
                self.commands.push_front((from, command));
                break;
            }
            info!(%from, ?command, "whisper command");
            let answer = match command {
                Command::Help => help(),
                Command::Unknown => format!("dont know that one. {}", help()),
                Command::LeaveParty if left => continue,
                Command::LeaveParty => {
                    left = true;
                    self.leave_party_for(s, &from)?
                }
                Command::NoExp => {
                    s.send(cm::chat_public(chat::SAY, SERVER_NOEXP))?;
                    self.noexp_asked = Some(NoExpAsked { from, at: Instant::now(), answer: None });
                    continue;
                }
            };
            self.answer(s, &from, &answer, matches!(command, Command::Help | Command::Unknown))?;
        }
        Ok(())
    }

    /// `\\leaveparty` from `from`: what we answer.
    fn leave_party_for(&mut self, s: &Session, from: &str) -> Result<String, ClientError> {
        let Some(g) = self.world.group.as_ref() else {
            self.keep_out_of_bot_groups(INVITE_WINDOW);
            return Ok("im not in a group, inv me :)".into());
        };
        // a player's party is theirs: only its members may send us off
        if self.player_led() {
            let member = g.members.values().any(|m| m.info.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(from)));
            if !member {
                let leader = g.members.get(&g.leader).and_then(|m| m.info.name.clone()).unwrap_or_default();
                debug!(%from, %leader, "not leaving a player's party for someone outside it");
                return Ok(format!("sry, im in a group with {leader}"));
            }
        }
        self.leave_party(s)?;
        self.keep_out_of_bot_groups(INVITE_WINDOW);
        Ok(format!("kk left my group, inv me :) (ill wait {} min)", INVITE_WINDOW.as_secs() / 60))
    }

    /// Whispers `text` to `to`, at most once per `ANSWER_EVERY`. Too low to whisper, we say it aloud
    /// if `aloud`.
    fn answer(&mut self, s: &Session, to: &str, text: &str, aloud: bool) -> Result<(), ClientError> {
        let now = Instant::now();
        let whisper = self.my_level() >= WHISPER_LEVEL;
        if !(whisper || aloud) || self.command_answered.is_some_and(|t| now.duration_since(t) < ANSWER_EVERY) {
            debug!(%to, text, "not answering the command");
            return Ok(());
        }
        self.command_answered = Some(now);
        info!(%to, text, whisper, "answered command");
        s.send(if whisper { cm::chat_whisper(to, text) } else { cm::chat_public(chat::SAY, text) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse(r"\\leaveparty"), Some(Command::LeaveParty));
        assert_eq!(parse(r"  \\LeaveParty "), Some(Command::LeaveParty));
        assert_eq!(parse(r"\\leave"), Some(Command::LeaveParty));
        assert_eq!(parse(r"\\leavegroup"), Some(Command::LeaveParty));
        assert_eq!(parse(r"\\leave pls"), Some(Command::LeaveParty));
        assert_eq!(parse(r"\\help"), Some(Command::Help));
        assert_eq!(parse(r" \\HELP me"), Some(Command::Help));
        assert_eq!(parse(r"\\noexp"), Some(Command::NoExp));
        assert_eq!(parse(".noexp"), None);
        assert_eq!(parse(r"\\foo"), Some(Command::Unknown));
        assert_eq!(parse(r"\\"), Some(Command::Help));
        assert_eq!(parse(r"\leave"), Some(Command::LeaveParty));
        assert_eq!(parse("!leave"), None);
        assert_eq!(parse("leaveparty"), None);
        assert_eq!(parse(r"hi \\leave"), None);
        assert_eq!(parse("help"), None);
    }

    /// Only the server's own answer counts, whatever else is said meanwhile.
    #[test]
    fn the_answer_to_noexp() {
        let me = 7;
        let off = "Experience rewards are now [color:inactive;1 0 0].";
        assert_eq!(noexp_reply(GOLDEN_YELLOW, 0, me, off).as_deref(), Some("server says: Experience rewards are now inactive."));
        let on = "Experience rewards are now [color:active;0 1 0].";
        assert_eq!(noexp_reply(GOLDEN_YELLOW, 0, me, on).as_deref(), Some("server says: Experience rewards are now active."));
        assert!(noexp_reply(GOLDEN_YELLOW, 0, me, "<Error while executing command>").is_some());
        // no access: our own line comes back as ordinary chat
        assert_eq!(noexp_reply(chat::SAY, me, me, ".noexp").as_deref(), Some("the server doesnt let me use .noexp"));
        // other messages of the server, and players saying the same words
        assert_eq!(noexp_reply(GOLDEN_YELLOW, 0, me, "Welcome to the server"), None);
        assert_eq!(noexp_reply(chat::SAY, 8, me, off), None);
        assert_eq!(noexp_reply(chat::WHISPER, 8, me, off), None);
        assert_eq!(noexp_reply(chat::SAY, 8, me, ".noexp"), None);
    }

    #[test]
    fn color_tags() {
        assert_eq!(without_colors("a [color:b c;1 0.5 0] d [color:e;0 0 0]"), "a b c d e");
        assert_eq!(without_colors("plain [color:cut"), "plain [color:cut");
    }

    /// `\\help` names every command, by a word that works, and fits in a chat line.
    #[test]
    fn the_list() {
        let list = help();
        assert_eq!(list, r"commands: \\help (this list), \\leaveparty (i leave my group so u can inv me), \\noexp (turns my xp on/off)");
        for (command, words, _) in COMMANDS {
            assert!(list.contains(&format!("{PREFIX}{} ", words[0])));
            assert!(words.iter().all(|w| parse(&format!("{PREFIX}{w}")) == Some(*command)), "{command:?}");
        }
        assert!(list.len() < 220, "{}", list.len());
    }
}
