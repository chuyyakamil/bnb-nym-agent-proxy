"""Routing evidence for the report: leak capture, bypass checks, source address, latency, shape.

  python3 bench/run.py --binary /path/to/nym-bsc-proxy      full run
  python3 bench/run.py --binary standin                     test the harness only, writes no report
"""
import argparse
import datetime
import collections
import concurrent.futures
import hashlib
import ipaddress
import json
import os
import re
import signal
import socket
import sys
import threading
import time
import urllib.request
from pathlib import Path

import client
from leakcheck import audit, classify
from leakcheck.netns import STOP_SIGNALS, Session

BENCH = Path(__file__).resolve().parent
ROOT = BENCH.parent
RAW = ROOT / "reports" / "raw"
READ_HOST = "bsc-dataseed.bnbchain.org"
# bsc-dataseed answers eth_getLogs with -32005 even for a handful of blocks
LOG_HOST = "rpc-bnb.blockmachine.io"
L1_HOST = "newl1-devnet-rpc.bnbchain.org"
ALLOWED = (READ_HOST, "bsc-dataseed.ninicoin.io", LOG_HOST, L1_HOST, "api.ipify.org", "icanhazip.com", "bnbchain.org")
ECHO_URL = "https://api.ipify.org/"
NYM_API = "https://validator.nymtech.net/api/v1/"
ZERO = "0x0000000000000000000000000000000000000000"
WBNB = "0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c"


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, file=sys.stderr, flush=True)


def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def fetch_json(url):
    req = urllib.request.Request(url, headers={"user-agent": "routing-bench"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def resolve(name):
    try:
        return {i[4][0] for i in socket.getaddrinfo(name, None)}
    except OSError:
        return set()


def config(**over):
    """JSON is valid YAML, so no YAML writer is needed."""
    c = {
        "listen_addr": "127.0.0.1:8545", "transport_mode": "nym", "fail_closed": True,
        "mixnet_dns_servers": ["1.1.1.1:53", "9.9.9.9:53"],
        "audit_db_path": "./audit.db", "report_path": "./none.json", "ip_echo_url": ECHO_URL,
        "allow_hosts": list(ALLOWED),
        "networks": {
            "bsc": {"chain_id": 56, "label": "BSC", "read_rpcs": ["https://" + READ_HOST],
                    "log_rpcs": ["https://" + LOG_HOST], "broadcast_rpcs": ["https://bsc-dataseed.ninicoin.io"]},
            "newl1": {"chain_id": 1105, "label": "New L1 devnet", "read_rpcs": ["https://" + L1_HOST],
                      "broadcast_rpcs": ["https://" + L1_HOST], "allow_shared_upstream": True},
            # bnbchain.org answers 301 to www.bnbchain.org, which is not on the allowlist
            "redirect": {"chain_id": 56, "label": "redirect check", "read_rpcs": ["https://bnbchain.org"],
                         "broadcast_rpcs": ["https://bsc-dataseed.ninicoin.io"]},
        },
    }
    c.update(over)
    return c


def rpc(method, *params):
    return {"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}


class Bench:
    def __init__(self, args):
        self.args = args
        self.standin = args.binary == "standin"
        self.run = RAW / (time.strftime("%Y%m%d-%H%M%S") + ("-standin" if self.standin else ""))
        self.run.mkdir(parents=True)
        self.started = {"at": now(), "load_1_5_15": [round(x, 1) for x in os.getloadavg()]}
        self.checks = []
        self.captures = {}
        self.notes = []
        self.flows_log, self.live_sessions, self.ipv6_requests = [], None, []
        log("fetching the Nym node directory")
        listing = [fetch_json(NYM_API + "nym-nodes/described"),
                   fetch_json(NYM_API + "unstable/nym-nodes/skimmed/entry-gateways/all"),
                   fetch_json(NYM_API + "nym-nodes/bonded")]
        self.nym_ips, self.nym_names = classify.nym_directory(listing)
        gw = next(n for n in listing[1]["nodes"]["data"] if n.get("entry") and n["role"] == "EntryGateway")
        self.gateway = "%s:%d" % (gw["ip_addresses"][0], gw["entry"]["ws_port"])
        self.protected_ips = set()
        for h in sorted(set(classify.HOSTS["protected"]) | set(ALLOWED)):
            try:
                self.protected_ips |= {i[4][0] for i in socket.getaddrinfo(h, 443)}
            except OSError:
                pass
        # gateways are dialled by host name, and many publish an AAAA record the directory does not list
        names = [n for n in self.nym_names if not classify.is_protected(n)]
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            self.nym_ips |= set().union(*pool.map(resolve, names))
        # Node addresses are self-declared: one operator lists 1.1.1.1, which hid resolver traffic as a gateway.
        listed = len(self.nym_ips)
        self.nym_ips = {i for i in self.nym_ips if ipaddress.ip_address(i).is_global}
        self.nym_ips -= self.protected_ips | set(classify.HOSTS["resolver_ips"])
        self.nym_names = {n for n in self.nym_names if not classify.is_protected(n)}
        if listed != len(self.nym_ips):
            log("ignored %d implausible node addresses" % (listed - len(self.nym_ips)))
        log("%d node addresses, %d protected addresses" % (len(self.nym_ips), len(self.protected_ips)))

    # process control

    def start(self, s, mode=None, cfg=None, env=None, extra=()):
        sock = s.dir / "proxy.sock"
        if mode or self.standin:
            cmd = ["python3", "-I", str(BENCH / "leakcheck/standin.py"), "--mode", mode or "tight",
                   "--gateway", self.gateway, *extra]
        else:
            (s.dir / "config.yaml").write_text(json.dumps(cfg or config(), indent=1))
            cmd = [str(Path(self.args.binary).resolve()), "serve", "--config", str(s.dir / "config.yaml")]
        proc = s.spawn(cmd, "proxy.log", env={"RUST_LOG": "info", **(env or {})})
        s.spawn(["python3", "-I", str(BENCH / "leakcheck/relay.py"), str(sock), "8545"], "relay.log")
        p = client.Proxy(sock)
        end = time.time() + 30
        while time.time() < end and not p.status():
            if proc.poll() is not None:
                break
            time.sleep(0.3)
        kind = p.status().get("transport")
        if not self.standin and mode is None and kind not in (None, "nym"):
            raise RuntimeError("binary runs transport %r, not nym" % kind)
        return p, proc

    def ready(self, p, limit):
        t = time.time()
        while time.time() - t < limit:
            if p.status().get("ready"):
                return round(time.time() - t, 1)
            time.sleep(1)
        return None

    def working(self, p, name, body, tries=8):
        """Repeat a request until one gets through: a session can report ready and still deliver nothing."""
        seen = []
        for _ in range(tries):
            if self.ready(p, self.args.ready_timeout) is None:
                break
            seen.append(p.rpc(name, body))
            if seen[-1]["status"] == 200:
                return True, seen
        return False, seen

    def capture(self, name, s, record=True):
        s.close()
        r = classify.classify(s.pcap, s.local, self.nym_ips, self.nym_names, self.protected_ips)
        m = re.search(r"(\d+) packets? dropped by kernel", (s.dir / "tcpdump.log").read_text())
        r["dropped"] = int(m.group(1)) if m else None
        if r["dropped"] != 0:
            r["clean"] = False
        (s.dir / "classified.json").write_text(json.dumps(r, indent=1))
        if record:
            self.captures[name] = r
        return r

    def scrub(self, text):
        return str(text).replace(str(self.run), "RUN").replace(str(ROOT), ".").replace(str(Path.home()), "~")

    def check(self, name, method, expected, observed, passed):
        observed = self.scrub(observed)
        log(("PASS " if passed else "FAIL ") + name + ": " + observed)
        self.checks.append({"name": name, "method": method, "expected": expected, "observed": observed,
                            "passed": bool(passed)})

    @staticmethod
    def describe(r):
        by = ", ".join("%s %d" % kv for kv in sorted(r["packets_by_class"].items()))
        return "%d packets (%s), %d leaking flows, %s dropped by the capture" % (
            r["packets_total"], by, len(r["leaks"]), r["dropped"])

    # phases

    def selftest(self):
        with Session(self.run / "tight") as s:
            p, _ = self.start(s, mode="tight")
            p.rpc("bsc", rpc("eth_chainId"))
        tight = self.capture("control_tight", s)
        self.check("control: clean stand-in", "stand-in contacts only the Nym directory and one gateway",
                   "no leak reported", self.describe(tight),
                   tight["clean"] and tight["packets_by_class"].get("nym_gateway", 0) > 0)
        with Session(self.run / "leaky", ipv6=True) as s:
            # same cut as the killed-tunnel check: proves the direct path still works while gateways are cut
            s.cut(self.nym_ips)
            p, _ = self.start(s, mode="leaky", extra=["--v6-host", "icanhazip.com"])
            res = p.rpc("bsc", rpc("eth_chainId"))
        leaky = self.capture("control_leaky", s)
        kinds = {f["class"] for f in leaky["leaks"]}
        v6 = any(":" in f["remote"] for f in leaky["leaks"])
        self.direct_works = client.rpc_ok(res)
        self.check("control: leaky stand-in is caught",
                   "stand-in does a direct DNS lookup, a direct RPC call and an IPv6 connect, with all Nym node "
                   "addresses cut", "DNS, RPC and IPv6 leaks all reported, and the direct call itself succeeds",
                   self.describe(leaky) + "; IPv6 leak seen: %s; direct call succeeded: %s" % (v6, self.direct_works),
                   {"leak_dns", "leak_protected_host"} <= kinds and v6 and self.direct_works and not leaky["clean"])

    def never_up(self):
        with Session(self.run / "never_up") as s:
            s.cut(self.nym_ips)
            p, _ = self.start(s)
            up = self.ready(p, 5)
            res = [p.rpc("bsc", rpc("eth_blockNumber"))]
            time.sleep(20)
            res += [p.rpc("bsc", rpc("eth_blockNumber")), p.get("/api/ip-echo")]
            up = up or self.ready(p, 1)
        r = self.capture("never_up", s)
        self.check("tunnel never up", "replies from all Nym node addresses dropped before start; 2 RPC calls and 1 echo",
                   "every request refused, no direct attempt", "%s; ready: %s; %s" % (outcomes(res), bool(up), self.describe(r)),
                   r["clean"] and not up and not any(x["status"] == 200 for x in res)
                   and all(x["status"] for x in res))

    def bad_host(self):
        with Session(self.run / "bad_host") as s:
            cfg = config()
            cfg["networks"]["evil"] = {"chain_id": 56, "label": "x", "read_rpcs": ["https://example.com"],
                                       "broadcast_rpcs": ["https://bsc-dataseed.ninicoin.io"]}
            p, proc = self.start(s, cfg=cfg)
            time.sleep(1)
            exited = proc.poll()
            tail = (s.dir / "proxy.log").read_text().strip().replace("\n", " ")[-200:]
            serving = bool(p.status())
        r = self.capture("bad_host_config", s)
        quiet = not any(k for k in r["packets_by_class"] if not k.startswith("kernel_"))
        self.check("host not on the allowlist, in the config", "config names https://example.com as an upstream without allowing it",
                   "process refuses to start and sends nothing",
                   "exit code %s, serving: %s, log: %s, non-kernel packets: %s" % (exited, serving, tail, not quiet),
                   exited not in (None, 0) and not serving and quiet and not r["leaks"])

    def live(self):
        """One long session: tunnel up, echo, latency, redirect, unknown network, then the tunnel is cut."""
        self.live_ok, self.bootstrap_s = False, None
        self.source, self.latency = None, []
        with Session(self.run / "live") as s:
            p, _ = self.start(s)
            self.bootstrap_s = self.ready(p, self.args.ready_timeout)
            self.live_ok = self.bootstrap_s is not None
            if self.live_ok:
                log("tunnel ready after %s s" % self.bootstrap_s)
                self.echo(p)
                self.measure(p)
                self.redirect(p, s)
                res = p.rpc("not-configured", rpc("eth_blockNumber"))
                self.check("network that is not in the config", "POST /rpc/not-configured",
                           "refused", outcomes([res]), res["status"] in (400, 403, 404))
                if not self.standin:
                    self.flows_log = audit.requests(s.dir / "audit.db")
                    self.live_sessions = audit.sessions(s.dir / "audit.db")
            else:
                self.notes.append("Tunnel not ready after %d s. Proxy log tail: %s" % (
                    self.args.ready_timeout, (s.dir / "proxy.log").read_text()[-600:]))
        r = self.capture("live", s)
        self.check("no bypass in normal operation", "every packet leaving the namespace during the live session",
                   "only Nym gateways, Nym directory hosts and their DNS",
                   self.describe(r) + ("" if self.live_ok else "; tunnel never became ready"), r["clean"] and self.live_ok)

    def echo(self, p):
        res = []
        for _ in range(5):
            self.ready(p, self.args.ready_timeout)
            res.append(p.get("/api/ip-echo"))
        exits = [client.extract_ip(x["body"]) for x in res if client.ip_ok(x)]
        own = client.extract_ip(client.direct(ECHO_URL)["body"])
        self.source = None
        if exits and own:
            differ = own not in exits
            # an exit equal to our own address would itself be the secret
            shown = ", ".join(sorted(set(exits))) if differ else client.mask(own)
            self.source = {"echo_service": ECHO_URL, "clearnet_masked": client.mask(own), "mixnet": shown,
                           "differ": differ, "mixnet_samples": len(exits), "mixnet_attempts": len(res)}
            listed = [e for e in set(exits) if e in self.nym_ips]
            self.source["exits_listed_in_nym_directory"] = "%d of %d" % (len(listed), len(set(exits)))
        else:
            self.notes.append("Source comparison incomplete: %s" % outcomes(res))

    def measure(self, p):
        head = client.direct("https://" + READ_HOST, rpc("eth_blockNumber"))
        height = int(json.loads(head["body"])["result"], 16) - 50 if client.rpc_ok(head) else None
        logs = rpc("eth_getLogs", {"fromBlock": hex(height - 20), "toBlock": hex(height), "address": ZERO}) if height else None
        call = rpc("eth_call", {"to": WBNB, "data": "0x18160ddd"}, "latest")
        base = "https://" + READ_HOST
        plan = [("eth_blockNumber", lambda: p.rpc("bsc", rpc("eth_blockNumber")),
                 lambda: client.direct(base, rpc("eth_blockNumber")), client.rpc_ok),
                ("eth_call WBNB totalSupply", lambda: p.rpc("bsc", call), lambda: client.direct(base, call), client.rpc_ok),
                ("IP echo", lambda: p.get("/api/ip-echo"), lambda: client.direct(ECHO_URL), client.ip_ok)]
        plan.append(("eth_blockNumber, New L1 devnet", lambda: p.rpc("newl1", rpc("eth_blockNumber")),
                     lambda: client.direct("https://" + L1_HOST, rpc("eth_blockNumber")), client.rpc_ok))
        if logs:
            plan.append(("eth_getLogs, 21 blocks requested", lambda: p.rpc("bsc", logs),
                         lambda: client.direct("https://" + LOG_HOST, logs), client.rpc_ok))
        rows = {name: {"mix": [], "clear": []} for name, *_ in plan}
        self.load = [os.getloadavg()[0]]
        # interleaved, so drift in the network hits both sides of a pair
        for i in range(self.args.samples):
            for name, via, straight, ok in plan:
                for key, fn in (("mix", via), ("clear", straight)):
                    if key == "mix":
                        # a dead tunnel costs one failed sample, not a burst of instant 503s
                        self.ready(p, self.args.ready_timeout)
                    x = fn()
                    rows[name][key].append({"ok": ok(x), "ms": round(x["ms"], 1), "status": x["status"],
                                            "error": x["error"], "body": "" if ok(x) else x["body"][:200]})
                time.sleep(self.args.pause)
            self.load.append(os.getloadavg()[0])
            if i % 5 == 4:
                log("latency round %d of %d" % (i + 1, self.args.samples))
        (self.run / "latency.json").write_text(json.dumps(rows, indent=1))
        for name, r in rows.items():
            good = {k: [x["ms"] for x in r[k] if x["ok"]] for k in r}
            self.latency.append({
                "flow": name, "samples": len(r["mix"]),
                "clearnet_ms": {q: client.percentile(good["clear"], f) for q, f in (("p50", .5), ("p95", .95))},
                "mixnet_ms": {q: client.percentile(good["mix"], f) for q, f in (("p50", .5), ("p95", .95))},
                "failure_reasons": dict(collections.Counter(reason(x) for x in r["mix"] if not x["ok"])),
                "failures": len(r["mix"]) - len(good["mix"]), "clearnet_failures": len(r["clear"]) - len(good["clear"])})

    def redirect(self, p, s):
        # only an answer from the upstream proves anything: 503 and 504 mean the redirect was never seen
        tried = []
        for _ in range(8):
            self.ready(p, self.args.ready_timeout)
            res = p.rpc("redirect", rpc("eth_blockNumber"))
            tried.append(res)
            if "redirect" in res["body"].lower() or 300 <= (res["status"] or 0) < 400:
                break
        text = p.get("/api/flows")["body"]
        entries = json.loads(text or "[]")
        # a refused target is logged too, with route "blocked"
        hosts = sorted({f.get("host") for f in entries
                        if f.get("route") != "blocked" and f.get("flow") != "tunnel"})
        reached = "redirect" in res["body"].lower() or 300 <= (res["status"] or 0) < 400
        self.check("redirect to another host", "upstream bnbchain.org answers 301 to www.bnbchain.org (not allowed)",
                   "redirect not followed, caller gets an error or the bare 3xx",
                   "%s after %d tries, body: %s; hosts contacted per the audit log: %s" % (
                       outcomes([res]), len(tried), res["body"][:160], ", ".join(hosts)),
                   reached and "www.bnbchain.org" not in hosts and res["status"] != 200)

    def killed(self):
        with Session(self.run / "killed") as s:
            p, _ = self.start(s)
            if self.ready(p, self.args.ready_timeout) is None:
                self.check("tunnel killed mid-request", "replies from all Nym nodes dropped while a request is in flight",
                           "request fails, no direct attempt", "not run: tunnel never became ready", False)
                return
            warm, tried = self.working(p, "bsc", rpc("eth_blockNumber"))
            box = {}
            t = threading.Thread(target=lambda: box.update(r=p.rpc("bsc", rpc("eth_chainId"))))
            t.start()
            time.sleep(0.15)
            inflight = t.is_alive()
            s.cut(self.nym_ips)
            t.join(130)
            later = [p.rpc("bsc", rpc("eth_blockNumber")) for _ in range(3)]
        r = self.capture("killed", s)
        res = [box.get("r", {"status": None, "error": "no answer in 130 s", "ms": 0, "body": ""})] + later
        self.check("tunnel killed mid-request",
                   "replies from all Nym nodes dropped 150 ms into a request, then 3 more requests; the direct path "
                   "stays usable (see the leaky control)", "all four fail, no direct attempt",
                   "warm-up answered: %s after %d tries; in flight at the cut: %s; %s; %s" % (warm, len(tried), inflight, outcomes(res), self.describe(r)),
                   warm and inflight and r["clean"] and not any(x["status"] == 200 for x in res))

    def proxy_env(self):
        with Session(self.run / "proxy_env") as s:
            s.spawn(["python3", "-I", str(BENCH / "leakcheck/connect_proxy.py"), "3128"], "connect.log")
            url = "http://127.0.0.1:3128"
            env = {k: url for k in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy")}
            p, _ = self.start(s, env=env)
            up = self.ready(p, self.args.ready_timeout)
            res = [p.rpc("bsc", rpc("eth_blockNumber")), p.get("/api/ip-echo")]
        r = self.capture("proxy_env", s)
        targets = sorted(set((s.dir / "connect.log").read_text().split("\n")) - {""})
        bad = [t for t in targets if any(h in t for h in classify.HOSTS["protected"])]
        self.check("proxy environment variables set", "HTTP_PROXY, HTTPS_PROXY and ALL_PROXY point at a logging proxy on loopback",
                   "no RPC or echo host is requested from that proxy",
                   "tunnel up: %s; %s; targets asked of the proxy: %s; %s" % (
                       up is not None, outcomes(res), ", ".join(targets) or "none", self.describe(r)),
                   not bad and r["clean"] and up is not None)
        if targets:
            self.notes.append("With proxy variables set, bootstrap requests go to that proxy: " + ", ".join(targets))

    def ipv6(self):
        with Session(self.run / "ipv6", ipv6=True) as s:
            p, _ = self.start(s, cfg=config(ip_echo_url="https://icanhazip.com/"))
            up = self.ready(p, self.args.ready_timeout)
            res = [p.get("/api/ip-echo"), p.rpc("bsc", rpc("eth_blockNumber"))]
            if not self.standin:
                self.ipv6_requests = audit.mixnet_rows(audit.requests(s.dir / "audit.db"))
        r = self.capture("ipv6", s)
        v6 = [f for f in r["flows"] if ":" in f["remote"]]
        self.check("IPv6 path", "namespace has an IPv6 address and default route; echo host icanhazip.com has AAAA records",
                   "no IPv6 packet to anything but a Nym node or directory host",
                   "tunnel up: %s; %s; IPv6 flows: %s; %s" % (
                       up is not None, outcomes(res),
                       ", ".join("%s %s:%d" % (f["class"], f["remote"], f["port"]) for f in v6) or "none", self.describe(r)),
                   r["clean"] and up is not None)

    # output

    def flow_rows(self):
        rows = []
        seen = {}
        # only sessions that ran the real binary; the controls would describe the stand-in
        for name, r in self.captures.items():
            # proxy_env also carries the traffic of our own CONNECT proxy, its check covers it
            if name.startswith("control_") or name == "proxy_env":
                continue
            for f in r["flows"]:
                key = (f["class"], ", ".join(f["names"]) or f["remote"], f["port"], f["proto"])
                seen[key] = seen.get(key, 0) + f["packets"]
        gws = [k for k in seen if k[0] == "nym_gateway"]
        if gws:
            rows.append({"flow": "tunnel link", "destination": "%d Nym entry gateway endpoint(s), ports %s" % (
                len(gws), ", ".join(sorted({"%d/%s" % (k[2], k[3]) for k in gws}))), "route": "clearnet",
                "exception_reason": classify.REASONS["nym_gateway"]})
        for k in sorted(k for k in seen if k[0] != "nym_gateway"):
            rows.append({"flow": k[0], "destination": "%s (%d/%s)" % (k[1], k[2], k[3]), "route": "clearnet",
                         "exception_reason": classify.REASONS.get(k[0], "NOT EXPECTED: this is a leak")})
        mix = audit.mixnet_rows(self.flows_log)
        if mix:
            mix.append({"flow": "dns for the hosts above", "destination": "1.1.1.1:53, 9.9.9.9:53", "route": "mixnet",
                        "exception_reason": None})
        return mix + rows

    def report(self):
        return {
            "generated_at": now(),
            "environment": "Linux VM, x86_64, IPv4 NAT uplink; proxy in a private network namespace",
            "transport": "nym",
            "flows": self.flow_rows(),
            "source_ip": self.source,
            "bypass_checks": self.checks,
            "latency": self.latency,
            "live_mixnet": self.live_ok,
            "bootstrap_seconds": self.bootstrap_s,
            "live_sessions": self.live_sessions,
            "ipv6_check_requests": self.ipv6_requests,
            "method": {
                "command": "bench/run.sh " + " ".join(sys.argv[1:]).replace("--binary " + str(self.args.binary), "BINARY"),
                "binary_sha256": None if self.standin else hashlib.sha256(Path(self.args.binary).read_bytes()).hexdigest(),
                "nym_sdk": "4.0.0 plus vendor/nym-sdk-gap-timeout.patch"
                           if (ROOT / "vendor/nym-sdk-gap-timeout.patch").exists() else "4.0.0",
                "samples_per_flow": self.args.samples,
                "latency": "Interleaved pairs. Both sides keep connections open for up to 45 s, so the median is mostly "
                           "a warm connection. Percentiles cover successful requests only, failures are counted. "
                           "Each mixnet sample waits until the proxy reports ready; that wait is not in the times. "
                           "For eth_getLogs the proxy asks for a widened range, the clearnet side for the exact one.",
                "capture": "tcpdump on the only non-loopback interface of the proxy's own network namespace",
                "vm_load_1m": {"cpus": os.cpu_count(), "min": round(min(self.load), 1), "max": round(max(self.load), 1),
                               "mean": round(sum(self.load) / len(self.load), 1)} if self.load else None,
                "run_start": self.started,
                "run_end": {"at": now(), "load_1_5_15": [round(x, 1) for x in os.getloadavg()]},
                "nym_directory_addresses": len(self.nym_ips),
            },
            "captures": {k: {"packets_total": v["packets_total"], "packets_by_class": v["packets_by_class"],
                             "clean": v["clean"], "dropped": v["dropped"]} for k, v in self.captures.items()},
            "notes": [self.scrub(n) for n in self.notes],
        }


def reason(x):
    text = x["error"] or x["body"]
    for key in ("dns: no answer", "timed out", "lost during the request", "not ready"):
        if key in str(text):
            return "HTTP %s, %s" % (x["status"], key)
    return "HTTP %s" % x["status"]


def outcomes(results):
    return "; ".join("HTTP %s in %d ms" % (r["status"], r["ms"]) if r["status"]
                     else "%s in %d ms" % (r["error"], r["ms"]) for r in results)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary", required=True)
    ap.add_argument("--samples", type=int, default=30)
    ap.add_argument("--pause", type=float, default=0.5)
    ap.add_argument("--ready-timeout", type=int, default=180)
    ap.add_argument("--only", default="selftest,never_up,bad_host,live,killed,proxy_env,ipv6")
    args = ap.parse_args()
    # a killed run must still tear its namespace down; timeout(1) and run.sh can both signal us
    def stop(*_):
        for sig in STOP_SIGNALS:
            signal.signal(sig, signal.SIG_IGN)
        sys.exit(143)
    for sig in STOP_SIGNALS:
        signal.signal(sig, stop)
    b = Bench(args)
    b.live_ok, b.bootstrap_s, b.source, b.latency, b.load = False, None, None, [], []
    for phase in args.only.split(","):
        log("phase", phase)
        try:
            getattr(b, phase)()
        except Exception as e:
            b.check(phase, "harness", "phase completes", "harness error: %s: %s" % (type(e).__name__, e), False)
    rep = b.report()
    (b.run / "report.json").write_text(json.dumps(rep, indent=2) + "\n")
    log("raw output in", b.run)
    if b.standin or args.only != ap.get_default("only"):
        log("partial or stand-in run: reports/routing-report.json left alone")
    else:
        old = ROOT / "reports" / "routing-report.json"
        if old.exists():
            prev = json.loads(old.read_text())
            if "traffic_shape" in prev:
                rep["traffic_shape"] = prev["traffic_shape"]
        old.write_text(json.dumps(rep, indent=2) + "\n")
    failed = [c["name"] for c in b.checks if not c["passed"]]
    log("%d checks, %d failed: %s" % (len(b.checks), len(failed), ", ".join(failed) or "none"))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
