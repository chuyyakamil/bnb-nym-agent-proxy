#!/bin/sh
# One command: capture, bypass checks, latency, report.
#   bench/run.sh [path/to/nym-bsc-proxy] [run.py options]
# Needs Linux, passwordless sudo, python3, tcpdump, nft, iproute2, util-linux and pasta (package passt).
cd "$(dirname "$0")/.." || exit 1
bin=target/release/nym-bsc-proxy
case "${1:-}" in "" | -*) ;; *) bin=$1; shift ;; esac
if [ "$bin" != standin ] && [ ! -x "$bin" ]; then
    echo "no proxy binary at $bin, build it with: cargo build --release -p nym-bsc-cli" >&2
    exit 1
fi
python3 bench/run.py --binary "$bin" "$@" &
pid=$!
trap 'kill $pid 2>/dev/null; wait $pid; exit 143' INT TERM HUP
wait $pid
status=$?
if [ -f reports/routing-report.json ] && [ "$bin" != standin ]; then
    command -v cargo >/dev/null && { python3 bench/shape.py || status=1; }
    python3 bench/render.py || status=1
fi
exit $status
