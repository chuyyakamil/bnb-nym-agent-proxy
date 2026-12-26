// Invented values for UI work. Addresses come from the documentation ranges in RFC 5737.
export const MARKER = "SAMPLE-ENVIRONMENT";

export const report = {
  generated_at: "2026-12-26T09:00:00Z",
  environment: `${MARKER}: mock server, no network traffic`,
  transport: "nym",
  flows: [
    { flow: "rpc_read", destination: "bsc-dataseed.bnbchain.org", route: "mixnet", exception_reason: null },
    { flow: "rpc_broadcast", destination: "bsc-dataseed.ninicoin.io", route: "mixnet", exception_reason: null },
    { flow: "log_scan", destination: "bsc-dataseed.defibit.io", route: "mixnet", exception_reason: null },
    { flow: "agent_api", destination: "opbnb-mainnet-rpc.bnbchain.org", route: "mixnet", exception_reason: null },
    { flow: "ip_echo", destination: "api.ipify.org", route: "mixnet", exception_reason: null },
    {
      flow: "ip_echo",
      destination: "api.ipify.org",
      route: "clearnet",
      exception_reason: "Baseline for the source IP comparison. Sent once by the report command, never by the proxy.",
    },
  ],
  source_ip: { echo_service: "api.ipify.org", clearnet_masked: "203.x.x.x", mixnet: "198.51.100.23", differ: true },
  bypass_checks: [
    { name: "Host not on the allowlist", method: "POST through the proxy to example.org", expected: "HTTP 403, no socket opened", observed: "HTTP 403, no socket opened", passed: true },
    { name: "Tunnel stopped mid-request", method: "Close the tunnel, then send eth_blockNumber", expected: "Request refused", observed: "Request refused", passed: true },
    { name: "DNS outside the tunnel", method: "Capture port 53 on the host while resolving", expected: "0 packets", observed: "0 packets", passed: true },
    { name: "Direct socket from the process", method: "Trace connect calls during 20 requests", expected: "Gateway address only", observed: "Gateway address only", passed: true },
  ],
  latency: [
    { flow: "rpc_read", samples: 20, clearnet_ms: { p50: 100, p95: 200 }, mixnet_ms: { p50: 1500, p95: 2500 }, failures: 0 },
    { flow: "log_scan", samples: 20, clearnet_ms: { p50: 300, p95: 500 }, mixnet_ms: { p50: 2000, p95: 3500 }, failures: 1 },
    { flow: "agent_api", samples: 20, clearnet_ms: { p50: 200, p95: 300 }, mixnet_ms: { p50: 1700, p95: 3000 }, failures: 0 },
  ],
};

export const status = { transport: "nym", ready: true, exit_ip_masked: "198.x.x.x", uptime_s: 4380, fail_closed: true, state: "ready", reason: null, warnings: [] };

const LIVE = [
  ["rpc_read", "bsc-dataseed.bnbchain.org", "eth_blockNumber", "mixnet", 200, 1400, null],
  ["rpc_read", "bsc-dataseed.defibit.io", "eth_getBalance", "mixnet", 200, 1600, null],
  ["log_scan", "bsc-dataseed.bnbchain.org", "eth_getLogs", "mixnet", 200, 2300, null],
  ["agent_api", "telemetry.example.com", null, "blocked", 403, 0, "Destination is not on the allowlist"],
  ["rpc_read", "bsc-dataseed.bnbchain.org", "eth_call", "mixnet", 200, 1500, null],
  ["rpc_broadcast", "bsc-dataseed.ninicoin.io", "eth_sendRawTransaction", "mixnet", 200, 3100, null],
  ["ip_echo", "api.ipify.org", null, "mixnet", 200, 1800, null],
  ["rpc_read", "opbnb-mainnet-rpc.bnbchain.org", "eth_chainId", "mixnet", null, 1200, "request timed out after 1200 ms"],
  ["rpc_read", "opbnb-mainnet-rpc.bnbchain.org", "eth_chainId", "mixnet", 200, 1700, null, 2],
  ["rpc_read", "bsc-dataseed.bnbchain.org", "eth_getBalance", "mixnet", 200, 1450, null],
  ["rpc_read", "bsc-dataseed.defibit.io", "eth_call", "mixnet", 200, 1300, null],
];

export const STEP = 1500;
const CYCLE = 66;
const ENDED = 9;
const READY = 14;
export const reconnecting = (id) => id % CYCLE >= ENDED && id % CYCLE < READY;

function tunnelEvent(id) {
  const n = id % CYCLE;
  if (n === ENDED) return { latency_ms: (CYCLE - READY + ENDED) * STEP, reason: "session ended: no replies" };
  if (n === READY) return { latency_ms: (READY - ENDED) * STEP, reason: "session ready" };
  return null;
}

export function liveFlow(id, at, scenario) {
  const [flow, host, rpc_method, route, code, latency_ms, reason, attempt = 1] = LIVE[id % LIVE.length];
  const row = { id, ts: new Date(at).toISOString(), flow, host, rpc_method, route, status: code, latency_ms, reason, request: id - attempt + 1, attempt, session: 1 };
  const event = ["down", "connecting"].includes(scenario) ? null : tunnelEvent(id);
  if (event) Object.assign(row, { flow: "tunnel", host: "nym-tunnel", rpc_method: null, route: "mixnet", status: null, attempt: 1, request: id, ...event });
  else if (reconnecting(id)) Object.assign(row, { route: "blocked", status: 503, latency_ms: 0, reason: "Tunnel is not ready", attempt: 1, request: id });
  if (event && scenario !== "hostile") return row;
  if (["down", "connecting"].includes(scenario)) Object.assign(row, { route: "blocked", status: 503, latency_ms: 0, reason: "Tunnel is not ready", attempt: 1, request: id });
  if (scenario === "simulated" && route === "mixnet") row.route = "simulated";
  if (scenario === "hostile") Object.assign(row, { host: HOSTILE, reason: HOSTILE, rpc_method: HOSTILE });
  return row;
}

const HOSTILE = `<img src=x onerror="window.pwned=1">${"a".repeat(90)}.example`;

export function scenarioReport(name) {
  const r = structuredClone(report);
  if (name === "simulated") Object.assign(r, { transport: "simulated" });
  if (name === "sameip") r.source_ip.differ = false;
  if (name === "nulls") {
    Object.assign(r, { source_ip: null, bypass_checks: [] });
    r.flows[5].exception_reason = null;
    r.latency[0].mixnet_ms = { p50: null, p95: null };
    Object.assign(r.latency[1], { samples: 0, clearnet_ms: { p50: 0, p95: 0 }, mixnet_ms: { p50: 0, p95: 0 } });
    r.latency[2].failures = null;
  }
  if (name === "hostile") {
    for (const f of r.flows) Object.assign(f, { destination: HOSTILE, exception_reason: HOSTILE });
    Object.assign(r, { environment: HOSTILE });
    Object.assign(r.source_ip, { echo_service: HOSTILE, mixnet: HOSTILE, clearnet_masked: "203.0.113.9" });
    for (const c of r.bypass_checks) Object.assign(c, { name: HOSTILE, observed: HOSTILE, method: HOSTILE, passed: false });
    r.latency[0].flow = HOSTILE;
  }
  return r;
}
