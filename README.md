# aion-client

A headless Aion 4.8 client in Rust and a bot that plays on a Beyond Aion server, for functional and load
testing of the server.

The protocol behavior (packet order, field values, timers) follows the retail client as mapped in the
Ghidra project `aion_4_8.rep` (skill `aion-client-re`, references `minimal-client.md`, `chat-server.md`,
`server-differences.md`); byte layouts follow the server's `readImpl`/`writeImpl`.

## Crates

| Crate | What it is |
|---|---|
| `aion-proto` | Sans-IO: packet reader/writer, login Blowfish/RSA crypto, game XOR stream, opcode encoding, packet builders (`game::cm`) and decoders (`game::sm`, `login`). `game/opcodes.rs` is generated from the server source by `gen_opcodes.py`. |
| `aion-client` | tokio client: `login()` (login server), `Session` (game server: connect, character list/create, enter world, quit), `GameConn` (reader/writer tasks, retail timers), `World` (state from server packets), `movement::Mover` (point-to-point CM_MOVE). |
| `aion-bot` | Runs N bots: auto-created accounts, a character per account, then hunt/wander/idle. |

## Running bots

```sh
cargo build --release -p aion-bot
# 10 hunting bots for 10 minutes, accounts bot0100..bot0109 (auto-created by the login server)
./target/release/aion-bot --login 127.0.0.1:2106 --count 10 --first 100 --duration 600
# RUST_LOG=info,aion_bot=debug for per-bot decisions, aion_client=trace for every packet
```

Options: `--behavior hunt|wander|idle`, `--race elyos|asmodian|mixed`, `--prefix`, `--password`,
`--server <id>`, `--stagger-ms`, `--report-every <s>`. A status line with counters (in world, logins,
disconnects, kills, deaths, attacks, rejected attacks, loots, moves, packets) is printed periodically.

Each bot gets its own MAC (`02-B0-…`) and disk serial, because the server allows only 2 clients per
IP + MAC (`gameserver.security.multi_client.max_clients_per_computer`).

## What a bot does (retail-like)

1. Login server: SM_INIT → CM_AUTH_GG → CM_LOGIN (RSA) → CM_SERVER_LIST → CM_PLAY.
2. Game server: SM_KEY → CM_VERSION_CHECK + CM_TIME_CHECK → CM_L2AUTH_LOGIN_CHECK → CM_MAC_ADDRESS →
   SM_L2AUTH_LOGIN_CHECK → CM_CHARACTER_LIST → (CM_CREATE_CHARACTER: level-1 warrior) → CM_ENTER_WORLD →
   SM_PLAYER_SPAWN → CM_LEVEL_READY.
3. Background timers: CM_PING every 180 s, CM_PLAYER_LISTENER every 300 s, the in-world CM_TIME_CHECK
   schedule, disconnect after 300 s without server packets.
4. Cutscenes: SM_PLAY_MOVIE is answered with CM_PLAY_MOVIE_END after a few seconds (the server drops
   CM_MOVE while a cutscene is playing).
5. Hunt: nearest attackable NPC (level ≤ own + 2) within 30 m → CM_TARGET_SELECT → walk (CM_MOVE start,
   1 s updates, stop) → CM_ATTACK at the attack speed from SM_STATS_INFO → loot sparkles (CM_START_LOOT,
   CM_LOOT_ITEM) → repeat; wander around the spawn when there is nothing to fight; CM_REVIVE at the bind
   point after dying.
6. Shutdown: CM_MAY_QUIT, wait 11 s, CM_QUIT.

## Known limits

- No geodata: moves are straight lines with interpolated z; targets behind obstacles get blacklisted
  after the server rejects the attack.
- Skills, quests, chat server, groups and trading are not implemented yet.
- After a login whose game connection never happened, the login server answers ALREADY_LOGIN (7) for a
  while; the bot waits 60 s and retries.
