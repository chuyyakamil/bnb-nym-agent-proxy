// node mock/server.mjs [--port 8546] [--report ../reports/routing-report.json] [--scenario live|down|connecting|simulated|nulls|sameip|noreport|hostile] [--static dist/console]
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, normalize } from "node:path";
import { parseArgs } from "node:util";
import { liveFlow, reconnecting, scenarioReport, status, STEP } from "./data.mjs";

const { values: opt } = parseArgs({
  options: {
    port: { type: "string", default: "8546" },
    scenario: { type: "string", default: "live" },
    static: { type: "string" },
    report: { type: "string" },
  },
});

const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".svg": "image/svg+xml", ".json": "application/json" };
const FIRST = 84;
const start = Date.now();
const newest = () => FIRST + Math.floor((Date.now() - start) / STEP);
const flowAt = (id) => liveFlow(id, start + (id - FIRST) * STEP, opt.scenario);

createServer(async (req, res) => {
  const path = new URL(req.url, "http://localhost").pathname;
  const json = (code, body) => {
    res.writeHead(code, { "content-type": "application/json", "x-nymbsc-sample": "1" });
    res.end(JSON.stringify(body));
  };
  const state = ["down", "connecting"].includes(opt.scenario) ? opt.scenario : reconnecting(newest()) ? "connecting" : "ready";
  if (path === "/api/status") return json(200, { ...status, ready: state === "ready", state,
    reason: opt.scenario === "down" ? "free bandwidth claim refused by the gateway" : null,
    warnings: opt.scenario === "down" ? ["network opbnb: opbnb-mainnet-rpc.bnbchain.org is in more than one of the read, log and broadcast pools"] : [],
    transport: opt.scenario === "simulated" ? "simulated" : "nym" });
  if (path === "/api/flows") return json(200, Array.from({ length: 40 }, (_, i) => flowAt(newest() - i)));
  if (opt.report && (path === "/api/report" || path === "/routing-report.json")) {
    res.writeHead(200, { "content-type": "application/json" });
    return res.end(await readFile(opt.report));
  }
  if (path === "/api/report" || path === "/routing-report.json") {
    return opt.scenario === "noreport" ? json(404, { error: "no report" }) : json(200, scenarioReport(opt.scenario));
  }
  if (path === "/api/events") {
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
    let last = newest();
    res.write(": open\n\n");
    const timer = setInterval(() => {
      while (last < newest()) res.write(`data: ${JSON.stringify(flowAt(++last))}\n\n`);
    }, 250);
    return req.on("close", () => clearInterval(timer));
  }
  if (opt.static) {
    const file = normalize(path === "/" ? "/index.html" : path);
    try {
      const body = await readFile(join(opt.static, file));
      res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
      return res.end(body);
    } catch {}
  }
  res.writeHead(404).end();
}).listen(Number(opt.port), "127.0.0.1", () => console.log(`mock (${opt.scenario}) on http://127.0.0.1:${opt.port}`));
