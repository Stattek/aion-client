# Notes for working on this repo

## Makefile

- Keep it as simple as possible: few recipes, plain commands, nothing clever (no awk or sed to generate `help`, for
  example). `help` is plain `echo` lines, one per recipe.
- A recipe without any variables does the sensible thing. A variant is a variable (`make run FIRST=siege`), not
  another recipe.
- Variables are explained in the comments at the top of the Makefile, not in `help`.

## Logging

- Every log line about a bot names both the bot's index (`--bots`, internal) and its character
  name (what players and GMs see). A bot's own lines get both from its span: `bot{n=400 name=Botpk}`
  (`main.rs` creates it, `bot.rs` `session` records the name once the character is chosen). Don't
  log outside that span for a bot.
- A line that names *another* character logs it with `coord::BotName(name)`: our bots show as
  `Bottt(n=513)`, players as their plain name.
- New log lines that refer to a bot by index or object id alone should add the name too where it is
  at hand, and the reverse.

## Jobs and immediate actions

- **A job** is anything long-running that can take a bot away from its quest: a walk to a specific
  NPC or place, possibly far, and time spent there (merchant, broker, coin shop, a master, skill-up
  gathering trips, work orders, sieges). Jobs go through `bot/jobs.rs` (`JobQueue`): quests come
  first, a job waits for a break after the quest and gains weight while it waits, so it is never
  starved.
- **Immediate** is anything that needs action now: fighting what attacks us, healing, resting,
  escaping, looting next to us, making room in the cube, the group (assist, follow), binding near
  where we keep dying. These run at once and are never queued.
- Adding a job: a `JobKind` with its base weight and aging rate (the table in `jobs.rs`), `ask` the
  queue right before the step sets out (a plan already started goes on), `done` when it ends or
  fails, `drop` when it isn't wanted any more.

## Retail client reference (Ghidra project)

- `ghidra_project/aion_4_8.rep/` is the Ghidra project of the retail 4.8 client. It is a separate git repo,
  ignored by this one: commit changes there from inside it.
- For how the retail client behaves (packet fields, order, timers, checks), use the `aion-client-re` skill
  (`.claude/skills/aion-client-re`, a symlink into the project). Read its `references/address-map.md`,
  `minimal-client.md` and `server-differences.md` before digging in the binaries, and record new findings there.
- Client binaries are in `ghidra_project/aion_4_8.rep/aion_bin64/` (mostly `game.dll`). The skill's scripts and
  objdump read them directly; the Ghidra MCP tools are only there when Ghidra is running and connected.
- Don't edit Ghidra's own database (`idata/`, `user/`, `versioned/`, `project.prp`, `projectState`) by hand.

## Server reference (aion-server)

- `aion-server/` is a submodule: the Beyond Aion server the bots play on. The bots read
  `game-server/data/static_data` and `game-server/data/handlers` at run time; navmeshes come from
  `game-server/data/geo`. Its source is the reference for `readImpl`/`writeImpl` layouts.
- The live server may run another branch (`my-server` has its own rates and NPC HP): check which one before
  concluding from the submodule how the live server behaves.
- Tests skip the server-data checks when `AION_STATIC_DATA` is unset; `make test` sets it.
