"""HTTP helpers: the proxy through its unix-socket relay, and a direct baseline."""
import http.client
import ipaddress
import json
import socket
import time
import urllib.parse


class UnixHTTP(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("127.0.0.1", timeout=timeout)
        self.path = str(path)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def _finish(conn, method, path, body, headers):
    t = time.monotonic()
    try:
        conn.request(method, path, body, headers)
        r = conn.getresponse()
        data = r.read()
        return {"ms": (time.monotonic() - t) * 1000, "status": r.status, "body": data.decode("utf-8", "replace"),
                "error": None}
    except (OSError, http.client.HTTPException) as e:
        return {"ms": (time.monotonic() - t) * 1000, "status": None, "body": "", "error": type(e).__name__ + ": " + str(e)}
    finally:
        conn.close()


class Proxy:
    def __init__(self, sock, timeout=120):
        self.sock, self.timeout = sock, timeout

    def _call(self, method, path, payload=None):
        body = None if payload is None else json.dumps(payload)
        return _finish(UnixHTTP(self.sock, self.timeout), method, path, body,
                       {"content-type": "application/json", "host": "127.0.0.1:8545"})

    def get(self, path):
        return self._call("GET", path)

    def rpc(self, network, payload):
        return self._call("POST", "/rpc/" + network, payload)

    def status(self):
        try:
            return json.loads(self.get("/api/status")["body"])
        except ValueError:
            return {}


_idle = {}


def direct(url, payload=None, timeout=30, max_idle=45):
    """Direct request that keeps connections open for as long as the proxy's own pool does."""
    u = urllib.parse.urlsplit(url)
    body = None if payload is None else json.dumps(payload)
    headers = {"content-type": "application/json", "user-agent": "routing-bench"}
    conn, since = _idle.pop(u.hostname, (None, 0))
    if conn and time.monotonic() - since > max_idle:
        conn.close()
        conn = None
    t = time.monotonic()
    for reused in ([True, False] if conn else [False]):
        if not reused:
            conn = http.client.HTTPSConnection(u.hostname, 443, timeout=timeout)
        try:
            conn.request("POST" if body else "GET", u.path or "/", body, headers)
            r = conn.getresponse()
            data = r.read()
            if not r.will_close:
                _idle[u.hostname] = (conn, time.monotonic())
            return {"ms": (time.monotonic() - t) * 1000, "status": r.status, "body": data.decode("utf-8", "replace"),
                    "error": None}
        except (OSError, http.client.HTTPException) as e:
            conn.close()
            if not reused:
                return {"ms": (time.monotonic() - t) * 1000, "status": None, "body": "",
                        "error": type(e).__name__ + ": " + str(e)}


def rpc_ok(res):
    """A JSON-RPC answer counts only with a result: an HTTP 200 carrying an error is a failure."""
    try:
        v = json.loads(res["body"])
        return res["status"] == 200 and isinstance(v, dict) and v.get("error") is None and "result" in v
    except ValueError:
        return False


def ip_ok(res):
    return res["status"] == 200 and extract_ip(res["body"]) is not None


def extract_ip(text):
    text = text.strip()
    try:
        v = json.loads(text)
        text = v.get("ip", "") if isinstance(v, dict) else str(v)
    except ValueError:
        pass
    try:
        return str(ipaddress.ip_address(text.strip()))
    except ValueError:
        return None


def mask(ip):
    a = ipaddress.ip_address(ip)
    return ip.split(".")[0] + ".x.x.x" if a.version == 4 else ip.split(":")[0] + ":x::"


def percentile(values, q):
    """Linear interpolation between closest ranks."""
    v = sorted(values)
    if not v:
        return None
    k = (len(v) - 1) * q
    lo = int(k)
    hi = min(lo + 1, len(v) - 1)
    return round(v[lo] + (v[hi] - v[lo]) * (k - lo), 1)
