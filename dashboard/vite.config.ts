import { copyFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { defineConfig, type Plugin } from "vite";
import { isUnmaskedIp } from "./src/model.ts";
import { parsePayments } from "./src/payments-file.ts";

const root = import.meta.dirname;
const reportPath = process.env.REPORT ?? resolve(root, "../reports/routing-report.json");
const paymentsPath = process.env.PAYMENTS ?? resolve(root, "../reports/payments.json");
const apiTarget = process.env.API ?? "http://127.0.0.1:8545";

const CSP =
  "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; " +
  "img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'";

// Dev mode injects inline styles, so the policy is added to builds only.
function csp(): Plugin {
  return {
    name: "csp",
    apply: "build",
    transformIndexHtml: () => [
      { tag: "meta", attrs: { "http-equiv": "Content-Security-Policy", content: CSP }, injectTo: "head-prepend" },
    ],
  };
}

// The OFL asks for its text to travel with the font files.
function fontLicenses(outDir: string): Plugin {
  return {
    name: "font-licenses",
    apply: "build",
    closeBundle() {
      mkdirSync(resolve(outDir, "licenses"), { recursive: true });
      for (const font of ["overpass", "overpass-mono"]) {
        copyFileSync(resolve(root, "node_modules/@fontsource-variable", font, "LICENSE"), resolve(outDir, `licenses/${font}.txt`));
      }
    },
  };
}

function shipReport(outDir: string): Plugin {
  return {
    name: "ship-report",
    apply: "build",
    closeBundle() {
      if (!existsSync(reportPath)) {
        this.warn(`no report at ${reportPath}; the site will say that none was published`);
        return;
      }
      const report = JSON.parse(readFileSync(reportPath, "utf8"));
      if (isUnmaskedIp(report.source_ip?.clearnet_masked)) {
        throw new Error("source_ip.clearnet_masked holds a full address; mask it before publishing");
      }
      copyFileSync(reportPath, resolve(outDir, "routing-report.json"));
    },
  };
}

const sourceUrl = process.env.SOURCE_URL ?? "";
if (sourceUrl !== "" && !/^https:\/\/[\w.-]+\/[\w./-]+$/.test(sourceUrl)) throw new Error("SOURCE_URL must be an https repository address");

export default defineConfig(({ mode }) => {
  const site = mode === "site";
  const outDir = resolve(root, "dist", site ? "site" : "console");
  const proxy = { "/api": apiTarget, ...(process.env.API && site ? { "/routing-report.json": apiTarget } : {}) };
  return {
    root,
    base: "./",
    define: {
      __SITE__: JSON.stringify(site),
      __PAYMENTS__: JSON.stringify(site && existsSync(paymentsPath) ? parsePayments(JSON.parse(readFileSync(paymentsPath, "utf8"))) : null),
      __SOURCE_URL__: JSON.stringify(sourceUrl),
    },
    server: { host: "127.0.0.1", port: 5173, proxy },
    preview: { host: "127.0.0.1", port: 4173, proxy: site ? {} : proxy },
    build: { outDir, emptyOutDir: true, assetsInlineLimit: 0, target: "es2022", modulePreload: { polyfill: false } },
    plugins: [csp(), fontLicenses(outDir), ...(site ? [shipReport(outDir)] : [])],
  };
});
