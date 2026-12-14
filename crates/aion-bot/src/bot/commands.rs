//! Commands players whisper to a bot (`!leaveparty`), with or without `--chat`.
//!
//! `!` isn't a server command prefix (`ChatProcessor` takes `//` and `.`), so the whisper reaches
//! us like any other (SM_MESSAGE type WHISPER). The packet loop has no session, so a command is
//! queued there and carried out on the next step. Answers go back by whisper, from level
//! `WHISPER_LEVEL` on (below it the server refuses our whispers; the command is still carried out).

use std::time::{Duration, Instant};

use aion_client::{ClientError, Session};
use aion_proto::game::cm;
use tracing::{debug, info};

use super::Bot;

/// The server's `gameserver.chat.whisper.level`: below it our whispers are refused
/// (STR_CANT_WHISPER_LEVEL).
pub(super) const WHISPER_LEVEL: u8 = 10;
/// After `!leaveparty`, bots' invites are refused and the group board left alone this long, so the
/// player who asked can invite us.
const INVITE_WINDOW: Duration = Duration::from_secs(3 * 60);
/// One answer per this long (a command is carried out either way).
const ANSWER_EVERY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    /// Leave our group for `INVITE_WINDOW`, keeping out of bots' groups meanwhile.
    LeaveParty,
    /// Anything else starting with `!`: the list of commands.
    Help,
}

/// The command a whisper is, if any: `!` and a word, any case.
pub(super) fn parse(text: &str) -> Option<Command> {
    let word = text.trim().strip_prefix('!')?.to_lowercase();
    Some(match word.as_str() {
        "leaveparty" | "leavegroup" | "leave" => Command::LeaveParty,
        _ => Command::Help,
    })
}

/// Whispered commands waiting for the next step, at most.
pub(super) const QUEUE_MAX: usize = 4;

const HELP: &str = "commands: !leaveparty (leaves my group so u can inv me)";

impl Bot<'_> {
    /// Carries out the commands whispered since the last step.
    pub(super) fn command_step(&mut self, s: &Session) -> Result<(), ClientError> {
        // one leave per step: the group is still ours until the server answers, and ten queued
        // `!leave`s sent ten leave packets at once (TODO 34.28)
        let mut left = false;
        while let Some((from, command)) = self.commands.pop_front() {
            info!(%from, ?command, "whisper command");
            let answer = match command {
                Command::Help => HELP.to_string(),
                Command::LeaveParty if left => continue,
                Command::LeaveParty => {
                    left = true;
                    self.leave_party_for(s, &from)?
                }
            };
            self.answer(s, &from, &answer)?;
        }
        Ok(())
    }

    /// `!leaveparty` from `from`: what we answer.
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

    /// Whispers `text` to `to` when we may (level, `ANSWER_EVERY`).
    fn answer(&mut self, s: &Session, to: &str, text: &str) -> Result<(), ClientError> {
        let now = Instant::now();
        if self.my_level() < WHISPER_LEVEL || self.command_answered.is_some_and(|t| now.duration_since(t) < ANSWER_EVERY) {
            debug!(%to, text, "not answering the command");
            return Ok(());
        }
        self.command_answered = Some(now);
        info!(%to, text, "answered command");
        s.send(cm::chat_whisper(to, text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse("!leaveparty"), Some(Command::LeaveParty));
        assert_eq!(parse("  !LeaveParty "), Some(Command::LeaveParty));
        assert_eq!(parse("!leave"), Some(Command::LeaveParty));
        assert_eq!(parse("!leavegroup"), Some(Command::LeaveParty));
        assert_eq!(parse("!foo"), Some(Command::Help));
        assert_eq!(parse("!"), Some(Command::Help));
        assert_eq!(parse("leaveparty"), None);
        assert_eq!(parse("hi !leave"), None);
        assert!(!HELP.starts_with(['/', '.']));
    }
}
