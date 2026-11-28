# Notes for working on this repo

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

