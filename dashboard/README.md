# Dashboard

One codebase, two builds:

- `dist/console`: live view for a running proxy. Serve it from the same origin as the API, or use `npm run preview`,
  which forwards `/api` to 127.0.0.1:8545 (override with `API=`).
- `dist/site`: static public page. The build copies in `../reports/routing-report.json` (override with `REPORT=`) and
  fails if the clearnet address in it is not masked. `SOURCE_URL=https://...` adds a source code link and the build step.

```
npm ci
npm test
npm run build
```

If `../reports/payments.json` exists (override with `PAYMENTS=`), the site build adds a payments section. The first
transaction is shown as the agent payment, the rest as setup. The amount and recipient text is fixed in `src/payments.ts`.
A malformed file stops the build. Format:

```
{"chain_id": 97, "vault": "0x...", "transactions": [{"hash": "0x...", "note": "Agent payment"}]}
```

UI work without a proxy:

```
npm run mock -- --scenario live
API=http://127.0.0.1:8546 npm run dev
API=http://127.0.0.1:8546 npm run dev:site
```

Scenarios: live, down, connecting, simulated, nulls, sameip, noreport, hostile. The mock sends an `x-nymbsc-sample` header, and the
page shows a sample data bar when it sees it. `--report FILE` serves a real report next to the invented live rows.
