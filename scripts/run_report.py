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
            if x := re.match(r"character .*level=(\d+).*class=(\d+)", s):
                r["level"].setdefault(n, int(x[1]))
                r["class"][n] = int(x[2])
            elif x := re.match(r"experience .*xp_gained=(\d+)", s):
                r["xp"][n] = int(x[1])
            elif s.startswith("group leader="):
                group[n] = "members=[]" not in s
            elif s.startswith("quest update") and "status=5" in s:
                r["quests"][n] += 1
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
        for k in ("where", "nearest", "attackers", "trips", "waits"):
            if r[k]:
                print(f"{k}: " + ", ".join(f"{x} {c}" for x, c in (sorted(r[k].items()) if k == "attackers" else r[k].most_common())))
        print("most deaths: " + ", ".join(f"{n} (level {lv.get(n)}, class {r['class'].get(n)}) {c}" for n, c in d.most_common(10)))
        print("warnings: " + "; ".join(f"{c}x {k}" for k, c in r["warn"].most_common(8)))
    if a.bots:
        print()
        for n in sorted(lv, key=lambda n: xp.get(n, 0)):
            print(n, "level", lv[n], "class", r["class"].get(n), "xp", xp.get(n, 0), "quests", q[n], "deaths", d[n], "max hp", r["max_hp"].get(n, "?"))


if __name__ == "__main__":
    main()
