import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { MARKER } from "../mock/data.mjs";

let bad = 0;
for (const target of ["console", "site"]) {
  const dir = join(import.meta.dirname, "../dist", target);
  const files = readdirSync(dir, { recursive: true }).map(String).filter((f) => statSync(join(dir, f)).isFile());
  for (const f of files) {
    const body = readFileSync(join(dir, f));
    console.log(`${target}/${f}  ${body.length} B, ${gzipSync(body).length} B gzip`);
    if (!/\.(js|css|html|json)$/.test(f)) continue;
    const text = body.toString();
    const remote = [...text.matchAll(/(?:src|href)="(?:https?:)?\/\/[^"]+|url\(["']?(?:https?:)?\/\/[^)]+|@import[^;]*\/\/[^;]+/g)].map((m) => m[0]);
    for (const problem of [text.includes(MARKER) && "contains mock data", remote.length > 0 && `loads ${remote}`]) {
      if (problem) {
        console.error(`FAIL ${target}/${f}: ${problem}`);
        bad++;
      }
    }
  }
}
if (!existsSync(join(import.meta.dirname, "../dist/site/routing-report.json"))) console.log("site: no routing-report.json shipped");
process.exit(bad ? 1 : 0);
