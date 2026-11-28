# aion-botctl

A live terminal view of the bots in a running `aion-bot` process: every bot's stats, buffs and
debuffs, what its AI is doing and why, and how much time all bots have spent on each activity.

It reads `aion-bot`'s status API (`--api`), which only serves data: you can watch the bots but not
control them. The bot process does all the counting, so you can start, quit and restart
`aion-botctl` whenever you like without losing anything.

## Running it

Two terminals, from the repo root.

**1. Start the bots with the API on.** `make run` does this by default (`API=127.0.0.1:7878`):

```sh
make run BOTS=400-405 DURATION=600
```

Without make, add `--api` to the `aion-bot` command line:

```sh
./target/release/aion-bot --login 127.0.0.1:2106 --bots 400-405 --behavior quest \
  --nav nav --data "$AION_STATIC_DATA" --api 127.0.0.1:7878
```

**2. Start the view:**

```sh
make watch
```

or directly:

```sh
cargo build --release -p aion-botctl
./target/release/aion-botctl                         # --api 127.0.0.1:7878 by default
./target/release/aion-botctl --api 127.0.0.1:7900 --every-ms 500
```

| Option | Make variable | Default | What it does |
|---|---|---|---|
| `--api <addr>` (or `AION_BOT_API`) | `API` | `127.0.0.1:7878` | The address `aion-bot --api` listens on. `make run API=` turns the API off. |
| `--every-ms <ms>` | `WATCH_EVERY_MS` | `1000` | Time between updates (200 ms at least). |

You can start `aion-botctl` before the bots: the top line shows "not reachable" until the API
answers, and it keeps trying. The same happens when the bot process ends.

The API is plain HTTP with no password. Leave it on `127.0.0.1`. If you want to watch from another
machine, bind it to this machine's Tailscale address, since Tailscale encrypts the traffic.

## Screen

The top line shows the whole run: uptime, bots and how many are in the world, kills, deaths,
quests done, experience, memory used, and how old the data is.

### Tab 1: Bots

The table on the left has one row per bot: index, name (the account before a character is
chosen; gold for a group leader, aqua for another group member), race (Elyos green, Asmodian blue), class (colored by starting class: warriors blue, scouts
green, mages purple, priests gold, engineers orange, artists pink), level, map (by the server's region: Asmodae blue, Elysea
green, the Abyss pink, Balaurea red, others such as Panesterra and most instances uncolored), HP and MP bars, flight time (✈ while flying), the current
activity (each activity in its own color, the same as on the Time tab) and what the bot is doing
right now. Red rows are dead bots, grey rows are offline
(logging in, or waiting to reconnect).

The panel on the right (or below, on a narrow terminal) shows the selected bot in full:
- connection state, map and position, HP, MP, DP, flight time, speeds;
- the AI state, where it is walking and why, the quest task, the running job and the jobs waiting;
- its target, what hit it last, how many monsters are targeting it;
- group members, one per line: name, class, level, an `HP` bar (green, yellow below 60 %, red below
  30 %) and an `MP` bar (blue); names are gold for the leader and aqua for the others; ★ marks the leader, ▸ the member the bot follows, `(player)` a
  member who isn't a bot;
- buffs (▲ green) and debuffs (▼ red) with the time left;
- kinah, free bag slots, active quests, kills and deaths this run, experience this session, bind
  point, and how this bot's time splits between activities.

### Tab 2: Time spent

Time spent per activity this run: bot time, % of all bot time, a bar, and how many bots are on
that activity right now. Below it is the same split for what the bots' bodies were doing
(fighting, walking, flying, at an NPC, looting, …).

Activities: quest, grind, siege, instance, sell, broker, coin shop, train, gather, work order,
bind, escape, rest, follow group, flee, dead, idle, offline. Walking or flying to something counts
as that thing, so a long walk to a merchant counts as "sell".

## Keys

| Key | Where | What it does |
|---|---|---|
| `q`, `Ctrl-C` | both | quit |
| `Tab`, `1` `2`, `h` `l` (`←` `→`) | both | switch tabs (`h` Bots, `l` Time) |
| `j` `k` (`↓` `↑`), `Ctrl-n` `Ctrl-p` | both | next / previous bot (tab 1) or group (tab 2) |
| `g` / `G` (`Home` / `End`) | both | top / bottom of the list |
| `Ctrl-d` / `Ctrl-u` | both | half a page down / up |
| `Ctrl-f` / `Ctrl-b` (`PgDn` / `PgUp`) | both | a page down / up |
| `/` | both | edit the filter line (`Enter` keeps it, `Esc` undoes the edit) |
| `r` / `c` | both | cycle the race / class quick filter (all → each value → all) |
| `Esc` | both | clear all filters |
| `s` / `S` | Bots | next sort column (index, name, race, class, level, hp, map, activity) / reverse |
| `d` | Bots | show or hide the detail panel |
| `J` / `K` (`]` / `[`) | Bots | scroll the detail panel 3 lines down / up |
| `Ctrl-e` / `Ctrl-y` | Bots | scroll the detail panel 1 line down / up |
| `b` | Time | group by all bots / race / class / level band (1-9, 10-19, …) |
| `f` | Time | apply the Bots tab's filters to the time totals |

## Filter line

All terms must match. Text is not case-sensitive.

| Term | Matches |
|---|---|
| `race:asmo` (`r:`) | race starting with the text |
| `class:cle` (`c:`) | class starting with the text (`class:spirit` finds Spiritmasters, `class:aether` Aethertechs) |
| `lvl:25`, `lvl:20-30`, `lvl:>=40` (`level:`, `l:`) | level; also `<`, `<=`, `>` |
| `hp:<50`, `mp:<30` | HP / MP in percent |
| `map:altgard` (`m:`) | part of the map name, or the map id |
| `act:siege` (`a:`) | activity starting with the text (`act:work` for work orders) |
| `conn:recon` | connection state: `connecting`, `in world`, `reconnecting`, `stopped` |
| any other word | part of the name, account, "doing" or focus text, or the bot index |

Terms it can't read show in red after "not understood".

Example: `race:asmo class:cleric lvl:20-30 hp:<50`, then `l` and `f` to see what Asmodian
clerics of 20 to 30 spend their time on.

## The API

`aion-bot --api <addr>` serves JSON (the types are in `crates/aion-botview`):

| Path | Returns |
|---|---|
| `GET /api/bots` | `Vec<BotSummary>`: one row per bot |
| `GET /api/bots/{index}` | `BotDetail` of one bot (404 if there is no such bot) |
| `GET /api/process` | `ProcessView`: uptime, memory, every run counter |
| `GET /api/time` | `TimeView`: seconds per activity and per motion, for each bot |

```sh
curl -s 127.0.0.1:7878/api/bots/400 | jq '.summary.doing, .effects'
```
