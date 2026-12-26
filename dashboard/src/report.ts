import { add, h } from "./dom.ts";
import { latencyChart } from "./latency.ts";
import { resultMark, routeMark } from "./marks.ts";
import { addedLatency, conditions, count, flowName, formatMs, groupFlows, isControl, plain, ROUTE_NAMES, type BypassCheck, type FlowGroup, type Report } from "./model.ts";

const dateFormat = new Intl.DateTimeFormat("en-GB", { dateStyle: "long", timeStyle: "short", timeZone: "UTC" });

function when(iso: string | null): string {
  const t = iso === null ? NaN : Date.parse(iso);
  return Number.isNaN(t) ? "date not recorded" : `${dateFormat.format(t)} UTC`;
}

export function origin(r: Report): string {
  return `${r.transport === "simulated" ? "Simulated" : "Measured"} ${when(r.generatedAt)}. ${(r.environment ?? "Environment not recorded").replace(/\.?$/, ".")}`;
}

const capital = (s: string): string => s.slice(0, 1).toUpperCase() + s.slice(1);

export const sentence = (parts: string[]): string => {
  const s = parts.join(", ");
  return s === "" ? "" : `${capital(s)}.`;
};

export function answers(r: Report, paidOnTestnet = false): HTMLElement {
  const clear = groupFlows(r.flows.filter((f) => f.route === "clearnet")).length;
  const tally = (checks: BypassCheck[]) => `${checks.filter((c) => c.passed === true).length} of ${checks.length}`;
  const controls = r.checks.filter(isControl);
  const proxyChecks = r.checks.filter((c) => !isControl(c));
  const added = r.latency.map(addedLatency).filter((v) => v !== null);
  const lo = Math.min(...added);
  const hi = Math.max(...added);
  const ip = r.sourceIp?.differ ?? null;
  const simulated = r.transport === "simulated";
  const caveat = added.length === 0 ? "" : sentence(conditions(r));

  const rows: [string, string, string, boolean?][] = [
    ["#flows", "Went over clearnet", r.flows.length === 0 ? "Not recorded" : clear === 0 ? "Nothing" : count(clear, "kind of traffic, explained below", "kinds of traffic, explained below")],
    ["#source-ip", "Source IP", ip === null ? "Not measured" : ip ? (simulated ? "Differs, simulated" : "Hidden from the echo service") : "Exposed, same with Nym", ip === false],
    ["#bypass", "Bypass checks", r.checks.length === 0 ? "Not run" : `${tally(proxyChecks)} passed${controls.length > 0 ? `, plus ${tally(controls)} detector controls` : ""}`, r.checks.some((c) => c.passed === false)],
    [
      "#latency",
      simulated ? "Simulated added latency" : "Added latency",
      added.length === 0 ? "Not measured" : lo === hi ? `${formatMs(lo)} at the median` : `${formatMs(lo)} to ${formatMs(hi)} at the median`,
    ],
  ];
  if (paidOnTestnet) rows.push(["#payments", "Agent payment", "One, on BSC testnet"]);
  return h(
    "dl",
    { class: "answers" },
    ...rows.map(([href, term, value, bad]) => h("div", null, h("dt", null, h("a", { href }, term)), h("dd", { class: bad ? "missing" : null }, value, href === "#latency" && caveat !== "" && h("span", { class: "caveat" }, caveat)))),
  );
}

function trace(f: FlowGroup): HTMLElement {
  const el = h("span", { class: `trace ${f.route}`, "aria-hidden": "true" });
  if (f.route === "mixnet") for (let i = 0; i < 5; i++) el.append(h("i"));
  return el;
}

function flowRow(f: FlowGroup, checks: BypassCheck[]): HTMLElement {
  const unanswered = f.requests !== null && f.answered !== null && f.answered < f.requests;
  const check = unanswered && checks.find((c) => f.destinations.some((d) => d !== null && c.method?.split(/\s+/).includes(d)));
  return h(
    "li",
    null,
    h("span", { class: "flow-name" }, flowName(f.flow)),
    h("span", { class: "flow-route" }, ROUTE_NAMES[f.route]),
    trace(f),
    h(
      "span",
      { class: "host" },
      ...f.destinations.map((d) => h("span", null, d === null ? "Destination not recorded" : plain(d))),
      f.requests !== null && h("span", { class: "answered" }, f.answered === null ? count(f.requests, "request", "requests") : `${f.answered} of ${count(f.requests, "request", "requests")} returned HTTP 200`),
      check && h("span", { class: "answered" }, `Used in the bypass check "${check.name}"${check.passed === true ? ", which passed" : ""}`),
    ),
    f.route === "clearnet" &&
      h("p", { class: f.reason ? "reason" : "reason missing" }, f.reason ?? "No reason was recorded for this exception."),
  );
}

function scope(r: Report): string {
  const v6 = r.ipv6Check;
  const text = "Clearnet rows cover every test session except the proxy-variable check, which lists its own traffic. Mixnet rows cover only the main live run.";
  return v6 && r.transport === "nym"
    ? `${text} The IPv6 check sent ${count(v6.requests, "more request", "more requests")} through Nym, to ${v6.hosts.join(" and ")}; ${v6.answered === v6.requests ? "all" : v6.answered} returned HTTP 200.`
    : text;
}

function flows(r: Report): HTMLElement {
  const clear = groupFlows(r.flows.filter((f) => f.route === "clearnet"));
  const rest = groupFlows(r.flows.filter((f) => f.route !== "clearnet"));
  return h(
    "section",
    { id: "flows" },
    h("h2", null, "Where each flow went"),
    r.flows.length === 0 && h("p", { class: "none" }, "This report lists no flows."),
    r.captured && r.flows.length > 0 && h("p", { class: "lead" }, "Clearnet rows come from a packet capture. Mixnet request rows come from the proxy's own audit log. The mixnet DNS row states how the proxy resolves names and was not measured."),
    r.captured && r.flows.length > 0 && h("p", { class: "lead" }, scope(r)),
    rest.length > 0 && h("ul", { class: "flows" }, ...rest.map((f) => flowRow(f, r.checks))),
    r.flows.length > 0 && h("h3", null, "Clearnet exceptions"),
    clear.length > 0 && h("ul", { class: "flows" }, ...clear.map((f) => flowRow(f, r.checks))),
    r.flows.length > 0 && clear.length === 0 && h("p", { class: "none" }, "None. No flow in this report used clearnet."),
  );
}

function sourceIp(r: Report): HTMLElement {
  const ip = r.sourceIp;
  const section = h("section", { id: "source-ip" }, h("h2", null, "What the destination sees"));
  if (!ip) {
    section.append(h("p", { class: "none" }, "Source IP was not measured in this run."));
    return section;
  }
  const simulated = r.transport === "simulated";
  const side = (label: HTMLElement, value: string | null) =>
    h("div", null, h("dt", null, label), h("dd", null, value ?? "Not measured"));
  const outcome =
    ip.differ === null
      ? "The report does not say whether the two addresses differ."
      : ip.differ
        ? simulated
          ? "The simulator returned a different address. This does not show that Nym hid anything."
          : "The addresses differ, so the service did not see this machine's address through Nym."
        : "The addresses match. Nym did not hide this machine in this run.";
  add(section, [
    h("p", { class: "lead" }, h("span", null, "Echo service: "), h("span", { class: "host" }, ip.echoService ?? "not recorded")),
    h(
      "dl",
      { class: "addresses" },
      side(routeMark("clearnet", "Without the mixnet"), ip.clearnet),
      side(simulated ? routeMark("simulated", "Simulated mixnet") : routeMark("mixnet", "Through the mixnet"), ip.mixnet),
    ),
    h("p", { class: ip.differ === false ? "outcome missing" : "outcome" }, outcome),
    !simulated && ip.samples !== null && h("p", { class: "none" }, `Asked ${count(ip.samples, "time", "times")} through the mixnet.${ip.exitsListed ? ` Exit addresses listed in the Nym directory: ${ip.exitsListed}.` : ""}`),
  ]);
  return section;
}

function checkRow(c: BypassCheck): HTMLElement {
  const fact = (term: string, value: string | null) => h("div", null, h("dt", null, term), h("dd", null, value === null ? "Not recorded" : plain(value)));
  return h(
    "details",
    { open: c.passed === false },
    h("summary", null, h("span", { class: "check-name" }, h("strong", null, capital(c.name)), h("span", null, `Expected: ${c.expected ?? "not recorded"}`)), resultMark(c.passed)),
    h("dl", null, fact("Method", c.method), fact("Observed", c.observed)),
  );
}

function bypass(r: Report): HTMLElement {
  const section = h("section", { id: "bypass" }, h("h2", null, "Attempts to get around the mixnet"));
  if (r.checks.length === 0) {
    section.append(h("p", { class: "none" }, "No bypass checks were run for this report."));
    return section;
  }
  if (r.flows.some((f) => f.flow === "dns_encrypted")) {
    section.append(h("p", { class: "lead" }, "The capture cannot read the names inside encrypted DNS, so no check here covers them."));
  }
  const ordered = [...r.checks.filter((c) => !isControl(c)), ...r.checks.filter(isControl)];
  section.append(h("ul", { class: "checks" }, ...ordered.map((c) => h("li", null, checkRow(c)))), ...r.notes.map((n) => h("p", { class: "none note" }, n)));
  return section;
}

export function reportSections(r: Report): HTMLElement[] {
  return [flows(r), sourceIp(r), latencyChart(r), bypass(r)];
}

