"""Four read methods on BSC testnet through a running release proxy, on the live mixnet.

Usage: methods.py path/to/nym-bsc-proxy [rounds] [output directory]
Writes one line per caller request (requests.log) and one per attempt (attempts.log).
"""
import json
import os
import pathlib
import sqlite3
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request

PORT = 18645
BASE = f"http://127.0.0.1:{PORT}"
ROOT = pathlib.Path(__file__).resolve().parents[2]
BINARY = pathlib.Path(sys.argv[1]).resolve()
ROUNDS = int(sys.argv[2]) if len(sys.argv) > 2 else 30
OUT = pathlib.Path(sys.argv[3] if len(sys.argv) > 3 else "methods").resolve()
MULTICALL = "0xcA11bde05977b3631167028862bE2a173976CA11"
WBNB = "0xae13d989daC2f0dEbFf460aC112a837C89BAa7cd"
IDLE_S = 120


def get(path):
    with urllib.request.urlopen(BASE + path, timeout=5) as r:
        return json.load(r)


def rpc(method, params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(f"{BASE}/rpc/bsc-testnet", body, {"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        return {"error": f"{e.code} {e.read()[:200].decode()}"}
    except OSError as e:
        return {"error": str(e)}


def cpu(pid):
    f = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")


OUT.mkdir(parents=True, exist_ok=True)
db = OUT / "audit.db"
db.unlink(missing_ok=True)
text = (ROOT / "nym-bsc.example.yaml").read_text()
text = text.replace("127.0.0.1:8545", f"127.0.0.1:{PORT}").replace("./data/nym-bsc-audit.db", str(db))
(OUT / "config.yaml").write_text(text)
proxy = subprocess.Popen([BINARY, "serve", "--config", OUT / "config.yaml"], cwd=OUT,
                         stdout=subprocess.DEVNULL, stderr=open(OUT / "proxy.err", "w"))
try:
    start = time.time()
    while True:
        time.sleep(1)
        assert proxy.poll() is None, "proxy exited, see proxy.err"
        try:
            state = get("/api/status")
            if state["ready"]:
                break
        except OSError:
            pass
        if time.time() - start > 600:
            sys.exit(f"not ready after 600 s: {state}")
    print(f"ready after {time.time() - start:.0f} s")
    rows, head = [], None
    with open(OUT / "requests.log", "w") as log:
        for i in range(ROUNDS):
            for method in ("eth_chainId", "eth_blockNumber", "eth_call", "eth_getLogs"):
                if method == "eth_call":
                    params = [{"to": MULTICALL, "data": "0x3408e470"}, "latest"]
                elif method == "eth_getLogs":
                    if head is None:
                        continue
                    params = [{"address": WBNB, "fromBlock": hex(head - 600), "toBlock": hex(head - 100)}]
                else:
                    params = []
                at, t = time.strftime("%FT%TZ", time.gmtime()), time.time()
                answer = rpc(method, params)
                ms = round((time.time() - t) * 1000)
                result = answer.get("result")
                good = {"eth_chainId": result == "0x61",
                        "eth_blockNumber": isinstance(result, str) and int(result or "0", 16) > 0,
                        "eth_call": isinstance(result, str) and int(result or "0", 16) == 97,
                        "eth_getLogs": isinstance(result, list)}[method]
                if good and method == "eth_blockNumber":
                    head = int(result, 16)
                row = {"at": at, "round": i, "method": method, "ok": good, "ms": ms,
                       "error": None if good else str(answer.get("error"))[:200]}
                rows.append(row)
                log.write(json.dumps(row) + "\n")
                log.flush()
    before = cpu(proxy.pid)
    time.sleep(IDLE_S)
    idle = (cpu(proxy.pid) - before) / IDLE_S
    con = sqlite3.connect(db)
    con.row_factory = sqlite3.Row
    with open(OUT / "attempts.log", "w") as log:
        for r in con.execute("select * from flows order by id"):
            log.write(json.dumps(dict(r)) + "\n")
    for method in ("eth_chainId", "eth_blockNumber", "eth_call", "eth_getLogs"):
        mine = [r for r in rows if r["method"] == method]
        ok = [r["ms"] for r in mine if r["ok"]]
        print(f"{method}: {len(ok)} of {len(mine)} ok, median {statistics.median(ok or [0]):.0f} ms, max {max(ok or [0])} ms")
    calls = {}
    for r in con.execute("select host, request, attempt, status from flows where flow <> 'tunnel' order by id"):
        calls.setdefault(r["request"], []).append((r["host"], r["status"] == 200))
    for host in sorted({t[0][0] for t in calls.values()}):
        tries = [[ok for _, ok in t] for t in calls.values() if t[0][0] == host]
        print(f"{host}: {len(tries)} outbound calls, HTTP 200 on first attempt {sum(t[0] for t in tries)}, "
              f"after retries {sum(any(t) for t in tries)}")
    print(f"idle CPU: {idle:.1%} of one core over {IDLE_S} s")
finally:
    proxy.terminate()
    proxy.wait(30)
