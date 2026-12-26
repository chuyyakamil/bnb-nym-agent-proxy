#!/usr/bin/env bash
# Same probe on stock nym-sdk 4.0.0 and on the copy in vendor/, both arms at the same time.
# Live mixnet, read-only requests, exits chosen by the SDK.
# Usage: bench/sdk-ordering/run.sh NAME [rounds] [processes per arm and round]
# Logs go to bench/sdk-ordering/raw/NAME, which must not exist yet.
set -euo pipefail
name=${1:?run name}
rounds=${2:-4}
width=${3:-3}
# e eth_chainId on BSC testnet, h GET, g GET, p POST
letters=ehgpeehgpe
root=$(cd "$(dirname "$0")/../.." && pwd)
out=$root/bench/sdk-ordering/raw/$name
work=${WORK_DIR:-$root/target/sdk-ordering}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target}
build() { # directory, name
    (cd "$1" && cargo build --release -j3 -p nym-bsc-core \
        --features clearnet-baseline --example live_probe)
    cp "$CARGO_TARGET_DIR/release/examples/live_probe" "$work/$2"
}
mkdir -p "$work" "$root/bench/sdk-ordering/raw"
mkdir "$out"
tree=$(mktemp -d "$work/tree.XXXXXX")
cp -r "$root/Cargo.toml" "$root/Cargo.lock" "$root/nym-bsc.example.yaml" "$root/crates" "$tree/"
sed -i '/^# Remove together with vendor/,$d' "$tree/Cargo.toml"
build "$tree" stock
build "$root" backport
(cd "$work" && sha256sum stock backport) > "$out/sha256.txt"
for r in $(seq "$rounds"); do
    for i in $(seq "$width"); do
        for arm in stock backport; do
            timeout 1500 "$work/$arm" seq "$letters" \
                > "$out/$arm-$r-$i.log" 2> "$work/$name-$arm-$r-$i.err" &
        done
    done
    wait
done
python3 "$root/bench/sdk-ordering/summary.py" "$out"
