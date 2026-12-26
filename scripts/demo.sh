#!/usr/bin/env bash
# One-command demo.
#   scripts/demo.sh offline        local chain and simulated transport, no mixnet
#   scripts/demo.sh live [--hold]  read-only calls to public BNB networks over the Nym mixnet
# --hold keeps the proxy and its dashboard up until Enter.
# Environment: PORT (8545), BIN (use this proxy binary, do not build one), JOBS (cargo -j), READY_S (180),
# CARGO_TARGET_DIR.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT=$PWD
PORT=${PORT:-8545}
BIN=${BIN:-}
JOBS=${JOBS:-3}
READY_S=${READY_S:-180}
ANVIL_PORT=18611 # fixed in tests/anvil_e2e.rs
CHILD=""
STOP=TERM
TMP=""
LOG=""

say() { printf '\n== %s\n' "$*"; }
die() {
    printf '\nDEMO FAILED: %s\n' "$*" >&2
    exit 1
}
need() {
    for tool in "$@"; do
        command -v "$tool" >/dev/null || die "$tool is not on PATH"
    done
}
port_free() {
    if (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; then
        die "port $1 is in use"
    fi
}

# The process groups to stop. Step 5 runs in a session of its own, below a sudo that only root can signal.
groups() {
    echo "$CHILD"
    [ -z "$TMP" ] || cat "$TMP/inner.pgid" 2>/dev/null || true
}
signal_groups() {
    local group found=1
    for group in $(groups); do
        kill "-$1" -- "-$group" 2>/dev/null && found=0
    done
    return "$found"
}
stop_child() {
    [ -n "$CHILD" ] || return 0
    for _ in $(seq 50); do
        # Repeated, because the group may not exist yet.
        signal_groups "$STOP" || [ -d "/proc/$CHILD" ] || break
        sleep 0.1
    done
    signal_groups KILL || true
    wait "$CHILD" 2>/dev/null || true
    [ -z "$TMP" ] || rm -f -- "$TMP/inner.pgid"
    CHILD=""
}
cleanup() {
    local status=$?
    trap - EXIT
    # A second Ctrl-C must not cut this short.
    trap '' INT TERM HUP
    stop_child
    [ -z "$TMP" ] || rm -rf -- "$TMP"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

# Runs a command in its own process group. Bash runs a trap during "wait", but not during a foreground command.
run() {
    setsid "$@" &
    CHILD=$!
    local status=0
    wait "$CHILD" || status=$?
    stop_child
    return "$status"
}
run_logged() { # output file, command
    local out=$1
    shift
    run "$@" >"$out" 2>&1
}

# Prints the lines that match, or fails: a filtered test run passes with zero tests.
show() {
    grep -E -- "$2" "$1" | sed 's/^/   /' || die "expected output is missing: $2"
}

rpc() { # network method params
    curl -sS --max-time 100 -H 'content-type: application/json' \
        -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":$3}" \
        "http://127.0.0.1:$PORT/rpc/$1"
}
field() { # reads JSON on stdin; prints one top-level field, fails if absent or null
    python3 -I -c '
import json, sys
try:
    v = json.load(sys.stdin).get(sys.argv[1])
except (ValueError, AttributeError):
    v = None
if v is None:
    sys.exit(1)
print(str(v).lower() if isinstance(v, bool) else v)' "$1"
}
status_field() { curl -s --max-time 5 "http://127.0.0.1:$PORT/api/status" | field "$1"; }

build() {
    TMP=$(mktemp -d)
    export TMPDIR="$TMP" # tests that are killed leave their temp files here
    if [ -z "$BIN" ]; then
        need cargo
        run cargo build --locked --release -j "$JOBS" -p nym-bsc-cli
        BIN=${CARGO_TARGET_DIR:-target}/release/nym-bsc-proxy
    fi
    # A copy, so that another build in the same target directory cannot replace it during the demo.
    cp -- "$BIN" "$TMP/nym-bsc-proxy" || die "no proxy binary at $BIN"
    BIN=$TMP/nym-bsc-proxy
}

start_proxy() { # config log
    port_free "$PORT"
    if [ -n "${DEMO_TMP:-}" ]; then
        "$BIN" serve --config "$1" >"$2" 2>&1 &
    else
        STOP=INT # a clean shutdown of the tunnel
        setsid "$BIN" serve --config "$1" >"$2" 2>&1 &
    fi
    CHILD=$!
    for _ in $(seq 100); do
        status_field transport >/dev/null && return 0
        kill -0 "$CHILD" 2>/dev/null || break
        sleep 0.2
    done
    tail -5 "$2" >&2
    die "the proxy did not start"
}

config() { # output file, directory for the audit log
    sed -e "s|^listen_addr:.*|listen_addr: \"127.0.0.1:$PORT\"|" \
        -e "s|^audit_db_path:.*|audit_db_path: \"$2/audit.db\"|" nym-bsc.example.yaml >"$1"
    grep -q '^transport_mode: "nym"' "$1" || die "the example config does not use the nym transport"
}

offline() {
    need cargo anvil forge python3 curl
    port_free "$ANVIL_PORT"
    build
    echo "OFFLINE DEMO. Local anvil chain and simulated transport. No mixnet, no public network, no real funds."

    say "1. An agent pays through AgentSpendVault (local chain, MCP tools)"
    run_logged "$TMP/pay" cargo test --locked -j "$JOBS" -p nym-bsc-agent --test anvil_e2e -- --ignored --nocapture ||
        { tail -40 "$TMP/pay" >&2; die "the payment test failed"; }
    show "$TMP/pay" '^payment receipt: .*"success"' >/dev/null
    grep '^payment receipt: ' "$TMP/pay" | sed 's/^payment receipt: //' | python3 -I -c '
import json, sys
r = json.load(sys.stdin)
for k in ("status", "network", "block_number", "gas_used", "tx_hash"):
    print("  ", k, r[k])'

    say "2. The same bill again is refused by the gateway, then by the contract"
    show "$TMP/pay" '^refused by (prepare|send)_payment: .*already_paid'
    show "$TMP/pay" '^direct pay for invoice 7: status "0x0"'
    echo "   (status 0x0 means the transaction reverted. It was sent past the gateway.)"

    say "3. Payments over a limit are refused by the gateway, then by the contract"
    show "$TMP/pay" '^refused: .*over_daily_limit'
    show "$TMP/pay" '^refused: .*per-payment limit'
    run_logged "$TMP/vault" forge test --root contracts --threads "$JOBS" --match-test 'test_pay_(perTx|daily)Limit' ||
        { tail -40 "$TMP/vault" >&2; die "the vault limit tests failed"; }
    show "$TMP/vault" 'PASS.*test_pay_perTxLimit'
    show "$TMP/vault" 'PASS.*test_pay_dailyLimit'

    say "4. Tunnel down, simulated transport: a read, a broadcast and a log query all fail and nothing is sent"
    run_logged "$TMP/down" cargo test --locked -j "$JOBS" -p nym-bsc-core --test proxy tunnel_down_fails_and_sends_nothing ||
        { tail -40 "$TMP/down" >&2; die "the tunnel-down test failed"; }
    show "$TMP/down" '^test tunnel_down_fails_and_sends_nothing \.\.\. ok'

    say "5. Tunnel down, real binary with the Nym transport and no network"
    local self="$ROOT/scripts/demo.sh"
    if unshare -rn true 2>/dev/null; then
        run_logged "$TMP/ns" unshare -rn env PORT="$PORT" BIN="$BIN" DEMO_TMP="$TMP" setsid -w bash "$self" _no_network ||
            { cat "$TMP/ns" >&2; die "the proxy did not block requests"; }
    elif command -v setpriv >/dev/null && sudo -n true 2>/dev/null; then
        # Ubuntu 24.04 blocks unprivileged namespaces.
        run_logged "$TMP/ns" sudo -n unshare -n sh -c 'ip link set lo up && exec setpriv --reuid="$1" --regid="$2" --clear-groups env PATH="$3" PORT="$4" BIN="$5" DEMO_TMP="$6" setsid -w bash "$7" _no_network' \
            sh "$(id -u)" "$(id -g)" "$PATH" "$PORT" "$BIN" "$TMP" "$self" ||
            { cat "$TMP/ns" >&2; die "the proxy did not block requests"; }
    else
        echo "   SKIPPED: needs unprivileged user namespaces or passwordless sudo"
        say "Offline demo done, step 5 skipped"
        return
    fi
    sed 's/^/   /' "$TMP/ns"
    say "Offline demo passed"
}

# Runs inside a network namespace that has only loopback. The outer script stops this group and removes the files.
no_network() {
    trap - EXIT INT TERM HUP
    TMP=${DEMO_TMP:?this mode is started by the offline demo}
    echo $$ >"$TMP/inner.pgid"
    [ "$(id -u)" != 0 ] || ip link set lo up
    config "$TMP/config.yaml" "$TMP"
    start_proxy "$TMP/config.yaml" "$TMP/proxy.log"
    echo "transport $(status_field transport), ready $(status_field ready)"
    [ "$(status_field transport)" = nym ] && [ "$(status_field ready)" = false ] || die "expected nym, not ready"
    for method in eth_blockNumber eth_chainId; do
        reply=$(rpc bsc-testnet "$method" '[]' | field error) || die "$method did not return an error"
        echo "$method -> ${reply:0:150}"
    done
    http=$(curl -s -o /dev/null -w '%{http_code}' --max-time 100 -H 'content-type: application/json' \
        -d '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' "http://127.0.0.1:$PORT/rpc/bsc-testnet")
    echo "HTTP status $http"
    [ "$http" = 503 ] || die "expected HTTP 503"
}

wait_ready() { # proxy log
    local start=$SECONDS
    until [ "$(status_field ready || true)" = true ]; do
        kill -0 "$CHILD" 2>/dev/null || { tail -5 "$1"; die "the proxy exited"; }
        [ $((SECONDS - start)) -lt "$READY_S" ] || { tail -5 "$1"; die "no tunnel after $READY_S s"; }
        sleep 1
    done
}

# Three tries, each on a ready tunnel, and every failed one is printed.
ask() { # network method params [expected]
    local reply value try
    for try in 1 2 3; do
        wait_ready "$LOG"
        rpc "$1" "$2" "$3" >"$TMP/reply" &
        wait $! || true
        reply=$(<"$TMP/reply")
        if value=$(field result <<<"$reply"); then
            [ -z "${4:-}" ] || [ "$value" = "$4" ] || die "$1 $2 returned $value, expected $4"
            printf '   %-12s %-16s %s (try %s)\n' "$1" "$2" "$value" "$try"
            return 0
        fi
        printf '   %-12s %-16s try %s failed: %s\n' "$1" "$2" "$try" "${reply:-no reply}"
    done
    die "$1 $2 failed 3 times"
}

live() {
    need python3 curl sha256sum
    build
    local dir
    dir="reports/raw/demo-live-$(date -u +%Y%m%dT%H%M%SZ)"
    mkdir -p "$dir"
    # Not a pipe to tee: the traps must stay in this shell.
    exec > >(tee "$dir/demo.log") 2>&1
    echo "LIVE DEMO. Nym mixnet, public BNB networks, read-only calls. Log: $dir/demo.log"
    echo "binary sha256 $(sha256sum "$BIN" | cut -d' ' -f1)"
    config "$dir/config.yaml" "$dir"
    LOG="$dir/proxy.log"
    start_proxy "$dir/config.yaml" "$LOG"
    [ "$(status_field transport)" = nym ] || die "transport is not nym"

    say "Waiting up to $READY_S s for the tunnel"
    local start=$SECONDS
    wait_ready "$LOG"
    echo "   ready after $((SECONDS - start)) s"

    say "Reads through the proxy"
    ask bsc-testnet eth_chainId '[]' 0x61
    ask bsc-testnet eth_blockNumber '[]'
    ask newl1 eth_chainId '[]' 0x451
    ask newl1 eth_blockNumber '[]'

    say "Every request in the proxy's audit log"
    curl -sS --max-time 10 "http://127.0.0.1:$PORT/api/flows" >"$dir/flows.json"
    python3 -I - "$dir/flows.json" <<'PY' || die "the audit log has an unexpected route"
import collections, json, sys
rows = json.load(open(sys.argv[1]))
count = collections.Counter((r["route"], r["flow"], r["host"], r["status"]) for r in rows)
for (route, flow, host, status), n in sorted(count.items(), key=str):
    print(f"   {route:9} {flow:14} {host:38} HTTP {status or 'none'}  x{n}")
routes = {r["route"] for r in rows}
sys.exit(not ("mixnet" in routes and routes <= {"mixnet", "blocked"}))
PY
    if [ "${1:-}" = --hold ]; then
        say "Dashboard: http://127.0.0.1:$PORT/  Press Enter to stop"
        read -r _ || true
    fi
    say "Live demo passed. Log: $dir/demo.log"
}

case "${1:-}" in
offline) offline ;;
live) live "${2:-}" ;;
_no_network) no_network ;;
*)
    sed -n '2,7p' "$0" | sed 's/^# //'
    exit 2
    ;;
esac
