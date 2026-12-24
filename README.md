# aion-client

A headless Aion 4.8 client in Rust and a bot that plays on a Beyond Aion server, for functional and load
testing of the server.

Only run the bots on a server you run yourself, or whose owner has agreed to it: they log in as many clients and
play without anyone at the keyboard.

The protocol behavior (packet order, field values, timers) follows the retail client; byte layouts follow the
server's `readImpl`/`writeImpl`.

## Crates

| Crate | What it is |
|---|---|
| `aion-proto` | Sans-IO: packet reader/writer, login Blowfish/RSA crypto, game XOR stream, opcode encoding, packet builders (`game::cm`) and decoders (`game::sm`, `login`). `game/opcodes.rs` is generated from the server source by `gen_opcodes.py`. |
| `aion-data` | Loads the server's `static_data`: `skills/skill_templates.xml` (cost, cooldown, cast time, range, chain, weapon, motion) and `skills/motion_times.xml`, and computes skill hit times exactly like the server's `Skill.updateHitTime`. Quests (`quests`): templates (`quest_data.xml`), the NPCs/monsters/items/zones each quest's logic registers (`quest_script_data/*.xml` and the Java handlers in `data/handlers/quest`, plus which NPC a handler checks at which step), NPC spawn spots, NPC templates (with tribe, for which race an NPC serves), zone centers, gatherable materials, kinah shops and crafted items; which SETPRO button a handler takes at which quest var. Travel (`travel`): teleporters, portals, flight paths and windstreams, flying rings, the map list. |
| `aion-nav` | Navmeshes from the server's geodata (`data/geo`: `models.mesh`, `<map>.geo`, heightmap PNGs) built with rerecast (Recast port) into 60 m tiles, and path/height queries with landmass. Binary `aion-nav-build` (`make nav`) writes `<mapId>.nav`, `doors.txt` and `shields.txt`. |
| `aion-client` | tokio client: `login()` (login server), `Session` (game server: connect, character list/create, enter world, quit), `GameConn` (reader/writer tasks, retail timers), `World` (state from server packets), `movement::Mover` (CM_MOVE along a path of corners, z following the ground), `combat::SkillBook` (skill choice, cooldowns, chains, hit times, server refusals). |
| `aion-bot` | Runs N bots: auto-created accounts, a character per account, then hunt/wander/idle. |
| `aion-botview` | The status API's JSON types (`aion-bot --api`), shared by `aion-bot` and `aion-botctl`. |
| `aion-botctl` | Live terminal view (ratatui) of a running `aion-bot --api`: every bot's stats, buffs, task and job, filters and sorting, and the time all bots spent per activity. `make watch`; see [its README](crates/aion-botctl/README.md). |

## Server data

The bots read skills, quests, NPCs, items and travel from the server's `game-server/data/static_data` (and the
quest and instance handlers next to it); navmeshes are built from `game-server/data/geo`. The `aion-server`
submodule has all of it: `git submodule update --init` after cloning. Only the files are read, the server
doesn't have to be built. The data should match the server the bots play on, so the Makefile prefers
`~/aion_servers/game-server/data` when it exists; `make run SERVER_DATA=<dir>` picks another.

## Building navmeshes

```sh
make nav                    # every missing navmesh (155 maps, ~20 min on 4 cores, 1.3 GB), doors.txt, shields.txt
make nav MAP=210010000      # one map again (~20 s, 25-30 MB for a start zone)
make nav REBUILD=1          # all of them again
```

This runs `aion-nav-build`, which has the same defaults; `--obj <dir>` also writes OBJ files to look at.

Tiles are built independently, then stitched: each tile's border edges get the neighbour's split points
and both take the same heights, because landmass only links tiles whose edges match in 3D. Doors and other
objects that can despawn are left out (treated as open). Rebuild after changing the geodata or `BuildParams`.

## Running bots

```sh
cargo build --release -p aion-bot
# 12 hunting bots (two of each starting class) for 10 minutes, accounts bot0400..bot0411 (auto-created)
AION_STATIC_DATA=aion-server/game-server/data/static_data \
  ./target/release/aion-bot --login 127.0.0.1:2106 --count 12 --first 400 --class mixed --duration 600 --nav nav
# RUST_LOG=info,aion_bot=debug for per-bot decisions, aion_client=trace for every packet
```

Options: `--behavior quest|hunt|wander|idle`, `--quests campaign|side|all|campaign-first` (with
`quest`; default all: active campaign quests before active side quests, new quests only when nothing
active can move; campaign-first: a campaign quest whenever one can move, including picking up an
available one ahead of open side quests, and side quests only while the campaign is blocked by level
or a prerequisite, those a campaign quest requires first), `--race elyos|asmodian|mixed`,
`--class warrior|scout|mage|priest|engineer|artist|mixed` (new characters only),
`--pvp off|defend|pvp|mixed` (players of the other race; default off: run from them; defend, also a
bare `--pvp`: fight those who attack when the odds are good; pvp: attack the ones in sight too;
mixed: each bot one of the last two by its name; a party goes by its leader, `make run PVP=…`),
`--advanced-class mixed|first|second|<names>` (the class picked at Ascension, quest 1006 / 2008, the
same for an account every run: mixed alternates the two options between bots; names like
`templar,ranger,sorcerer,cleric,gunner,bard` give one per starting class; the quest's own
`case SETPROn: … setPlayerClass` buttons are read from its handler and only the chosen one is pressed), `--data <static_data>` /
`AION_STATIC_DATA` (enables skills; without it bots only auto-attack), `--nav <dir>` / `AION_NAV_DIR` (navmeshes;
without them, or on a map without a `.nav`, bots move in straight lines), `--attack-hit-ms`, `--prefix`, `--password`,
`--server <id>`, `--stagger-ms`, `--report-every <s>`. A status line with counters (in world, logins,
disconnects, kills, deaths, attacks, rejected attacks, loots, moves, moves without a path, packets) is printed periodically.

Each bot gets its own MAC (`02-B0-…`) and disk serial, because the server allows only 2 clients per
IP + MAC (`gameserver.security.multi_client.max_clients_per_computer`).

## What a bot does (retail-like)

1. Login server: SM_INIT → CM_AUTH_GG → CM_LOGIN (RSA) → CM_SERVER_LIST → CM_PLAY.
2. Game server: SM_KEY → CM_VERSION_CHECK + CM_TIME_CHECK → CM_L2AUTH_LOGIN_CHECK → CM_MAC_ADDRESS →
   SM_L2AUTH_LOGIN_CHECK → CM_CHARACTER_LIST → (CM_CREATE_CHARACTER: level-1 character of the chosen starting class) → CM_ENTER_WORLD →
   SM_PLAYER_SPAWN → CM_LEVEL_READY.
3. Background timers: CM_PING every 180 s, CM_PLAYER_LISTENER every 300 s, the in-world CM_TIME_CHECK
   schedule, disconnect after 300 s without server packets.
4. Cutscenes: SM_PLAY_MOVIE is answered with CM_PLAY_MOVIE_END after a few seconds (the server drops
   CM_MOVE while a cutscene is playing).
5. Hunt: nearest attackable NPC (level ≤ own + 2) within 30 m → CM_TARGET_SELECT → draw the weapon
   (CM_EMOTION ATTACKMODE; put away again after 10 s without fighting) → walk along the navmesh path (CM_MOVE start
   per corner, 1 s updates, stop; targets without a path, or only a long detour, are skipped) to melee range, or to ~15 m for classes with ranged skills → face the target → skills
   from SM_SKILL_LIST (self heal under 50 % HP, self buffs, chain follow-ups, then the offensive skill with
   the longest cooldown; CM_CASTSPELL with the server's own hit-time formula, standing still while casting,
   waiting out the animation before the next skill) → CM_ATTACK between skills (hit delay ≈ 35 % of the
   attack speed, the observers' clients animate the swing with it) → loot sparkles (CM_START_LOOT,
   CM_LOOT_ITEM) → repeat; rest under 50 % HP; wander around the spawn when there is nothing to fight;
   CM_REVIVE at the bind point after dying.
6. Quests (`--behavior quest`, needs `--data` and best with `--nav`): hand in finished quests, advance
   started ones (campaign first), else pick up a quest from SM_NEARBY_QUESTS (the server's list of quests
   startable on this map); hunt when nothing can be advanced.
   - Objectives come from the server data: kill counters (`quest_kill`), items to collect (`quest_drop`:
     kill and loot, or use objects such as grain sacks), talk NPCs (ordered by which step the handler checks
     them at), quest zones. NPCs are found by their spawn spots and walked to along the navmesh.
   - Dialogs go as in retail: CM_SHOW_DIALOG → SM_DIALOG_WINDOW → CM_DIALOG_SELECT (QUEST_SELECT on the NPC's
     quest list, then a button per page) → CM_CLOSE_DIALOG. Retail takes the buttons from its HTML dialog
     files, which aren't available, so the bot presses the likely ones (accept, SETPROn for page SELECTn,
     reward, item check) and reads the answer: the server echoes an action no handler took as a page with the
     same number. SET_SUCCEED (marks a collect quest done without checking the items) is never pressed.
   - Finished `can_report` quests without a reward choice are handed in from the journal (action 108).
   - Items no monster drops are gathered (CM_GATHER on ore/plants that yield them) or bought
     (merchant dialog → BUY → SM_TRADELIST → CM_BUY_ITEM).
   - Buttons the quest's Java handler takes at the current quest var are pressed first, those it
     takes only at other vars last (e.g. 1002: Daminu's hand-in instead of re-entering Karamatis).
   - A quest that makes no progress after a few tries is left alone for 10 minutes.
   - Jumps, drops and glides: when walking can't reach a goal (`aion_nav::links`), the bot looks
     at the open edges (not tile seams) of the goal's piece of navmesh, within 40 m, for a point
     just beyond the edge that it can walk to and leap from: a drop of up to 9.5 m (fall damage
     starts above 10 m), a jump up to 1.5 m or across up to 3.5 m, or (Daevas, flight not on
     cooldown) a glide down up to 45 m and across up to 16 m, sinking at least a third of the
     distance; then the same out of its own piece. It walks to that point and sends CM_MOVE:
     towards the landing (drop), with a rising direction vector (jump: the server's `jumping`), or
     GLIDE (`switchToGliding`), FALL (or GLIDE) updates in the air, FALL at the landing to end a
     glide, then STOP (`stopFalling`). As a last resort a goal within 30 m of reachable navmesh is
     walked to in a straight line. The server doesn't check jumps or walking against the terrain;
     the leaps don't check for walls either.
   - Walking: a path that passes a pack (aggressive monsters within 8 m of each other, within
     10 m of the path) is replaced by one through a point 25–40 m to the side of it, if that is at
     most 1.6× as long and passes fewer of them. Lone aggressive monsters near the path are pulled
     and killed one at a time; whatever hits the bot is fought first.
8. Travel: NPCs, monsters, zones, flying rings and windstreams on other maps are reached through
   teleporters (dialog AIRLINE_SERVICE → SM_TELEPORT_MAP → CM_TELEPORT_SELECT → teleport animation →
   CM_TELEPORT_ANIMATION_DONE) and portals (use bar or a dialog button), routed breadth first over
   the ones that serve the bot's race and whose required quest/level it has. Flight transports
   (all of them start and end on the same map) are shortcuts: taken when the navmesh can't reach a
   goal, or when walk + flight is under 70 % of the walk; the bot reports CM_MOVE_IN_AIR along the
   path every second and lands with CM_EMOTION LAND_FLYTELEPORT at the path's end. Quest flights
   (SM_EMOTION START_FLYTELEPORT from a handler) are flown the same way. Windstreams: fly to the
   first point that allows entry, CM_WINDSTREAM ENTER → ENTERED, CM_MOVE_IN_AIR along it, LEAVE at
   the last exit point → LEFT. Flying (Daevas: Ascension quest 1006 / 2008 done; level 10 alone
   isn't enough for the server): a quest goal the navmesh can't reach is flown to when the whole
   route (take-off, cruise 4–25 m above the higher end, landing at most 8 m above the goal) stays in
   the fly area — the whole map on maps with the `FLY` flag (the Abyss) minus `NO_FLY` zones,
   elsewhere only inside `FLY` zones — and fits the flight time (SM_FLY_TIME; 1 per second, with an
   8 s margin; the bot waits on the ground for it to regenerate when the maximum is enough).
   CM_EMOTION FLY, moving only once the server answers with our SM_EMOTION FLY, CM_MOVE straight
   along the route, CM_EMOTION LAND at the end; a landing by the server (flight time, fly area)
   drops the bot to the ground. Flying rings and windstream entries take off the same way.
   Flying needs no navmesh, so it goes through hills: the server doesn't check flight against the
   geodata. In an instance with nothing to do: CM_INSTANCE_LEAVE after 30 s;
   after 3 min, log out until the server destroys the empty instance (600 s), then log in at its exit.
9. Groups (`--behavior quest|hunt`): bots group up on their own through the group finder board
   (per race), with bots on the same map within 3 levels, up to 6 per group. A solo bot looks at
   the recruitments every minute (CM_FIND_GROUP 0): it applies to a fitting one (6, text
   `Can help @<map>`), or posts its own (2, `Group up @<map>`) and invites fitting applicants (4,
   every 20 s; CM_INVITE_TO_GROUP). Of two solo recruiters on one map, the one with the higher
   object id withdraws (1) and applies to the other. A leader whose group isn't full posts again
   every 2 minutes (joining takes the solo recruitment down). Dying 3 times in 20 minutes makes a
   solo bot recruit at once. Entries without a map (players) are matched by level only. Every bot
   accepts group invites, from bots or players (SM_QUESTION_WINDOW 60000 → CM_QUESTION_RESPONSE).
   Quests in a group: the bots of one group (in one process) post their next quest goal to a shared
   coordinator, and one member at a time drives: it does its quest tasks and waits up to 30 s for
   members more than 30 m behind, while the others follow it (SM_GROUP_MEMBER_INFO positions, every
   2 s while it moves; travelling to its map when needed), fight what it fights (its SM_ATTACK /
   SM_CASTSPELL_RESULT targets) and what hits a member, and leave pulling to it. Kills count for
   every member with the quest within range (`PlayerTeamDistributionService`), so shared kill and
   drop quests move together; a member whose own goal is within 25 m (a hand-in, an object) does it
   while the group stands there. A driver keeps its turn while its quest moves (up to 10 minutes,
   else 4), and gives it up when it has nothing to do; the next is the member whose goal quest the
   most others have, then the nearest, then whoever drove least recently. So that members have the
   same quests, a bot grouped with another bot shares its active quests one every 2 s
   (CM_QUEST_SHARE; again for every new member), and a member that would do the quest accepts the
   offer (SM_QUEST_ACTION 5 → CM_DIALOG_SELECT(sharer, 1002, 1, 4, quest); campaign quests are
   `cannot_share`). A group led by a player follows the player. Bots with heals that can target others
   heal the member who lost the most HP in the last 10 s (the tank), or the lowest one under 35 %,
   ourselves included: CM_TARGET_SELECT on the member first (the server casts at the selected
   target, not the id in CM_CASTSPELL), the enemy again afterwards. A member leaves a group whose
   leader has been offline for 3 minutes (CM_PLAYER_STATUS_INFO 6). `--recruit-first` makes the
   run's first bot recruit at once (for testing).
10. Obelisks (`--behavior quest`): a death counts as far when the bot revives more than 300 m from
    where it died (or on another map). After 2 far deaths in 30 minutes, or one more than 800 m
    away, it binds at the obelisk of its race nearest to where it died (within 350 m, and less than
    half as far from there as the current bind point), but only with at least 4× the price on hand
    and 300 kinah left after paying (`bind_points.xml`). CM_SHOW_DIALOG on the obelisk →
    SM_QUESTION_WINDOW 160012 → CM_QUESTION_RESPONSE yes → SM_BIND_POINT_INFO. `--bind-first`
    makes the run's first bot bind at the nearest other obelisk at once (for testing).
11. Gear: every 15 s out of a fight the bot puts on the owned item that improves its slot most
    (`items/item_templates.xml`): wearable when the class's `restrict` level is reached
    (0 = never), `restrict_max` and race allow it, and a mastery passive from SM_SKILL_LIST allows
    the armour type or shield (`armormastery`, `shieldmastery`); weapons stay in the class's
    starting group (the skill book assumes it). Scores: weapons by damage per second (casters:
    plus magic boost and accuracy), armour and accessories by defence, resist, HP and evasion,
    plus attack stats for the class's kind (physical or magical); rings and earrings go to the
    free or weaker hand. CM_EQUIP_ITEM → SM_INVENTORY_UPDATE_ITEM (EQUIPPED_SLOT blob entry). An
    equip the server ignores is usually an unidentified item: CM_TUNE (no scroll) identifies it
    in 5 s of standing still, then the equip is sent again (3 tries). Quest rewards: the
    selectable reward that improves the bot's gear most is taken.
12. Shutdown: CM_MAY_QUIT, wait 11 s, CM_QUIT.

What is planned next is in [TODO.md](TODO.md).

## Known limits

- Navmesh: doors are always treated as open; jumps, drops and glides are found only near the two
  ends of a failed path (not along the way), and don't check for walls. Recast
  contours that can't be triangulated are dropped (a few small holes per map).
- When retail draws and sheathes its weapon is not mapped yet (see `minimal-client.md` item 10).
- The CM_ATTACK hit delay is an estimate (retail reads it from its animation files); confirm visually.
- Skills with start conditions other than chain/weapon/HP/MP/DP (stealth, charge, …), toggles, and
  party/target heals are skipped. Starting weapons are assumed for the skill weapon checks.
- No inventory management: bags eventually fill up with loot.
- Gear: no dual wielding, no wings, plumes, stigmas, manastones or enchanting; bags still fill up.
  The class is the current one (SM_STATS_INFO; quests and gear allowed for the starting class stay
  allowed, as on the server); skills follow the weapon in hand, and another weapon group the bot has
  mastery for is only taken if at least 80 % as many of its skills work with it.
- Quests: `aion-bot --audit-quests [--nav nav]` lists, per race, what every campaign and side
  quest needs and which of that the bot does, and checks flight transports and teleport destinations
  against the navmesh. Not done: PvP kill quests (13 per race: the server counts only player kills),
  crafted items, and items that come from elsewhere (reward shops, other quests' rewards, world
  drops); repeatable/event/crafting quests.
- Chat server, groups and trading are not implemented yet.
- After a login whose game connection never happened, the login server answers ALREADY_LOGIN (7) for a
  while; the bot waits 60 s and retries.

## License

GPL-3.0, see [LICENSE](LICENSE). Parts come from the [Beyond Aion server](https://github.com/beyond-aion/aion-server)
(GPL-3.0): the opcode table, the map outlines and names in `crates/aion-botctl/map-names.json`, and formulas and checks
ported from its code. `vendor/landmass` is a patched copy of [landmass](https://github.com/andriyDev/landmass) under its
own license (MIT or Apache-2.0, see its folder).
