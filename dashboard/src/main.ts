import { getJson, NotFound, onSampleData } from "./api.ts";
import { connectionState, SERVE } from "./connection.ts";
import { command, h } from "./dom.ts";
import { liveFlows } from "./live.ts";
import { parseReport, verdict, type Report } from "./model.ts";
import { agentSection, paymentsSection } from "./payments.ts";
import { answers, origin, reportSections } from "./report.ts";

const app = document.getElementById("app")!;

const REPORT_FILE = __SITE__ ? "routing-report.json" : "api/report";

// The mock can serve a real report next to invented live rows, so the notice names what is invented.
onSampleData((path) => {
  const whole = path === REPORT_FILE;
  let bar = document.querySelector<HTMLElement>(".sample");
  if (bar?.dataset.whole === "true" || (bar && !whole)) return;
  document.title = "Sample data - NymBSC";
  bar?.remove();
  bar = h(
    "p",
    { class: "sample", role: "note", "data-whole": String(whole) },
    h("strong", null, "Sample data."),
    whole ? " Every value here is invented by the mock server. Nothing was measured." : " The connection state and the live requests are invented by the mock server.",
  );
  document.body.prepend(bar);
});

async function loadReport(): Promise<Report | "missing" | "failed"> {
  try {
    return parseReport(await getJson(REPORT_FILE));
  } catch (e) {
    return e instanceof NotFound ? "missing" : "failed";
  }
}

function brand(): HTMLElement {
  return h(
    "header",
    { class: "top" },
    h("a", { class: "brand", href: "#top" }, "NymBSC"),
    h("p", null, "A local proxy that sends BNB Chain traffic through the Nym mixnet, or not at all."),
    __SOURCE_URL__ !== "" && h("a", { href: __SOURCE_URL__ }, "Source code"),
  );
}

function runIt(): HTMLElement {
  const step = (text: string, code: string) => h("li", null, h("p", null, text), command(code));
  const built = __SOURCE_URL__ !== "";
  const bin = (args: string) => (built ? `./target/release/${args}` : args);
  return h(
    "section",
    { id: "run" },
    h("h2", null, "Run it on your machine"),
    h(
      "ol",
      { class: "steps" },
      built &&
        step(
          "Get the source and build it. This needs Rust, a C compiler, cmake and Node 22.18 or later.",
          `git clone ${__SOURCE_URL__} nym-bsc-proxy\ncd nym-bsc-proxy\n(cd dashboard && npm ci && npm run build)\ncargo build --release`,
        ),
      step("Start the proxy. It listens on this machine only.", bin(SERVE)),
      step("Set the RPC URL in your wallet or app.", "http://127.0.0.1:8545/rpc/bsc"),
      step("Or give an AI agent the same route over MCP.", bin("nym-bsc-proxy mcp --config nym-bsc.example.yaml")),
    ),
    h("p", { class: "limits" }, "The proxy hides your IP address from RPC providers and APIs. It does not hide your wallet address, balances or transactions, which stay public onchain."),
  );
}

function site(r: Report | "missing" | "failed"): HTMLElement[] {
  if (typeof r === "string") {
    const text = r === "missing" ? "No routing report has been published yet" : "The routing report could not be read";
    const next = r === "missing" ? "Results appear here once a measured run is shipped with this site." : "Reload the page to try again.";
    return [h("div", { class: "hero" }, h("div", null, h("h1", null, text), h("p", { class: "origin" }, next))), runIt()];
  }
  return [
    h(
      "div",
      { class: "hero" },
      h(
        "div",
        null,
        h("h1", null, verdict(r)),
        h("p", { class: "origin" }, origin(r)),
        h("p", { class: "origin" }, "This page shows a saved report, not live traffic. ", h("a", { href: REPORT_FILE }, "Open the raw report")),
      ),
      answers(r, __PAYMENTS__ !== null),
    ),
    ...reportSections(r),
    agentSection(__PAYMENTS__ !== null),
    ...[paymentsSection(__PAYMENTS__)].filter((s) => s !== null),
    runIt(),
  ];
}

function savedReport(r: Report | "missing" | "failed"): HTMLElement[] {
  if (r === "missing") {
    return [
      h("section", null, h("h2", null, "No routing report yet"), h("p", { class: "none" }, "Measure this machine's routes from the source folder. This needs Linux and sudo:"), command("bench/run.sh")),
    ];
  }
  if (r === "failed") return [h("section", null, h("h2", null, "The routing report could not be loaded"), h("p", { class: "none" }, "Check that the proxy is running, then reload."))];
  return [
    h("div", { class: "hero saved" }, h("div", null, h("h2", null, verdict(r)), h("p", { class: "origin" }, `From the last routing report. ${origin(r)}`)), answers(r)),
    ...reportSections(r).map(folded),
  ];
}

// Phones start with the sections closed; the four answers above them carry the result.
function folded(section: HTMLElement): HTMLElement {
  const body = h("details", { class: "fold", open: !matchMedia("(max-width: 52rem)").matches }, h("summary", null, section.querySelector("h2")!));
  body.append(...section.childNodes);
  section.append(body);
  return section;
}

function reveal(): void {
  const target = location.hash.length > 1 ? document.getElementById(location.hash.slice(1)) : null;
  const fold = target?.querySelector<HTMLDetailsElement>(":scope > .fold");
  if (fold) fold.open = true;
  target?.scrollIntoView();
}

const main = h("main", { id: "top" });
app.append(brand(), main);

if (__SITE__) {
  main.append(...site(await loadReport()));
} else {
  const report = h("div", { class: "report" });
  main.append(connectionState(), liveFlows(), report);
  report.append(...savedReport(await loadReport()));
}

// The sections did not exist when the browser first looked for the fragment.
reveal();
addEventListener("hashchange", reveal);
// Following a link to the current fragment fires no hashchange.
main.addEventListener("click", (e) => {
  const link = e.target instanceof Element ? e.target.closest("a") : null;
  if (link?.hash && link.hash === location.hash) reveal();
});
