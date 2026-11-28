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
