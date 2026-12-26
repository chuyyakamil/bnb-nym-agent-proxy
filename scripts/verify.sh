#!/usr/bin/env bash
# Runs every check a reviewer would, from a fresh copy of the repository.
#   scripts/verify.sh
# Needs cargo with rustfmt and clippy, a C compiler and cmake, Foundry (forge, anvil), node 22.18 or later with npm,
# and python3. Downloads crates and npm packages. Environment: JOBS (cargo -j and forge threads, 3).
# CARGO_TARGET_DIR is honoured.
# Runs all steps even if one fails. Exit code 0 means every step passed.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
JOBS=${JOBS:-3}
LOGS=reports/raw/verify
mkdir -p "$LOGS"

missing=""
for tool in cargo cc cmake forge anvil node npm python3; do
    command -v "$tool" >/dev/null || missing="$missing $tool"
done
if [ -n "$missing" ]; then
    echo "missing tools:$missing" >&2
    exit 1
fi

failed=0
step() { # name command...
    local name=$1 start=$SECONDS
    shift
    local log="$LOGS/${name// /-}.log"
    if "$@" >"$log" 2>&1; then
        printf 'ok    %-28s %4s s\n' "$name" $((SECONDS - start))
    else
        printf 'FAIL  %-28s %4s s  %s\n' "$name" $((SECONDS - start)) "$log"
        tail -15 "$log" | sed 's/^/      /'
        failed=$((failed + 1))
    fi
}

payment_test() {
    cargo test --locked -j "$JOBS" -p nym-bsc-agent --test anvil_e2e -- --ignored | tee /dev/stderr | grep ' 1 passed'
}
dashboard() (
    cd dashboard && npm ci --no-audit --no-fund && npm test && npm run build
)
report() {
    [ -f reports/routing-report.json ] || { echo "no reports/routing-report.json, make one with bench/run.sh"; return 1; }
    python3 bench/render.py --check &&
        python3 -I - <<'PY'
import json, sys
r = json.load(open("reports/routing-report.json"))
problems = [f"check failed: {c['name']}" for c in r["bypass_checks"] if not c["passed"]]
if r["transport"] != "nym" or not r.get("live_mixnet"):
    problems.append("not a live mixnet run")
if not r["bypass_checks"]:
    problems.append("no bypass checks")
if not (r["source_ip"] or {}).get("differ"):
    problems.append("no source address comparison")
if sum(l["mixnet_ms"]["p50"] is not None and l["clearnet_ms"]["p50"] is not None for l in r["latency"]) < 3:
    problems.append("fewer than three flows with latency on both routes")
if r["method"]["samples_per_flow"] < 30:
    problems.append("interim report, fewer than 30 samples per flow")
if any(f["route"] == "clearnet" and not f["exception_reason"] for f in r["flows"]):
    problems.append("clearnet flow without a reason")
sys.exit("\n".join(problems) or 0)
PY
}

step "rust format" cargo fmt --all --check
step "clippy" cargo clippy --locked -j "$JOBS" --workspace --all-targets -- -D warnings
step "rust tests" cargo test --locked -j "$JOBS" --workspace
step "vault payment on anvil" payment_test
step "contract tests" forge test --root contracts --threads "$JOBS"
step "dashboard" dashboard
step "scan sources" python3 -I scripts/scan.py
step "scan built dashboard" python3 -I scripts/scan.py dashboard/dist/console dashboard/dist/site
step "routing report" report

if [ "$failed" -gt 0 ]; then
    echo "$failed step(s) failed"
    exit 1
fi
echo "all steps passed"
