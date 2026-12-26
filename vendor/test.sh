#!/usr/bin/env bash
# Runs the stream unit tests of the vendored nym-sdk in a temporary copy. The published
# crate has no dev-dependencies for its own tests, so they are added to the copy. The
# tests in paths.rs need a helper that was never published and are cut off.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp -r "$here/nym-sdk" "$tmp/nym-sdk"
cd "$tmp/nym-sdk"
printf '\n[workspace]\n' >> Cargo.toml
cargo add --quiet --dev tokio --features test-util
cargo add --quiet --dev nym-pemstore@4.0.0 nym-test-utils@4.0.0
sed -i '/^#\[cfg(test)\]/,$d' src/mixnet/paths.rs
cargo test -j3 --lib mixnet::stream
