//! Logs in, creates a character if the account has none, enters the world and logs every
//! server packet for a while.
//! `cargo run -p aion-client --example enter_world -- 127.0.0.1:2106 bot0000 botpass 60`

use std::time::Duration;

use aion_client::{Identity, Session};
use aion_proto::game::types::{Gender, Race, StartClass};

#[tokio::main]
async fn main() {
    tracing_subscriber_init();
    let args: Vec<String> = std::env::args().collect();
    let addr = args.get(1).cloned().unwrap_or_else(|| "127.0.0.1:2106".into());
    let account = args.get(2).cloned().unwrap_or_else(|| "bot0000".into());
    let password = args.get(3).cloned().unwrap_or_else(|| "botpass".into());
    let seconds: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(30);

    let mut id = Identity::for_bot("bot", 0, &password);
    id.account = account.clone();
    let mut s = match Session::connect(&addr, id, None).await {
        Ok(s) => s,
        Err(e) => return println!("connect FAILED: {e}"),
    };
    println!("characters: {:?}", s.characters.iter().map(|c| (&c.name, c.object_id, c.level)).collect::<Vec<_>>());
    let character = match s.characters.first().cloned() {
        Some(c) => c,
        None => {
            let name = format!("Botty{}", letters(&account));
            match s.create_character(&name, Gender::Male, Race::Elyos, StartClass::Warrior).await {
                Ok(c) => c,
                Err(e) => return println!("create FAILED: {e}"),
            }
        }
    };
    println!("entering world as {} ({})", character.name, character.object_id);
    match s.enter_world(character.object_id, Duration::from_secs(3)).await {
        Ok(spawn) => println!("spawned {spawn:?}"),
        Err(e) => return println!("enter world FAILED: {e}"),
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        match tokio::time::timeout_at(end, s.next_packet()).await {
            Err(_) => break,
            Ok(Ok(p)) => println!("<- {} ({}) {} bytes", p.name(), p.index, p.payload.len()),
            Ok(Err(e)) => return println!("disconnected: {e}"),
        }
    }
    println!("quitting");
    let _ = s.quit(false).await;
}

/// Maps the digits of an account name to letters (character names must match [a-zA-Z]{2,16}).
fn letters(account: &str) -> String {
    account.chars().filter(|c| c.is_ascii_digit()).map(|c| (b'a' + (c as u8 - b'0')) as char).collect()
}

fn tracing_subscriber_init() {
    // examples avoid the tracing-subscriber dependency; RUST_LOG is ignored here
}
