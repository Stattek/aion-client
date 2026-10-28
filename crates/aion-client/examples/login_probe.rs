//! Logs one account into the login server and prints the play keys.
//! `cargo run -p aion-client --example login_probe -- 127.0.0.1:2106 bot0000 password`

use aion_client::{login, Identity};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let addr = args.get(1).map(String::as_str).unwrap_or("127.0.0.1:2106");
    let account = args.get(2).map(String::as_str).unwrap_or("bot0000");
    let password = args.get(3).map(String::as_str).unwrap_or("botpass");
    let mut id = Identity::for_bot("bot", 0, password);
    id.account = account.to_string();
    match login(addr, &id, None).await {
        Ok(r) => println!("OK {r:#?}"),
        Err(e) => println!("FAILED: {e}"),
    }
}
