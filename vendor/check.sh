#!/usr/bin/env bash
# Fails unless vendor/nym-sdk is nym-sdk 4.0.0 from crates.io plus nym-sdk-gap-timeout.patch
# and the LICENSE file, which the published crate lacks.
# Usage: check.sh [path to nym-sdk-4.0.0.crate]   downloads it when no path is given
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sum=7f350cfa6c80d6cbd152b5100b04c3d409868669089ef18521c2c66738b01726
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
crate=${1:-$tmp/nym-sdk.crate}
if [ $# -eq 0 ]; then
    curl -fsSL -A nym-bsc -o "$crate" https://static.crates.io/crates/nym-sdk/nym-sdk-4.0.0.crate
fi
echo "$sum  $crate" | sha256sum --check --quiet
tar xzf "$crate" -C "$tmp"
patch --quiet -p1 -d "$tmp/nym-sdk-4.0.0" < "$here/nym-sdk-gap-timeout.patch"
diff -r --exclude=LICENSE "$tmp/nym-sdk-4.0.0" "$here/nym-sdk"
echo "vendor/nym-sdk matches 4.0.0 plus the patch"
