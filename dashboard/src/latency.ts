import { add, h } from "./dom.ts";
import { addedLatency, conditions, count, flowName, formatMs, niceTicks, type Latency, type Percentiles, type Report } from "./model.ts";

type Lane = "clearnet" | "mixnet" | "simulated";

const spoken = (name: string, p: Percentiles | null): string =>
  p ? `${name}: median ${formatMs(p.p50)}, p95 ${p.p95 === null ? "not measured" : formatMs(p.p95)}` : `${name}: not measured`;

function lane(kind: Lane, p: Percentiles | null, max: number): HTMLElement {
  if (!p) return h("div", { class: `lane ${kind}` }, h("span", { class: "lane-value none" }, "Not measured"));
  const end = Math.max(p.p95 ?? p.p50, p.p50);
  const bar = h("span", { class: "spread" });
  bar.style.left = `${(p.p50 / max) * 100}%`;
  bar.style.width = `${((end - p.p50) / max) * 100}%`;
  const dot = h("span", { class: "median" });
  dot.style.left = `${(p.p50 / max) * 100}%`;
  const before = p.p50 / max > 0.3;
  const value = h("span", { class: before ? "lane-value before" : "lane-value" }, formatMs(p.p50));
  value.style.left = `${((before ? p.p50 : end) / max) * 100}%`;
  return h("div", { class: `lane ${kind}` }, bar, dot, value);
}

function sampleText(l: Latency): string {
  const samples = l.samples === null ? "Sample count not recorded" : count(l.samples, "sample", "samples");
  if (l.failures === 0) return samples;
  return `${samples}, ${l.failures === null ? "failures not recorded" : `${l.failures} failed`}`;
}

function table(rows: Latency[], mixName: string): HTMLElement {
  const cell = (v: number | null | undefined) => h("td", null, v == null ? "Not measured" : formatMs(v));
  const plain = (v: number | null) => h("td", null, v === null ? "Not recorded" : String(v));
  const head = ["Flow", "Clearnet median", "Clearnet p95", `${mixName} median`, `${mixName} p95`, "Samples", "Failed"];
  return h(
    "details",
    null,
    h("summary", null, "Show all figures"),
    h(
      "div",
      { class: "scroll", tabindex: 0, role: "region", "aria-label": "Latency figures" },
      h(
        "table",
        { class: "figures" },
        h("thead", null, h("tr", null, ...head.map((t) => h("th", { scope: "col" }, t)))),
        h(
          "tbody",
          null,
          ...rows.map((l) =>
            h(
              "tr",
              null,
              h("th", { scope: "row" }, flowName(l.flow)),
              cell(l.clearnet?.p50),
              cell(l.clearnet?.p95),
              cell(l.mixnet?.p50),
              cell(l.mixnet?.p95),
              plain(l.samples),
              plain(l.failures),
            ),
          ),
        ),
      ),
    ),
  );
}

export function latencyChart(r: Report): HTMLElement {
  const simulated = r.transport === "simulated";
  const mix: Lane = simulated ? "simulated" : "mixnet";
  const mixName = simulated ? "Simulated" : "Mixnet";
  const section = h("section", { id: "latency" }, h("h2", null, "What it costs in latency"));
  const values = r.latency.flatMap((l) => [l.clearnet?.p50, l.clearnet?.p95, l.mixnet?.p50, l.mixnet?.p95]).filter((v) => v != null);
  if (values.length === 0) {
    section.append(h("p", { class: "none" }, "Latency was not measured in this run."));
    return section;
  }

  const ticks = niceTicks(Math.max(...values));
  const max = ticks[ticks.length - 1]!;
  const axis = (cls: string, text: boolean) => {
    const el = h("div", { class: cls, "aria-hidden": "true" });
    for (const t of ticks) {
      const mark = h("span", null, text ? (t === 0 ? "0" : formatMs(t).replace(/\.?0+ s$/, " s")) : "");
      mark.style.left = `${(t / max) * 100}%`;
      el.append(mark);
    }
    return el;
  };

  const measured = conditions(r).join(", ");
  add(section, [
    measured !== "" &&
      h("p", { class: "lead" }, `Measured in ${measured.startsWith("one") ? "" : "one run: "}${measured}. This is too little data to say how often mixnet requests fail. Sessions sometimes stop answering, and a request can fail even after retries.`),
    h(
      "p",
      { class: "legend" },
      h("span", { class: "key clearnet" }, "Clearnet"),
      h("span", { class: `key ${mix}` }, mixName),
      h("span", null, `Dot and number are the median, line runs to p95. The right column is the median added by the ${simulated ? "simulator" : "mixnet"}.`),
    ),
    h(
      "div",
      { class: "chart" },
      ...r.latency.map((l) => {
        const added = addedLatency(l);
        const clear = spoken("Clearnet", l.clearnet);
        const mixed = spoken(mixName, l.mixnet);
        return h(
          "div",
          { class: "chart-row" },
          h("div", { class: "chart-name" }, h("strong", null, flowName(l.flow)), h("span", null, sampleText(l))),
          h(
            "div",
            { class: "plot", tabindex: 0, role: "img", "aria-label": `${flowName(l.flow)}. ${clear}. ${mixed}.` },
            axis("grid", false),
            lane("clearnet", l.clearnet, max),
            lane(mix, l.mixnet, max),
            h("div", { class: "tip", "aria-hidden": "true" }, h("span", null, clear), h("span", null, mixed)),
          ),
          h("div", { class: added === null ? "added none" : "added" }, added === null ? "Not measured" : `${added < 0 ? "-" : "+"}${formatMs(Math.abs(added))}`),
        );
      }),
      h("div", { class: "chart-row axis-row" }, axis("axis", true)),
    ),
    r.transport === "nym" && h("p", { class: "lead" }, "Sending a transaction takes longer: by default the proxy waits 400 to 2400 ms before each broadcast. That wait is not in these figures."),
    r.latencyMethod !== null && h("p", { class: "lead method" }, r.latencyMethod),
    table(r.latency, mixName),
  ]);
  return section;
}
