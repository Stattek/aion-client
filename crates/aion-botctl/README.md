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
| `--no-animation` | | off | Nothing moves or fades, and no opening screen once the bots answer. |
| `--no-mouse` | | off | Leaves the mouse to the terminal, to select text without holding Shift. |
| `--maps <dir>` (or `AION_MAPS`) | `MAPS` | `maps` | Pictures of the maps for the World tab (see [Map pictures](#map-pictures)). |

You can start `aion-botctl` before the bots: the opening screen with the two sides' logos waits
until the API answers. It comes back 10 seconds after the bot process ends; any key then shows the
last data again.

The API is plain HTTP with no password. Leave it on `127.0.0.1`. If you want to watch from another
machine, bind it to this machine's Tailscale address, since Tailscale encrypts the traffic.

## Screen

From 120x34 on, the header has each side's logo with its bots in the world, their median and average level (`lvl med 31 avg 30.4`; below 128 columns `lvl 31 avg 30.4`) and
how many are dead, and between them experience, quests, kills and deaths: per hour (over the last 10
minutes, or the whole run during this view's first minute), a graph of those 10 minutes, and the
total. Smaller terminals get one line. The tab line shows how many bots need a look.

The events above the last line are deaths, level-ups and lost connections since this view started.
Click one to go to its bot.

Colors are 24-bit when the terminal says it has them (`COLORTERM`), else the nearest of 256.

### Tab 1: Bots

The table has one row per bot: index, name (the account before a character is chosen; gold for a
group leader, aqua for another group member), race (Elyos green, Asmodian blue), class (colored by
starting class: warriors blue, scouts green, mages purple, priests gold, engineers orange, artists
pink), level, map (by the server's region: Asmodae blue, Elysea green, the Abyss pink, Balaurea red,
others uncolored), HP and MP bars, flight time (✈ while flying), deaths this run, experience this
session, the current activity (in its color of the Time tab) and what the bot is doing right now. On
a narrow terminal the less important columns go, so that "doing" stays readable. Red rows are dead
bots, grey rows are offline (logging in, or waiting to reconnect). A row lights up red for a death
and gold for a level-up.

The panel on the right (or below, on a narrow terminal) shows the selected bot in four views (`v`):
- **Overview**: why it needs a look, HP, MP and experience, its target and what is on it, the AI's
  state, goal, quest task and jobs, kinah, bags, speed and bind point.
- **Group**: one line per member with class, level, HP and MP bars; ★ marks the leader, ▸ the member
  the bot follows, `(player)` a member who isn't a bot.
- **Effects**: debuffs (▼ red), then buffs (▲ green), with the time left.
- **History**: kills, deaths, experience per hour, the jobs done, how its time splits between
  activities, and its events.

### What needs a look

`!` lists the bots that need one, the worst first; `Enter` or a click goes to the bot. They are:
offline (reconnecting, or stopped with an error), dead, dead 3 times or more within 10 minutes, below
30 % HP, or idle for 3 minutes. Deaths and idle time count from when this view started.

### Tab 2: Time spent

Time spent per activity this run: bot time, % of all bot time, a bar, and how many bots are on
that activity right now. Below it is the same split for what the bots' bodies were doing
(fighting, walking, flying, at an NPC, looting, …).

Activities: quest, grind, siege, instance, sell, broker, coin shop, train, gather, work order,
bind, escape, rest, follow group, flee, dead, idle, offline. Walking or flying to something counts
as that thing, so a long walk to a merchant counts as "sell".

### Tab 3: World

A live map of one game map, north up. `b` switches what is behind the bots (the title says which):
- **map**: the game's own map in faint ASCII, in its own colors, over a dark tint of them. A map without a picture (`no map image`) shows the navmesh.
- **navmesh**: where bots can walk (higher ground is lighter); a map without one gets a plain grid.

Reshanta has three layers above each other, and the map shows one: **Lower**, **Core** (the Eye of Reshanta
with the Divine Fortress) or **Upper**. By itself it shows the selected bot's layer, else the one with the most
bots; `z` picks one. Bots on the other layers are small grey dots, and the title counts them. The navmesh view
shows all layers at once, as it only knows the highest ground.

On it:
- **Places** have their names as on the game's own maps, instances too, quietly in the land's color. Smaller ones show from
  zoom 2.2 on. A name makes way for a bot's name or an X; `p` hides them all. The card of a bot or X says
  where it is ("Beluslan, Malek Mine"). They come from `map-names.json`: the spelling of the game's maps, the
  outlines of the server's zones.
- **Motion**: water shimmers (in Reshanta, aether twinkles), lava smoulders, sparks fly around fighting bots (three or more together glow), a ring spreads
  from the selected bot, and another map sweeps in. `--no-animation` turns it all off.
- **Zoomed in**, move the map with the mouse, `H` `J` `K` `L` or Shift-arrows. The overview in the corner
  shows which part is in sight, and the bots.
- **Bots** are squares in their side's color that glide along with a fading trail; ◇ is a flying one,
  and one that flickers orange is fighting. Lines join a group's members within 100 m of its leader;
  farther ones hang on loose yellow dots. From zoom 3 on every bot has its name. The selected one has
  the same shape, bigger and nearly white, in a ring on a glow of its side's color.
- **Deaths** stay for the whole run as a red `X`, or `X5` for five near each other. A fresh one flashes
  white and red with rings, and its X blinks for 3 seconds. Select one (click, `n`) to see who died
  there, when and to what. A level-up is a gold burst.
- **Maps** on the left are by region and name, with the bots on each: the busiest gold, empty ones dim.
  Instances and Panesterra show under their region or "Other" while a bot is there.
- **Leaders** on the right: experience per hour (last 10 minutes), longest alive, most deaths. A row
  lights up when a bot gains a place. Below is the selected bot or X.

The filters of the Bots tab apply here too. Narrow terminals lose the leaders first, then the map
list, then the trails.

## Keys

| Key | Where | What it does |
|---|---|---|
| `q`, `Ctrl-C` | all | quit |
| `Tab`, `1` `2` `3`, `h` `l` (`←` `→`) | all | switch tabs (`h` the one before, `l` the next) |
| `j` `k` (`↓` `↑`), `Ctrl-n` `Ctrl-p` | all | next / previous bot (tabs 1 and 3) or group (tab 2) |
| `g` / `G` (`Home` / `End`) | all | top / bottom of the list |
| `Ctrl-d` / `Ctrl-u` | all | half a page down / up |
| `Ctrl-f` / `Ctrl-b` (`PgDn` / `PgUp`) | all | a page down / up |
| `/` | all | edit the filter line (`Enter` keeps it, `Esc` undoes the edit) |
| `r` / `c` | all | cycle the race / class quick filter (all → each value → all) |
| `?` | all | all keys |
| `!` | all | the bots that need a look; `Enter` goes to one, `Esc` closes |
| `Esc` | all | clear all filters (closes an open window first; on World it first lets go of the selected X, then of the bot) |
| `s` / `S` | Bots | next sort column (index, name, race, class, level, hp, map, activity, deaths, xp) / reverse |
| `v` / `V` | Bots | next / previous view of the detail panel |
| `d` | Bots | show or hide the detail panel |
| `J` / `K` (`]` / `[`) | Bots | scroll the detail panel 3 lines down / up |
| `Ctrl-e` / `Ctrl-y` | Bots | scroll the detail panel 1 line down / up |
| `b` | Time | group by all bots / race / class / level band (1-9, 10-19, …) |
| `f` | Time | apply the Bots tab's filters to the time totals |
| `]` / `[` | World | next / previous map in the list |
| `}` / `{` | World | next / previous map with bots on it |
| `+` / `-`, `0` | World | zoom in (to the selected bot or X) / out, the whole map |
| `H` `J` `K` `L`, Shift-arrows | World | move the zoomed map left, down, up, right (or drag it) |
| `p` | World | hide or show the names of places |
| `b` | World | what is behind the bots: the game's map or the navmesh |
| `z` | World | Reshanta's layer: by itself, lower, core, upper |
| `f` | World | follow the selected bot, to other maps too |
| `a` | World | tour: goes where bots die or level up, else from map to map |
| `n` / `N` | World | next / previous X, the latest first |
| `x` | World | hide or show the Xs |
| `Enter` | World | the selected bot (or who died there) in the Bots tab |

The mouse works too: click a bot, tab, column title (again to reverse), detail view or event; the
wheel moves the selection, scrolls the details or zooms the map. Hold Shift to select text, or use `--no-mouse`.

## Map pictures

`make maps` turns the pictures in `maps/images` into `maps/<map id>.map` (`<map id>-<layer>.map` for Reshanta), which the
World tab reads (restart the viewer to see new ones). It crops them to the map and removes icons and printed names.
Pictures already in `maps/images` are used as they are; missing ones are downloaded from the Aion wiki with
`curl` and kept there (`make maps DOWNLOAD=0` leaves those maps out instead). `maps/` is not in git, since the
art is the game publisher's. Files made before the maps had color don't
count (`no map image`): run `make maps` again.

`map-images.json` lists each picture: its file name, where it comes from, and where it lies. To use a
picture of your own, save it under that `file` name and fit the entry to it. To add a map, put its picture
in `maps/images` and add an entry:
- `crop`: the map in the picture, in pixels (left, top, right, bottom).
- `north_west` and `size`: the game coordinates (x, y) of the crop's north-west corner, and its meters
  south and east. The game's full zone maps are `[0, 0]` and the map's size.
- `layer`: `lower`, `core` or `upper`, for Reshanta only.
- `hide` (icons, like `crop`), `outline` (corners of a map drawn on paper), `turned` (degrees to turn it
  clockwise to have north up: 90, 180 or 270; `size` is of the turned picture) and
  `blue_sky` (Reshanta) are optional.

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
| `GET /api/deaths/{from}` | `DeathsView`: this run's deaths but the first `from`, with place and killer |
| `GET /api/terrain/{map}` | `TerrainView`: a map's walkable ground from above (404 without a navmesh) |

```sh
curl -s 127.0.0.1:7878/api/bots/400 | jq '.summary.doing, .effects'
```
