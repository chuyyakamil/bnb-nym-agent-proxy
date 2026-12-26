export type Transport = "nym" | "simulated" | null;
export type Route = "mixnet" | "clearnet" | "simulated" | "blocked" | "unknown";

export interface Status {
  transport: Transport;
  ready: boolean;
  exitIp: string | null;
  uptimeS: number | null;
  failClosed: boolean | null;
  connecting: boolean;
  reason: string | null;
  warnings: string[];
}

export interface LiveFlow {
  id: number;
  ts: string | null;
  flow: string;
  host: string | null;
  method: string | null;
  route: Route;
  status: number | null;
  latencyMs: number | null;
  reason: string | null;
  request: number;
  attempt: number;
}

export interface ReportFlow {
  flow: string;
  destination: string | null;
  route: Route;
  reason: string | null;
  requests: number | null;
  answered: number | null;
}

export interface SourceIp {
  echoService: string | null;
  clearnet: string | null;
  mixnet: string | null;
  differ: boolean | null;
  samples: number | null;
  exitsListed: string | null;
}

export interface BypassCheck {
  name: string;
  method: string | null;
  expected: string | null;
  observed: string | null;
  passed: boolean | null;
}

export interface Percentiles {
  p50: number;
  p95: number | null;
}

export interface Latency {
  flow: string;
  samples: number | null;
  clearnet: Percentiles | null;
  mixnet: Percentiles | null;
  failures: number | null;
}

export interface Report {
  generatedAt: string | null;
  environment: string | null;
  transport: Transport;
  flows: ReportFlow[];
  sourceIp: SourceIp | null;
  checks: BypassCheck[];
  latency: Latency[];
  load: { mean: number; cpus: number } | null;
  notes: string[];
  latencyMethod: string | null;
  captured: boolean;
  sessions: number | null;
  ipv6Check: { requests: number; answered: number; hosts: string[] } | null;
}

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj => (typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Obj) : {});
const str = (v: unknown): string | null => (typeof v === "string" && v.trim() !== "" ? v : null);
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
const bool = (v: unknown): boolean | null => (typeof v === "boolean" ? v : null);
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);

const ROUTES: readonly string[] = ["mixnet", "clearnet", "simulated", "blocked"];
const route = (v: unknown): Route => (ROUTES.includes(v as string) ? (v as Route) : "unknown");
const transport = (v: unknown): Transport => (v === "nym" || v === "simulated" ? v : null);

export function isUnmaskedIp(v: unknown): boolean {
  if (typeof v !== "string") return false;
  const s = v.trim();
  return /^\d{1,3}(\.\d{1,3}){3}$/.test(s) || (/^[0-9a-f:]+$/i.test(s) && s.split(":").length > 3);
}

function maskIp(v: string | null): string | null {
  if (v === null || !isUnmaskedIp(v)) return v;
  return v.includes(":") ? `${v.trim().split(":")[0]}:x` : `${v.trim().split(".")[0]}.x.x.x`;
}

export function parseStatus(raw: unknown): Status {
  const o = obj(raw);
  return {
    transport: transport(o.transport),
    ready: o.ready === true,
    exitIp: str(o.exit_ip_masked),
    uptimeS: num(o.uptime_s),
    failClosed: bool(o.fail_closed),
    connecting: o.state === "connecting",
    reason: str(o.reason),
    warnings: list(o.warnings).filter((w) => str(w) !== null) as string[],
  };
}

export function parseLiveFlow(raw: unknown): LiveFlow | null {
  const o = obj(raw);
  const id = num(o.id);
  if (id === null) return null;
  return {
    id,
    ts: str(o.ts),
    flow: str(o.flow) ?? "unknown",
    host: str(o.host),
    method: str(o.rpc_method),
    route: route(o.route),
    status: num(o.status),
    latencyMs: num(o.latency_ms),
    reason: str(o.reason),
    request: num(o.request) ?? id,
    attempt: num(o.attempt) ?? 1,
  };
}

function percentiles(raw: unknown): Percentiles | null {
  const o = obj(raw);
  const p50 = num(o.p50);
  return p50 === null ? null : { p50, p95: num(o.p95) };
}

function ipv6Check(rows: Record<string, unknown>[]): Report["ipv6Check"] {
  const total = (key: string) => rows.reduce<number | null>((sum, x) => (sum === null || num(x[key]) === null ? null : sum + num(x[key])!), 0);
  const requests = total("requests");
  const answered = total("answered_200");
  if (rows.length === 0 || requests === null || answered === null || rows.some((x) => x.route !== "mixnet")) return null;
  return { requests, answered, hosts: rows.map((x) => str(x.destination)).filter((d) => d !== null) };
}

export function parseReport(raw: unknown): Report {
  const o = obj(raw);
  const kind = transport(o.transport);
  const machine = obj(obj(o.method).vm_load_1m);
  const mean = num(machine.mean);
  const cpus = num(machine.cpus);
  const ip = o.source_ip == null ? null : obj(o.source_ip);
  return {
    generatedAt: str(o.generated_at),
    environment: str(o.environment),
    transport: kind,
    flows: list(o.flows).map((f) => {
      const x = obj(f);
      const r = route(x.route);
      return {
        flow: str(x.flow) ?? "unknown",
        destination: str(x.destination),
        // The schema has no simulated route here; the transport decides what "mixnet" meant.
        route: r === "mixnet" && kind !== "nym" ? (kind === "simulated" ? "simulated" : "unknown") : r,
        reason: str(x.exception_reason),
        requests: num(x.requests),
        answered: num(x.answered_200),
      };
    }),
    sourceIp: ip && {
      echoService: str(ip.echo_service),
      clearnet: maskIp(str(ip.clearnet_masked)),
      mixnet: str(ip.mixnet),
      differ: bool(ip.differ),
      samples: num(ip.mixnet_samples),
      exitsListed: str(ip.exits_listed_in_nym_directory),
    },
    checks: list(o.bypass_checks).map((c) => {
      const x = obj(c);
      return {
        name: str(x.name) ?? "Unnamed check",
        method: str(x.method),
        expected: str(x.expected),
        observed: str(x.observed),
        passed: bool(x.passed),
      };
    }),
    latency: list(o.latency).map((l) => {
      const x = obj(l);
      const samples = num(x.samples);
      const empty = samples === 0;
      return {
        flow: str(x.flow) ?? "unknown",
        samples,
        clearnet: empty ? null : percentiles(x.clearnet_ms),
        mixnet: empty ? null : percentiles(x.mixnet_ms),
        failures: num(x.failures),
      };
    }),
    load: mean === null || cpus === null ? null : { mean, cpus },
    latencyMethod: str(obj(o.method).latency),
    captured: str(obj(o.method).capture) !== null,
    sessions: num(o.live_sessions),
    ipv6Check: ipv6Check(list(o.ipv6_check_requests).map(obj)),
    notes: list(o.notes).filter((n) => str(n) !== null) as string[],
  };
}

export function conditions(r: Report): string[] {
  const out: string[] = [];
  if (r.sessions) out.push(r.sessions === 1 ? "one tunnel session" : `${r.sessions} tunnel sessions`);
  const sizes = [...new Set(r.latency.map((l) => l.samples))];
  if (sizes.length === 1 && sizes[0] != null) out.push(`${count(sizes[0], "sample", "samples")} per flow`);
  if (r.load) out.push(`${r.load.mean > r.load.cpus ? "busy machine, " : ""}mean load ${r.load.mean} on ${count(r.load.cpus, "CPU", "CPUs")}`);
  return out;
}

export interface FlowGroup extends Omit<ReportFlow, "destination"> {
  destinations: (string | null)[];
}

/** Rows that differ only in destination become one. Rows with request counts stay separate. */
export function groupFlows(flows: ReportFlow[]): FlowGroup[] {
  const out: FlowGroup[] = [];
  for (const { destination, ...f } of flows) {
    const same = out.find((g) => f.requests === null && g.requests === null && g.flow === f.flow && g.route === f.route && g.reason === f.reason);
    if (same) same.destinations.push(destination);
    else out.push({ ...f, destinations: [destination] });
  }
  return out;
}

/** Controls test the leak detector, so they are counted apart from the proxy checks. */
export const isControl = (c: BypassCheck): boolean => c.name.startsWith("control:");

export const isTunnelEvent = (f: LiveFlow): boolean => f.flow === "tunnel";

/** Retries share a request number, so this counts calls, not attempts. */
export function countRequests(flows: LiveFlow[], only: Route | "all"): number {
  const seen = new Set<number>();
  for (const f of flows) if (!isTunnelEvent(f) && (only === "all" || f.route === only)) seen.add(f.request);
  return seen.size;
}

const FLOW_NAMES: Record<string, string> = {
  rpc_read: "RPC read",
  rpc_broadcast: "Transaction broadcast",
  log_scan: "Log scan",
  agent_api: "Agent API call",
  ip_echo: "IP echo",
};
// What the tunnel and its host send for themselves. Everything else counts as an app request.
const SUPPORT_NAMES: Record<string, string> = {
  "tunnel link": "Nym gateway link",
  nym_api: "Nym directory",
  dns_nym: "DNS for Nym hosts",
  dns_encrypted: "Encrypted DNS",
  "dns for the hosts above": "DNS for the hosts above",
};
const isSupport = (f: ReportFlow): boolean => Object.hasOwn(SUPPORT_NAMES, f.flow);
export const flowName = (flow: string): string => {
  for (const names of [FLOW_NAMES, SUPPORT_NAMES]) if (Object.hasOwn(names, flow)) return names[flow]!;
  return flow;
};

const PACKET_CLASSES: Record<string, string> = {
  dns_encrypted: "encrypted DNS",
  dns_nym: "DNS for Nym hosts",
  nym_api: "Nym directory",
  nym_gateway: "Nym gateway",
  kernel_arp: "ARP",
  kernel_ndp: "IPv6 neighbour discovery",
  leak_dns: "leaked DNS",
  leak_protected_host: "leaked to a protected host",
};

/** Rewords the benchmark's log strings for display. The raw report keeps the originals. */
export function plain(s: string): string {
  return s
    .replace(/\b(\d+)( [\w ]*?)(\w+)\(s\)/g, (_, n: string, mid: string, noun: string) => `${n}${mid}${noun}${n === "1" ? "" : "s"}`)
    .replace(/\bafter 1 tries\b/g, "after 1 try")
    .replace(/: True\b/g, ": yes")
    .replace(/: False\b/g, ": no")
    .replace(/\b[a-z]+(?:_[a-z]+)+\b/g, (w) => (Object.hasOwn(PACKET_CLASSES, w) ? PACKET_CLASSES[w]! : w));
}

export const ROUTE_NAMES: Record<Route, string> = {
  mixnet: "Nym mixnet",
  clearnet: "Clearnet",
  simulated: "Simulated",
  blocked: "Blocked",
  unknown: "Not recorded",
};

export function formatMs(ms: number): string {
  if (Math.abs(ms) < 999.5) return `${ms.toFixed(Math.abs(ms) < 10 && !Number.isInteger(ms) ? 1 : 0)} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

export const count = (n: number, one: string, many: string): string => `${n} ${n === 1 ? one : many}`;

export function addedLatency(l: Latency): number | null {
  return l.clearnet && l.mixnet ? l.mixnet.p50 - l.clearnet.p50 : null;
}

const NO_BYPASS_CHECK = "no bypass in normal operation";

export function verdict(r: Report): string {
  if (r.transport === "simulated") return "Nothing went through Nym. This was a simulator run.";
  if (r.transport === null) return "Unknown. The report does not say which transport was used.";
  if (r.flows.length === 0) return "Unknown. The report lists no traffic.";
  const app = r.flows.filter((f) => !isSupport(f));
  const total = app.length;
  const viaNym = app.filter((f) => f.route === "mixnet").length;
  if (viaNym === 0) return "Nothing in this report went through Nym.";
  if (r.sourceIp?.differ === false) return "Not proven. The echo service saw the same address with and without Nym.";
  const captureClean = r.checks.some((c) => c.name === NO_BYPASS_CHECK && c.passed === true);
  if (viaNym === total && captureClean) return "No recorded app request bypassed Nym.";
  return `${viaNym} of ${total} app flows went through Nym.`;
}

export type Connection =
  | { kind: "connecting" }
  | { kind: "unreachable" }
  | { kind: "ready" | "simulated" | "starting" | "blocked" | "direct" | "open"; status: Status };

export function connection(status: Status): Connection {
  if (!status.ready) return { kind: status.failClosed !== true ? "open" : status.connecting ? "starting" : "blocked", status };
  return { kind: status.transport === "nym" ? "ready" : status.transport === "simulated" ? "simulated" : "direct", status };
}

export function niceTicks(max: number): number[] {
  if (!(max > 0)) return [0, 1];
  const rough = max / 4;
  const mag = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= rough)!;
  const n = Math.ceil(max / step - 1e-9);
  return Array.from({ length: n + 1 }, (_, i) => i * step);
}
