"""Summarises the logs in one directory. Every request is one attempt; there are no retries."""
import collections
import json
import math
import pathlib
import statistics
import sys

RAW = pathlib.Path(sys.argv[1])
PER_PROCESS = 10


def interval(ok, n):
    """95 % Wilson interval."""
    if not n:
        return "-"
    z, p = 1.96, ok / n
    mid = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / (1 + z * z / n)
    return f"{max(0, mid - half):.0%} to {min(1, mid + half):.0%}"


def load(arm):
    a = {"hosts": collections.defaultdict(list), "errors": collections.Counter(),
         "events": collections.Counter(), "ready_ms": [], "times": [], "files": 0, "answered": []}
    for path in sorted(RAW.glob(f"{arm}-*.log")):
        a["files"] += 1
        a["answered"].append(0)
        for line in path.read_text().splitlines():
            row = json.loads(line)
            if "event" in row:
                kind = row["event"].split(":")[0]
                a["events"][kind] += 1
                if kind == "session ready":
                    a["ready_ms"].append(row["ms"])
            elif row.get("via"):
                a["times"].append(row["at"])
                key = "clearnet" if row["via"] == "clearnet" else row["url"].split("/")[2]
                ok = row["status"] == 200
                a["hosts"][key].append((ok, row["ms"]))
                a["answered"][-1] += ok and key != "clearnet"
                if not ok:
                    a["errors"][row["note"]] += 1
    return a


arms = {name: load(name) for name in ("stock", "backport")}
times = sorted(t for a in arms.values() for t in a["times"])
print(f"Live mixnet, {times[0][:19]} to {times[-1][:19]} UTC. First attempts only, no retries.\n")
print("| Arm | Host | Answered | Attempts | 95 % interval | Median ms | Max ms |")
print("|---|---|---|---|---|---|---|")
for name, a in arms.items():
    total = [r for h, rows in a["hosts"].items() if h != "clearnet" for r in rows]
    for host, rows in [*sorted(a["hosts"].items()), ("all mixnet", total)]:
        ms = [m for ok, m in rows if ok]
        mid = round(statistics.median(ms)) if ms else "-"
        print(f"| {name} | {host} | {len(ms)} | {len(rows)} | {interval(len(ms), len(rows))}"
              f" | {mid} | {max(ms, default='-')} |")
print("\n| Arm | Processes | Requests not sent | Sessions ready | Sessions lost | Failed to start"
      " | Median setup ms |")
print("|---|---|---|---|---|---|---|")
for name, a in arms.items():
    sent = sum(len(r) for h, r in a["hosts"].items() if h != "clearnet")
    e = a["events"]
    setup = round(statistics.median(a["ready_ms"])) if a["ready_ms"] else "-"
    print(f"| {name} | {a['files']} | {a['files'] * PER_PROCESS - sent} | {e['session ready']}"
          f" | {e['session ended']} | {e['session failed to start']} | {setup} |")
print(f"\nAnswered out of {PER_PROCESS} mixnet requests, per process:\n")
for name, a in arms.items():
    print(f"- {name}: {', '.join(map(str, a['answered']))}")
for name, a in arms.items():
    print(f"\nErrors, {name}:\n")
    for text, n in a["errors"].most_common():
        print(f"- {n} x {text}")
    if not a["errors"]:
        print("- none")
