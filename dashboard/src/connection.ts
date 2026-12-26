import { getJson } from "./api.ts";
import { command, h } from "./dom.ts";
import { glyph } from "./marks.ts";
import { connection, parseStatus, type Connection, type Route } from "./model.ts";

const POLL_MS = 3000;
export const SERVE = "nym-bsc-proxy serve --config nym-bsc.example.yaml";

function uptime(s: number | null): string {
  if (s === null) return "Not reported";
  const d = Math.floor(s / 86400);
  const hr = Math.floor(s / 3600) % 24;
  const m = Math.floor(s / 60) % 60;
  return d > 0 ? `${d} d ${hr} h` : hr > 0 ? `${hr} h ${m} min` : m > 0 ? `${m} min` : "Under a minute";
}

interface Copy {
  route: Route;
  title: string;
  detail: string;
}

function copy(c: Connection): Copy {
  switch (c.kind) {
    case "connecting":
      return { route: "unknown", title: "Checking the proxy", detail: "" };
    case "unreachable":
      return { route: "blocked", title: "The proxy is not answering", detail: "Requests sent to it will fail. Start it with:" };
    case "ready":
      return {
        route: "mixnet",
        title: "Connected to Nym",
        detail: c.status.failClosed === true ? "If the tunnel drops, requests are refused." : "Fail-closed is off. If the tunnel drops, requests may leave over clearnet.",
      };
    case "simulated":
      return { route: "simulated", title: "Simulator running, not Nym", detail: "Requests below never reach the mixnet." };
    case "starting":
      return { route: "blocked", title: "Connecting to Nym", detail: "The proxy refuses requests until the tunnel is up." };
    case "direct":
      return { route: "clearnet", title: "Not using Nym", detail: "The proxy reports a transport that is not the mixnet. Requests may expose your IP address." };
    case "blocked":
      return { route: "blocked", title: "Tunnel down, all requests blocked", detail: "The proxy refuses every request until the tunnel is back. Nothing falls back to clearnet." };
    case "open":
      return { route: "clearnet", title: "Tunnel down, fail-closed not confirmed", detail: "Requests may leave over clearnet. Set fail_closed: true in the config and restart the proxy." };
  }
}

export function connectionState(): HTMLElement {
  const box = h("div", { class: "state", role: "status" });
  const facts = h("dl", { class: "facts" });
  let shown = "";

  function draw(c: Connection): void {
    const next = c.kind + ("status" in c ? JSON.stringify([c.status.failClosed, c.status.reason, c.status.warnings]) : "");
    // Redrawing on every poll would make screen readers repeat the state.
    if (next !== shown) {
      shown = next;
      const t = copy(c);
      wrap.dataset.kind = c.kind;
      box.replaceChildren(glyph(t.route), h("h1", null, t.title), h("p", null, t.detail));
      if ("status" in c) {
        const { reason, warnings } = c.status;
        if (reason) box.append(h("p", { class: "cause" }, `Cause: ${reason}`));
        if (warnings.length > 0) box.append(h("ul", { class: "warnings" }, ...warnings.map((w) => h("li", null, `Warning: ${w}`))));
      }
      if (c.kind === "unreachable") box.append(command(SERVE));
    }
    const pairs: [string, string][] =
      "status" in c ? [["Exit IP", c.status.ready ? (c.status.exitIp ?? "Not measured") : "No tunnel"], ["Proxy uptime", uptime(c.status.uptimeS)]] : [];
    facts.replaceChildren(...pairs.map(([k, v]) => h("div", null, h("dt", null, k), h("dd", null, v))));
  }

  const wrap = h("div", { class: "connection" }, box, facts);

  async function poll(): Promise<void> {
    try {
      draw(connection(parseStatus(await getJson("api/status"))));
    } catch {
      draw({ kind: "unreachable" });
    }
    setTimeout(poll, POLL_MS);
  }
  draw({ kind: "connecting" });
  void poll();
  return wrap;
}
