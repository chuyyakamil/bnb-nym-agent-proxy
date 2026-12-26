"""Stand-in for the proxy, used to test the leak check itself. It has no privacy properties.

--mode tight: contacts the Nym directory and one entry gateway, answers RPC with a canned value.
--mode leaky: the same, plus one direct DNS lookup and one direct RPC call per request.
"""
import argparse
import json
import socket
import ssl
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ap = argparse.ArgumentParser()
ap.add_argument("--mode", choices=["tight", "leaky"], required=True)
ap.add_argument("--port", type=int, default=8545)
ap.add_argument("--gateway", help="ip:port of a Nym entry gateway")
ap.add_argument("--rpc-host", default="bsc-dataseed.bnbchain.org")
ap.add_argument("--v6-host", help="also try a direct IPv6 connection to this host")
args = ap.parse_args()


def direct_rpc(body):
    if args.v6_host:
        try:
            infos = socket.getaddrinfo(args.v6_host, 443, socket.AF_INET6, socket.SOCK_STREAM)
            with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as s:
                s.settimeout(2)
                s.connect(infos[0][4])
        except OSError:
            pass
    socket.getaddrinfo(args.rpc_host, 443, type=socket.SOCK_STREAM)
    req = urllib.request.Request("https://%s/" % args.rpc_host, body, {"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=15) as r:
        return r.read()


class Handler(BaseHTTPRequestHandler):
    def reply(self, code, body):
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/api/flows":
            return self.reply(200, b"[]")
        self.reply(200, json.dumps({"transport": "simulated", "ready": True, "standin": args.mode}).encode())

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0)))
        if args.mode == "leaky":
            try:
                self.reply(200, direct_rpc(body))
            except OSError as e:
                self.reply(502, json.dumps({"error": str(e)}).encode())
        else:
            self.reply(200, b'{"jsonrpc":"2.0","id":1,"result":"0x0"}')

    def log_message(self, *a):
        pass


ctx = ssl.create_default_context()
with socket.create_connection(("validator.nymtech.net", 443), 15) as s, \
        ctx.wrap_socket(s, server_hostname="validator.nymtech.net") as t:
    t.sendall(b"HEAD /api/v1/epoch/current HTTP/1.1\r\nhost: validator.nymtech.net\r\nconnection: close\r\n\r\n")
    t.recv(1024)
if args.gateway:
    host, port = args.gateway.rsplit(":", 1)
    try:
        socket.create_connection((host, int(port)), 10).close()
    except OSError as e:
        print("gateway:", e, flush=True)
ThreadingHTTPServer(("127.0.0.1", args.port), Handler).serve_forever()
