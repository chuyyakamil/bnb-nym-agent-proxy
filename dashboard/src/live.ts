import { getJson } from "./api.ts";
import { h } from "./dom.ts";
import { routeMark } from "./marks.ts";
import { countRequests, flowName, formatMs, isTunnelEvent, parseLiveFlow, type LiveFlow, type Route } from "./model.ts";

const KEEP = 500;
const SHOW = 100;
const SHORT = 12;
const FILTERS: [Route | "all", string][] = [
  ["all", "All"],
  ["mixnet", "Nym"],
  ["simulated", "Simulated"],
  ["clearnet", "Clearnet"],
  ["blocked", "Blocked"],
];

const time = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit", second: "2-digit" });

function clock(ts: string | null): string {
  const t = ts === null ? NaN : Date.parse(ts);
  return Number.isNaN(t) ? "No time" : time.format(t);
}

function tunnelRow(f: LiveFlow): HTMLElement {
  const took = f.latencyMs === null ? "" : formatMs(f.latencyMs);
  const time = took && (f.reason?.startsWith("session ended") ? `Lasted ${took}` : `Took ${took}`);
  return h(
    "tr",
    { role: "row", class: "event" },
    h("td", { role: "cell", class: "time" }, clock(f.ts)),
    h("td", { role: "cell", class: "via" }, "Tunnel"),
    h("td", { role: "cell", class: "what" }, f.reason ?? "Event not recorded"),
    h("td", { role: "cell", class: "call plain" }),
    h("td", { role: "cell", class: "ms" }, time),
  );
}

function row(f: LiveFlow): HTMLElement {
  if (isTunnelEvent(f)) return tunnelRow(f);
  const outcome = f.route === "blocked" ? "Not sent" : f.latencyMs === null ? "Not measured" : formatMs(f.latencyMs);
  const failure = f.route === "blocked" ? null : f.status === null ? "No reply" : f.status >= 400 ? `HTTP ${f.status}` : null;
  return h(
    "tr",
    { role: "row" },
    h("td", { role: "cell", class: "time" }, clock(f.ts)),
    h("td", { role: "cell", class: "via" }, routeMark(f.route)),
    h(
      "td",
      { role: "cell", class: "what" },
      h("span", { class: "host" }, f.host ?? "No host"),
      f.reason && h("span", { class: "why" }, f.reason),
    ),
    h("td", { role: "cell", class: f.method ? "call" : "call plain" }, f.method ?? flowName(f.flow), f.attempt > 1 && h("span", { class: "why" }, `Attempt ${f.attempt}`)),
    h("td", { role: "cell", class: "ms" }, outcome, failure && h("span", { class: "why" }, failure)),
  );
}

export function liveFlows(): HTMLElement {
  let kept: LiveFlow[] = [];
  let queue: LiveFlow[] = [];
  let filter: Route | "all" = "all";
  let loadFailed = false;
  let paused = false;
  let frame = 0;
  const seen = new Set<number>();

  const body = h("tbody", { role: "rowgroup" });
  const empty = h("p", { class: "none" });
  const more = h("button", { type: "button", class: "more", "aria-expanded": "false", click: () => {
    body.classList.toggle("short");
    chrome();
  } });
  body.classList.add("short");
  const matches = (f: LiveFlow) => filter === "all" || (f.route === filter && !isTunnelEvent(f));

  const counts = new Map<string, HTMLElement>();
  const buttons = FILTERS.map(([key, label]) => {
    const n = h("span", { class: "n" }, "0");
    counts.set(key, n);
    return h("button", { type: "button", "aria-pressed": String(key === "all"), "data-key": key, click: () => setFilter(key) }, label, key === "mixnet" && h("span", { class: "wide" }, " mixnet"), " ", n);
  });
  const pause = h("button", { type: "button", class: "pause", click: () => togglePause() }, "Pause");

  function chrome(): void {
    for (const b of buttons) {
      const key = b.dataset.key!;
      const n = countRequests(kept, key as Route | "all");
      counts.get(key)!.textContent = String(n);
      b.setAttribute("aria-pressed", String(key === filter));
      b.hidden = key === "simulated" && n === 0 && filter !== key;
    }
    pause.textContent = !paused ? "Pause" : queue.length > 0 ? `Resume, ${queue.length} new` : "Resume";
    const short = body.classList.contains("short");
    more.hidden = body.childElementCount <= SHORT;
    more.textContent = short ? "Show older rows" : "Show fewer";
    more.setAttribute("aria-expanded", String(!short));
    empty.hidden = body.childElementCount > 0;
    empty.textContent =
      kept.length === 0 && loadFailed
        ? "Past requests could not be loaded. New ones will appear here when the proxy answers."
        : kept.length === 0
        ? "No requests yet. Set your wallet's RPC URL to http://127.0.0.1:8545/rpc/bsc and they will appear here."
        : "No recent requests took this route.";
  }

  function redraw(): void {
    body.replaceChildren(...kept.filter(matches).slice(0, SHOW).map(row));
    chrome();
  }

  function flush(): void {
    frame = 0;
    if (!paused && queue.length > 0) {
      const batch = queue.sort((a, b) => b.id - a.id);
      queue = [];
      // A backfill can arrive after newer live rows.
      const late = kept.length > 0 && batch.at(-1)!.id < kept[0]!.id;
      kept = [...batch, ...kept];
      if (late) kept.sort((a, b) => b.id - a.id);
      for (const old of kept.splice(KEEP)) seen.delete(old.id);
      if (late) return redraw();
      body.prepend(...batch.filter(matches).slice(0, SHOW).map(row));
      while (body.childElementCount > SHOW) body.lastElementChild!.remove();
    }
    chrome();
  }

  function push(raw: unknown): void {
    const f = parseLiveFlow(raw);
    if (!f || seen.has(f.id)) return;
    seen.add(f.id);
    queue.push(f);
    if (queue.length > KEEP) for (const old of queue.splice(0, queue.length - KEEP)) seen.delete(old.id);
    frame ||= requestAnimationFrame(flush);
  }

  function setFilter(key: Route | "all"): void {
    filter = key;
    redraw();
  }

  function togglePause(): void {
    paused = !paused;
    flush();
  }

  const backfill = () =>
    getJson("api/flows").then(
      (all) => {
        loadFailed = false;
        if (Array.isArray(all)) all.forEach(push);
        chrome();
      },
      () => {
        loadFailed = true;
        chrome();
      },
    );

  const events = new EventSource("api/events");
  // Fires on every reconnect too, so rows missed while offline are fetched again.
  events.addEventListener("open", backfill);
  const receive = (e: Event) => {
    try {
      push(JSON.parse((e as MessageEvent<string>).data));
    } catch {
      console.warn("ignored a malformed flow event");
    }
  };
  events.addEventListener("message", receive);
  events.addEventListener("flow", receive);
  void backfill();
  chrome();

  return h(
    "section",
    { id: "live", class: "live" },
    h("div", { class: "live-head" }, h("h2", null, "Live requests"), h("div", { class: "filters", role: "group", "aria-label": "Filter by route" }, ...buttons), pause),
    h(
      "table",
      { class: "requests", role: "table" },
      h(
        "thead",
        { role: "rowgroup" },
        h("tr", { role: "row" }, ...["Time", "Route", "Host", "Method", "Latency"].map((t) => h("th", { scope: "col", role: "columnheader" }, t))),
      ),
      body,
    ),
    more,
    empty,
  );
}
