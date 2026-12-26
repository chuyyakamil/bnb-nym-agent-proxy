# Routing evidence

    cargo build --release -p nym-bsc-cli
    bench/run.sh

Writes `reports/routing-report.json`, then `docs/ROUTING_REPORT.md` from it. Raw captures stay in `reports/raw`, which is
gitignored because they contain this machine's address. Exit code is 0 only if every check passed.

Needs Linux with passwordless sudo, python3, tcpdump, nftables, iproute2, util-linux and `pasta` (package `passt`, or set
`PASTA=/path/to/pasta`). The proxy runs in its own network namespace; the host's firewall and routes are not changed.

    bench/run.sh standin --only selftest      # negative control only, no proxy needed
    bench/run.sh target/release/nym-bsc-proxy --only killed
    python3 bench/render.py --check           # report text matches the JSON
    python3 -m unittest discover -s bench/leakcheck -t bench   # cleanup safety and audit counts, no root

With a custom `CARGO_TARGET_DIR`, pass the binary's path as the first argument. The report records its sha256.

The negative control runs a stand-in that does one direct DNS lookup, one direct RPC call and one IPv6 connect. The run
fails if the capture does not report all three.
