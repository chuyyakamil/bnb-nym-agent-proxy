import assert from "node:assert/strict";
import { test } from "node:test";
import { addedLatency, connection, countRequests, formatMs, isUnmaskedIp, niceTicks, parseLiveFlow, parseReport, parseStatus, verdict, conditions, plain, groupFlows } from "../src/model.ts";
import { parsePayments } from "../src/payments-file.ts";

const flow = (route: string) => ({ flow: "rpc_read", destination: "a.example", route, exception_reason: null });

test("a simulated run is never shown as mixnet", () => {
  const r = parseReport({ transport: "simulated", flows: [flow("mixnet")] });
  assert.equal(r.flows[0]!.route, "simulated");
  assert.match(verdict(r), /^Nothing/);
});

test("a mixnet claim without a transport is not accepted", () => {
  const r = parseReport({ flows: [flow("mixnet")] });
  assert.equal(r.flows[0]!.route, "unknown");
  assert.match(verdict(r), /^Unknown/);
});

test("verdict counts flows and respects a failed IP check", () => {
  const flows = [flow("mixnet"), flow("mixnet"), flow("clearnet")];
  assert.equal(verdict(parseReport({ transport: "nym", flows })), "2 of 3 app flows went through Nym.");
  assert.match(verdict(parseReport({ transport: "nym", flows, source_ip: { differ: false } })), /^Not proven/);
  assert.match(verdict(parseReport({ transport: "nym", flows: [flow("clearnet")] })), /^Nothing/);
});

test("missing measurements stay null", () => {
  const r = parseReport({
    transport: "nym",
    source_ip: null,
    latency: [
      { flow: "a", samples: 5, clearnet_ms: { p50: 10, p95: 20 }, mixnet_ms: null, failures: 5 },
      { flow: "b", samples: 0, clearnet_ms: { p50: 0, p95: 0 }, mixnet_ms: { p50: 0, p95: 0 }, failures: 0 },
    ],
  });
  assert.equal(r.sourceIp, null);
  assert.equal(addedLatency(r.latency[0]!), null);
  assert.equal(r.latency[1]!.clearnet, null);
  assert.doesNotThrow(() => [null, 1, "x", []].map(parseReport));
});

test("a full clearnet address is masked", () => {
  assert.equal(parseReport({ source_ip: { clearnet_masked: "203.0.113.9" } }).sourceIp!.clearnet, "203.x.x.x");
  assert.equal(isUnmaskedIp("2001:db8::1:2"), true);
  assert.equal(isUnmaskedIp("203.x.x.x"), false);
});

test("connection state", () => {
  const of = (o: object) => connection(parseStatus(o)).kind;
  assert.equal(of({ transport: "nym", ready: true, fail_closed: true }), "ready");
  assert.equal(of({ transport: "simulated", ready: true, fail_closed: true }), "simulated");
  assert.equal(of({ transport: "nym", ready: false, fail_closed: true }), "blocked");
  assert.equal(of({ transport: "nym", ready: false }), "open");
  assert.equal(of({ transport: "nym", ready: false, fail_closed: true, state: "connecting" }), "starting");
  assert.equal(of({ transport: "clearnet", ready: true, fail_closed: false }), "direct");
});

test("retries and tunnel events do not inflate request counts", () => {
  const rows = [
    { id: 1, flow: "rpc_read", route: "mixnet", request: 7, attempt: 1 },
    { id: 2, flow: "rpc_read", route: "mixnet", request: 7, attempt: 2 },
    { id: 3, flow: "tunnel", route: "mixnet", request: 8, attempt: 1, reason: "session ready" },
    { id: 4, flow: "rpc_read", route: "blocked", request: 9, attempt: 1 },
  ].map((r) => parseLiveFlow(r)!);
  assert.equal(countRequests(rows, "all"), 2);
  assert.equal(countRequests(rows, "mixnet"), 1);
});

test("formatting", () => {
  assert.equal(formatMs(999.7), "1.00 s");
  assert.equal(formatMs(82), "82 ms");
  assert.deepEqual(niceTicks(3500), [0, 1000, 2000, 3000, 4000]);
  assert.equal(parseLiveFlow({ host: "x" }), null);
});

test("a real report's own traffic does not count as app flows", () => {
  const r = parseReport({
    transport: "nym",
    generated_at: "2026-12-26T13:56:20Z",
    flows: [
      { flow: "rpc_read", destination: "a", route: "mixnet", requests: 1, answered_200: 0 },
      { flow: "rpc_read", destination: "b", route: "mixnet", requests: 60, answered_200: 60 },
      { flow: "tunnel link", destination: "g", route: "clearnet", exception_reason: "first hop" },
      { flow: "dns_encrypted", destination: "x", route: "clearnet", exception_reason: "resolver" },
      { flow: "dns_encrypted", destination: "y", route: "clearnet", exception_reason: "resolver" },
    ],
    latency: [{ flow: "f", samples: 30 }, { flow: "g", samples: 30 }],
    live_sessions: 1,
    method: { vm_load_1m: { cpus: 12, mean: 26.4 } },
  });
  assert.equal(verdict(r), "2 of 2 app flows went through Nym.");
  const check = (passed: unknown) => ({ ...r, checks: parseReport({ bypass_checks: [{ name: "no bypass in normal operation", passed }] }).checks });
  assert.equal(verdict(check(true)), "No recorded app request bypassed Nym.");
  for (const passed of [false, null, "yes"]) assert.equal(verdict(check(passed)), "2 of 2 app flows went through Nym.");
  const leaked = { ...check(true), flows: [...r.flows, { ...r.flows[0]!, route: "clearnet" as const }] };
  assert.equal(verdict(leaked), "2 of 3 app flows went through Nym.");
  assert.equal(groupFlows(r.flows).length, 4);
  assert.equal(r.flows[0]!.answered, 0);
  assert.deepEqual(conditions(r), ["one tunnel session", "30 samples per flow", "busy machine, mean load 26.4 on 12 CPUs"]);
  assert.deepEqual(conditions(parseReport({ transport: "nym" })), []);
  assert.deepEqual(conditions(parseReport({ transport: "nym", live_sessions: 3 })), ["3 tunnel sessions"]);
});

test("payments file", () => {
  const vault = `0x${"a".repeat(40)}`;
  const hash = `0x${"b".repeat(64)}`;
  assert.deepEqual(parsePayments({ chain_id: 97, vault, transactions: [{ hash }] }), { vault, transactions: [{ hash, note: null }] });
  assert.throws(() => parsePayments({ chain_id: 56, vault, transactions: [] }));
  assert.throws(() => parsePayments({ chain_id: 97, vault, transactions: [{ hash: vault }] }));
});

test("benchmark strings are reworded for display", () => {
  assert.equal(plain("6 Nym entry gateway endpoint(s), ports 9000/tcp"), "6 Nym entry gateway endpoints, ports 9000/tcp");
  assert.equal(plain("1 Nym entry gateway endpoint(s)"), "1 Nym entry gateway endpoint");
  assert.equal(plain("HTTP 403 in 6203 ms after 1 tries"), "HTTP 403 in 6203 ms after 1 try");
  assert.equal(plain("ready: False; 5 packets (kernel_ndp 5)"), "ready: no; 5 packets (IPv6 neighbour discovery 5)");
  assert.equal(plain("eth_call to rpc_read"), "eth_call to rpc_read");
});

test("requests of the IPv6 check are totalled, or left out when a count is missing", () => {
  const row = { destination: "a.example", route: "mixnet", requests: 2, answered_200: 1 };
  assert.deepEqual(parseReport({ ipv6_check_requests: [row, { ...row, destination: "b.example" }] }).ipv6Check, { requests: 4, answered: 2, hosts: ["a.example", "b.example"] });
  assert.equal(parseReport({ ipv6_check_requests: [{ ...row, answered_200: null }] }).ipv6Check, null);
  assert.equal(parseReport({ ipv6_check_requests: [] }).ipv6Check, null);
});
