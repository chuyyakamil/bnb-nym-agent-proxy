"""Sample the proxy's own request shaping and store it as traffic_shape in the report JSON. No network."""
import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
SRC = ROOT / "reports" / "routing-report.json"
TIP, SPAN, PER_START = 80_000_000, 3000, 40

subprocess.run(["cargo", "build", "-q", "--release", "-j3", "-p", "nym-bsc-core", "--example", "swizzle_shape"],
               cwd=ROOT, check=True)
delays, plans = [], []
# 256 neighbouring resume points: one full cell of the default grid
for start in range(TIP - SPAN - 255, TIP - SPAN + 1):
    out = subprocess.run([str(TARGET / "release/examples/swizzle_shape"), str(PER_START), str(start), str(TIP)],
                         check=True, capture_output=True, text=True).stdout
    for line in out.splitlines():
        v = json.loads(line)
        if v["kind"] == "broadcast_delay":
            delays.append(v["ms"])
        else:
            plans.append(v)

delays.sort()
n = len(plans)
first = [min(a for a, _ in p["chunks"]) for p in plans]
last = [max(b for _, b in p["chunks"]) for p in plans]
fetched = sum(b - a + 1 for p in plans for a, b in p["chunks"])
needed = sum(p["to"] - p["from"] + 1 for p in plans)
raw = {
    "samples": n, "resume_points": len({p["from"] for p in plans}), "distinct_first_blocks": len(set(first)),
    "delay_ms": {q: delays[int((len(delays) - 1) * f)] for q, f in (("p5", .05), ("p50", .5), ("p95", .95))},
    "delay_min_ms": delays[0], "delay_max_ms": delays[-1],
    "first_block_is_resume_point_pct": round(100 * sum(f == p["from"] for f, p in zip(first, plans)) / n, 2),
    "last_block_is_real_end_pct": round(100 * sum(e == p["to"] for e, p in zip(last, plans)) / n, 2),
    "requests_per_scan": round(sum(len(p["chunks"]) for p in plans) / n, 2),
    "blocks_ratio": round(fetched / needed, 3),
}
d = raw["delay_ms"]
rep = json.loads(SRC.read_text())
rep["traffic_shape"] = {
    "source": "Offline samples of the proxy's own delay and log-range planner with default settings, n=%d, "
              "%d neighbouring resume points. Not a measurement of mixnet traffic. The 'without' column is by "
              "definition: send at once, ask for the exact range." % (n, raw["resume_points"]),
    "rows": [
        {"measure": "Added wait before a broadcast, ms (p5 / p50 / p95)", "without": "0 / 0 / 0",
         "with": "%d / %d / %d" % (d["p5"], d["p50"], d["p95"])},
        {"measure": "Distinct first blocks the RPC host sees for those resume points", "without": raw["resume_points"],
         "with": raw["distinct_first_blocks"]},
        {"measure": "Scans whose first block is the real resume point", "without": "100%",
         "with": "%s%%" % raw["first_block_is_resume_point_pct"]},
        {"measure": "Scans whose last block is the real end", "without": "100%",
         "with": "%s%%" % raw["last_block_is_real_end_pct"]},
        {"measure": "Requests per scan of about %d blocks" % SPAN, "without": 1, "with": raw["requests_per_scan"]},
        {"measure": "Blocks fetched relative to blocks needed", "without": 1.0, "with": raw["blocks_ratio"]},
    ],
    "limits": "The wait hides a broadcast only among other broadcasts in the same few seconds. The queried address and "
              "the topics are unchanged. This says nothing about an observer who sees the whole network.",
    "raw": raw,
}
SRC.write_text(json.dumps(rep, indent=2) + "\n")
