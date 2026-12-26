"""docs/ROUTING_REPORT.md from reports/routing-report.json. --check fails if they disagree."""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "reports" / "routing-report.json"
OUT = ROOT / "docs" / "ROUTING_REPORT.md"


def cell(v):
    return "not measured" if v is None else str(v).replace("|", "\\|").replace("\n", " ")


def table(head, rows):
    out = ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    return out + ["| " + " | ".join(cell(c) for c in r) + " |" for r in rows] + [""]


def render(r):
    live = r.get("live_mixnet")
    m = r.get("method", {})
    out = ["# Routing report", "",
           "Generated from `reports/routing-report.json` by `bench/render.py`. Do not edit by hand.", "",
           "- Run finished: %s" % r["generated_at"], "- Environment: %s" % r["environment"],
           "- Transport: %s" % r["transport"], "- Command: `%s`" % m.get("command", ""), "- Binary sha256: `%s`" % m.get("binary_sha256")]
    for k, label in (("run_start", "Started"), ("run_end", "Ended")):
        if m.get(k):
            out.append("- %s: %s, load average %s" % (label, m[k]["at"], " / ".join(map(str, m[k]["load_1_5_15"]))))
    if m.get("nym_sdk"):
        out.append("- nym-sdk: %s" % m["nym_sdk"])
    if live:
        out.append("- Tunnel ready after %s s" % r.get("bootstrap_seconds"))
        out.append("- Tunnel sessions in the main live run: %s. The latency, source address and mixnet request figures all "
                   "come from that run" % cell(r.get("live_sessions")))
    else:
        out += ["", "**The live mixnet did not come up in this run. Fields that need it are empty.**"]
    out += ["", "## 1. Outbound flows", "",
            "Clearnet rows come from the packet capture. Mixnet rows come from the proxy's audit log, since a capture "
            "outside the tunnel cannot see inside it.", "",
            "The two cover different runs. Clearnet rows cover every test session of the real binary except the "
            "proxy-variable check, whose capture also holds the test proxy's own traffic. Mixnet rows cover only the main "
            "live run, so icanhazip.com, used only in the IPv6 check, is not among them.", ""]
    out += table(["Flow", "Destination", "Route", "Why it is clearnet"],
                 [(f["flow"], f["destination"], f["route"], f["exception_reason"] or "") for f in r["flows"]])
    mix = [f for f in r["flows"] if f.get("requests")]
    if mix:
        out += ["Requests through the mixnet, per destination. A request may be retried; the first-attempt column shows "
                "the rate without retries.", ""]
        out += table(["Flow", "Destination", "Requests", "Answered 200", "First attempts answered 200"],
                     [(f["flow"], f["destination"], f["requests"], f["answered_200"],
                       "%d of %d" % (f["first_attempts_200"], f["first_attempts"])) for f in mix])
    v6 = r.get("ipv6_check_requests")
    if v6:
        out += ["Requests through the mixnet in the IPv6 check, a separate session:", ""]
        out += table(["Flow", "Destination", "Requests", "Answered 200", "First attempts answered 200"],
                     [(f["flow"], f["destination"], f["requests"], f["answered_200"],
                       "%d of %d" % (f["first_attempts_200"], f["first_attempts"])) for f in v6])
    out += ["## 2. Source address", ""]
    s = r["source_ip"]
    if s:
        out += table(["Echo service", "Direct (masked)", "Through the proxy", "Differ"],
                     [(s["echo_service"], s["clearnet_masked"], s["mixnet"], "yes" if s["differ"] else "NO")])
        out += ["%d of %d echo requests through the proxy answered. Exit addresses found in the Nym directory: %s." % (
            s["mixnet_samples"], s["mixnet_attempts"], s["exits_listed_in_nym_directory"]), ""]
    else:
        out += ["Not measured.", ""]
    out += ["## 3. Bypass checks", "", "How it is watched: %s." % m.get("capture", "packet capture"), ""]
    out += table(["Check", "Method", "Expected", "Observed", "Result"],
                 [(c["name"], c["method"], c["expected"], c["observed"], "pass" if c["passed"] else "FAIL")
                  for c in r["bypass_checks"]])
    out += ["## 4. Latency", ""]
    if r["latency"]:
        out += table(["Flow", "Pairs", "Clearnet p50 / p95 ms", "Mixnet p50 / p95 ms", "Mixnet failures", "Clearnet failures"],
                     [(l["flow"], l["samples"], "%s / %s" % (cell(l["clearnet_ms"]["p50"]), cell(l["clearnet_ms"]["p95"])),
                       "%s / %s" % (cell(l["mixnet_ms"]["p50"]), cell(l["mixnet_ms"]["p95"])), l["failures"],
                       l.get("clearnet_failures")) for l in r["latency"]])
        out += [m.get("latency", ""), ""]
        why = ["%s: %s" % (l["flow"], ", ".join("%d x %s" % (n, k) for k, n in sorted(l["failure_reasons"].items())))
               for l in r["latency"] if l.get("failure_reasons")]
        if why:
            out += ["Why mixnet requests failed:", ""] + ["- " + w for w in why] + [""]
        load = m.get("vm_load_1m")
        if load:
            out += ["Machine load (1 min) during the samples: mean %s, range %s to %s, on %s CPUs." % (
                load["mean"], load["min"], load["max"], load["cpus"]), ""]
    else:
        out += ["Not measured.", ""]
    shape = r.get("traffic_shape")
    if shape:
        out += ["## 5. Traffic shape", "", shape["source"], ""]
        out += table(["Measure", "Without", "With"], [(x["measure"], x["without"], x["with"]) for x in shape["rows"]])
        out += ["Limits: " + shape["limits"], ""]
    if r.get("notes"):
        out += ["## Notes", ""] + ["- " + cell(n) for n in r["notes"]] + [""]
    return "\n".join(out)


def main():
    text = render(json.loads(SRC.read_text()))
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text() != text:
            raise SystemExit("docs/ROUTING_REPORT.md does not match the JSON, run python3 bench/render.py")
        return
    OUT.parent.mkdir(exist_ok=True)
    OUT.write_text(text)


if __name__ == "__main__":
    main()
