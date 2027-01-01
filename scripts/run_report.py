#!/usr/bin/env python3
"""Sums up bot run logs the same way every time, side by side, to compare runs.

    python3 scripts/run_report.py logs/aion-bots-A.log [logs/aion-bots-B.log ...] [--minutes N] [--bots]

All logs are cut to the length of the shortest one (or to --minutes), so the numbers compare.
--bots adds a line per bot of the last log. Reads the logs only; needs nothing but Python.

What the numbers mean:
- deaths: "killed by" and "died, nothing hit us lately" lines.
- "on an errand": between setting out for a broker/merchant and the visit's end (or the errand being
  called off), whatever the bot fought on the way. Counted from the log line that sets out, so
  a trip the bot dropped without a line still counts, at most ERRAND_MAX.
- nearest member: only in logs from 2026-12-23 on ("nearest_m" in the death line).
- quests by level: by the level the bot had at that moment (from the login and "experience" lines, so
  a new level counts up to 5 minutes late); a bot that changed band counts in both. "picked" and
  "accepted" are different quests per bot (picks: all the lines), "accepted" the first update with
  status 3 and no progress yet, "handed in" every update with status 5.
"""
import argparse
import re
from collections import Counter, defaultdict

ANSI = re.compile(r"\x1b\[[0-9;]*m")
LINE = re.compile(r"(\d+)-(\d+)-(\d+)T(\d+):(\d+):([\d.]+)Z\s+(\w+)\s+(?:bot\{n=(\d+)[^}]*\}:?\s*)?(.*)")
ERRAND_MAX = 30 * 60


def seconds(m):
    return int(m[3]) * 86400 + int(m[4]) * 3600 + int(m[5]) * 60 + float(m[6])


def length(path):
    first = last = None
    with open(path, errors="replace") as f:
        for l in f:
            if m := LINE.match(ANSI.sub("", l)):
                last = seconds(m)
                first = last if first is None else first
    return (last or 0) - (first or 0)


def read(path, limit):
    r = defaultdict(Counter)
    r["level"], r["class"], r["max_hp"], r["xp"] = {}, {}, {}, {}
    errand, t0, group = {}, None, {}
    level, booked, last, seen = {}, {}, {}, set()

    def once(n, what, quest):
        if (n, what, quest) not in seen:
            seen.add((n, what, quest))
            r[what][level.get(n, 0) // 5 * 5] += 1

    def spent(n, t):
        """Books the bot's time up to `t` on the level it had."""
        if n in level:
            once(n, "band_bots", level[n] // 5)
            r["band_secs"][level[n] // 5 * 5] += t - booked[n]
        booked[n] = t

    with open(path, errors="replace") as f:
        for l in f:
            m = LINE.match(ANSI.sub("", l))
            if not m:
                continue
            t = seconds(m)
            t0 = t if t0 is None else t0
            if t - t0 > limit:
                break
            sev, n, s = m[7], m[8], m[9]
            if sev in ("WARN", "ERROR"):
                r["warn"][re.sub(r"\d+", "#", re.sub(r'\w+=("[^"]*"|\S+)', "", s)).strip()[:70]] += 1
            if n is None:
                continue
            last[n] = t
            if x := re.match(r"character .*level=(\d+).*class=(\d+)", s):
                spent(n, t)
                level[n] = int(x[1])
                r["level"].setdefault(n, int(x[1]))
                r["class"][n] = int(x[2])
            elif x := re.match(r"experience level=(\d+) xp_gained=(\d+)", s):
                spent(n, t)
                level[n] = int(x[1])
                r["xp"][n] = int(x[2])
            elif s.startswith("group leader="):
                group[n] = "members=[]" not in s
            elif s.startswith("quest update"):
                if "status=5" in s:
                    r["quests"][n] += 1
                    r["handed in"][level.get(n, 0) // 5 * 5] += 1
                elif "status=3 var0=0 vars=0" in s:
                    once(n, "accepted", re.search(r"quest=(\d+)", s)[1])
            elif s.startswith("fastest: ") and (x := re.match(r"fastest: (?:next|the campaign fell behind, it goes first) quest=(\d+)", s)):
                once(n, "picked", x[1])
                r["picks"][level.get(n, 0) // 5 * 5] += 1
            elif x := re.match(r"(?:quest log full: )?giving a quest up to make room .*", s):
                why = re.search(r'why="([^"]*)"', s)
                r["given up"][why[1] if why else "the log is full (older build)"] += 1
            elif x := re.match(r"quests in the log quests=(\d+) in_log=(\d+) far_below=(\d+) kept=(\d+)", s):
                r["logs"]["bots"] += 1
                r["logs"]["of 30 or more"] += int(x[2]) >= 30
                r["logs"]["quests 10+ levels below"] += int(x[3])
                r["logs"]["of these kept"] += int(x[4])
            elif s.startswith("stuck on a small piece of navmesh"):
                r["ways"]["stuck on a small piece of navmesh"] += 1
            elif s.startswith("a dangerous way") and "refused=true" in s and level.get(n, 0) >= 45:
                r["ways"]["dangerous way refused at level 45+"] += 1
            elif "going to the broker" in s:
                errand[n] = ("broker", t)
                r["trips"]["broker"] += 1
            elif "going to sell" in s:
                errand[n] = ("merchant", t)
                r["trips"]["merchant"] += 1
            elif re.search(r"visit over|sold loot|sale over|selling done|keeps killing us", s):
                errand.pop(n, None)
            if "broker visit over" in s:
                r["trips"]["broker visits over"] += 1
            if "no longer waiting for the group" in s:
                r["waits"]["caught up" if "caught_up=true" in s else "gave up"] += 1
            if "killed by" in s or "died, nothing hit us" in s:
                r["deaths"][n] += 1
                what, since = errand.get(n, (None, 0))
                r["where"][what if what and t - since < ERRAND_MAX else "other"] += 1
                if x := re.search(r"max_hp=(\d+)", s):
                    r["max_hp"][n] = int(x[1])
                if x := re.search(r"nearest_m=(None|Some\((\d+)\))", s):
                    d = x[2] and int(x[2])
                    alone = re.search(r"group=(\d+)", s)[1] == "1"
                    key = "no group" if alone else "none on the map" if d is None else "<=30 m" if d <= 30 else "31-100 m" if d <= 100 else ">100 m"
                    r["nearest"][key] += 1
                    r["attackers"][min(4, len(re.findall(r"template=", s)))] += 1
    for n in level:
        spent(n, last[n])
    return r


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("logs", nargs="+")
    p.add_argument("--minutes", type=float, help="only the first N minutes")
    p.add_argument("--bots", action="store_true", help="a line per bot of the last log")
    a = p.parse_args()
    limit = min(length(l) for l in a.logs)
    if a.minutes:
        limit = min(limit, a.minutes * 60)
    print(f"first {limit / 60:.0f} minutes of each")
    for path in a.logs:
        r = read(path, limit)
        lv, xp, d, q = r["level"], r["xp"], r["deaths"], r["quests"]
        old = [n for n in lv if lv[n] >= 40]
        print(f"\n== {path}: {len(lv)} bots, {len(old)} of level 40+")
        print(f"deaths {sum(d.values())} (level 40+ {sum(d[n] for n in old)}), quests handed in {sum(q.values())} (level 40+ {sum(q[n] for n in old)}), XP {sum(xp.values()) / 1e6:.1f}M")
        zero = sorted(n for n in lv if not xp.get(n))
        print(f"no XP: {len(zero)} {' '.join(zero)}")
        for k in ("where", "nearest", "attackers", "trips", "waits", "ways", "logs", "given up"):
            if r[k]:
                print(f"{k}: " + ", ".join(f"{x} {c}" for x, c in (sorted(r[k].items()) if k == "attackers" else r[k].most_common())))
        print("quests by level:  bots  picked (picks)  accepted  handed in  per bot-hour")
        for b in sorted(r["band_bots"]):
            hours = r["band_secs"][b] / 3600
            print(f"  {f'{b}-{b + 4}':14}{r['band_bots'][b]:6}{r['picked'][b]:8}{'(%d)' % r['picks'][b]:>8}{r['accepted'][b]:10}{r['handed in'][b]:11}{r['handed in'][b] / max(hours, 1 / 60):14.2f}")
        print("most deaths: " + ", ".join(f"{n} (level {lv.get(n)}, class {r['class'].get(n)}) {c}" for n, c in d.most_common(10)))
        print("warnings: " + "; ".join(f"{c}x {k}" for k, c in r["warn"].most_common(8)))
    if a.bots:
        print()
        for n in sorted(lv, key=lambda n: xp.get(n, 0)):
            print(n, "level", lv[n], "class", r["class"].get(n), "xp", xp.get(n, 0), "quests", q[n], "deaths", d[n], "max hp", r["max_hp"].get(n, "?"))


if __name__ == "__main__":
    main()
