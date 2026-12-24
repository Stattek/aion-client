---
name: bot-log-analysis
description: Analyse aion-bot run logs (logs/aion-bots-*.log) - why bots die, group and driver behaviour, casts, merchant/broker errands, comparing two runs - and look up skills in the server's static data. Use when asked how a run went, why bots died or got stuck, or whether a change helped.
---

# Bot log analysis

Start with `python3 scripts/run_report.py <log> [<log> ...]` (repo root): the maintained summary,
side by side. The scripts here answer narrower questions. Run them from the repo root, e.g.
`python3 .claude/skills/bot-log-analysis/scripts/deaths_context.py logs/aion-bots-X.log`.

| Script | Arguments | Shows |
|---|---|---|
| `show_bot.py` | log, n, from, to | One bot's lines; times are seconds since 00:00 UTC |
| `compare_runs.py` | old log, new log | First 65 min of both: deaths by level, killers, quests; then the new run's under-geared bots |
| `merchant_trip_deaths.py` | log ... | First 65 min: deaths while going to sell |
| `deaths_context.py` | log | What level 40+ bots were doing when they died, monsters on them, casts |
| `deaths_group.py` | log | Level 40+ deaths: group size, leader distance, healer, potions |
| `deaths_group_near.py` | log, [window s] | Was a group member near at the death |
| `deaths_group_far.py` | log | Stricter: members provably over 60 m away |
| `deaths_casts.py` | log | Casts before each death of the bots in its regex |
| `sorcerer_casts.py` | log | Level 40+ Sorcerers' (class 7) casts and cancels, in death fights too |
| `cast_gaps.py` | log | Time to the next cast per skill, casts the server never answered |
| `group_driving.py` | log | How long bots drive the group's quests, then a timeline of listed bots (long) |
| `driver_turns.py` | log | Same quest driven again without progress, crafting time, deaths going to the broker |
| `errands.py` | log | Per bot: deaths, broker and merchant trips, jobs |
| `positions_near_town.py` | log | Positions by height inside one hardcoded box |
| `skill_xml.py` | skill id ... | The skill's template from `skill_templates.xml` |
| `skills_holds.py` | | Player skills that root, sleep, stun, fear or paralyze |
| `skills_defensive.py` | | Short self buffs, by effect and stat |
| `skills_target_status.py` | | Player skills that need a target state |

## Limits

- Written for single investigations (December 2026). Bot numbers, coordinates, skill names and
  level or time limits are hardcoded: read a script before trusting its numbers. The `deaths_context`
  and `deaths_group*` scripts leave out bots 517, 549 and 567.
- They match log message text. If a message was reworded, the count silently drops to 0: check a
  suspicious zero with grep, and fix the regex.
- Times ignore the date, so a log that crosses 00:00 UTC gives wrong durations. `run_report.py`
  handles that.
- Skill scripts read the `aion-server` submodule, which may differ from the live server.

New log scripts: `import botlog`, `LOG = botlog.take_log()`, `botlog.lines(LOG)` (strips the color
codes). One-off scripts and captures go in `scratch/` (git-ignored).
