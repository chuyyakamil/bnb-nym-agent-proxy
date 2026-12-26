# Judge guide

An AI agent pays on BNB Chain from a budget that a contract enforces. Its RPC traffic leaves through the Nym mixnet, or
the request fails.

## Three commands

| Command | Shows | Needs |
|---|---|---|
| `scripts/demo.sh offline` | Agent payment, duplicate and over-limit payments refused, requests blocked with the tunnel down. Local chain, simulated transport, plus the real binary with no network | cargo, Foundry, python3, curl |
| `scripts/demo.sh live` | BSC testnet and New L1 reads over the mixnet, then the audit log of every request. The log is saved in `reports/raw` | cargo, python3, curl, network |
| `scripts/verify.sh` | Format, clippy, Rust and contract tests, dashboard build, data scan, routing report checks | the above, a C compiler, cmake, node 22.18 with npm |

The first build compiles the Nym client and takes several minutes. Add `--hold` to the live demo to open the dashboard.

## Routing report

`docs/ROUTING_REPORT.md` is generated from `reports/routing-report.json`. `bench/run.sh` repeats the run (Linux, needs
sudo for a network namespace, see `bench/README.md`).

| Requirement | Where |
|---|---|
| Each outbound flow, clearnet exceptions explained | Report section 1. Clearnet rows come from a packet capture, mixnet rows from the audit log |
| Source address with and without the mixnet | Report section 2 |
| Check that detects or prevents a bypass | Report section 3. A stand-in with planted DNS, RPC and IPv6 leaks is the control. In code: `crates/nym-bsc-core/tests/no_bypass.rs` |
| Latency of at least three real flows | Report section 4, with sample counts and failures |

## Judging weights

| Weight | Evidence |
|---|---|
| Network-flow coverage, 30% | Report section 1; `crates/nym-bsc-core/src/guard.rs`, which every request passes; `docs/THREAT_MODEL.md` for what each party still sees |
| Routing report, 25% | Table above |
| End-to-end on BNB Chain, 25% | [TESTNET_PAYMENT.md](TESTNET_PAYMENT.md): vault deployed and one agent payment made on BSC testnet through Nym, with explorer links; `scripts/demo.sh live` for reads on public networks; `crates/nym-bsc-agent/tests/anvil_e2e.rs` for payments, on a local chain; `crates/nym-bsc-agent/tests/payments.rs` for timeouts, restarts and stuck payments, against a fake node |
| BNB stack, 20% | BSC, opBNB and New L1 in `nym-bsc.example.yaml`, checked by `nym-bsc-proxy check`; `contracts/src/AgentSpendVault.sol`; MCP tools in `crates/nym-bsc-agent/src/tools.rs` |

## Known limits

- One payment has been made on a public network, BSC testnet, to our own second address. The other payment tests run on a
  local anvil chain or against a fake node. Nothing has been sent on mainnet.
- Mixnet sessions sometimes stop answering. Reads are retried, and a session that fails a health check is replaced. A
  request can still fail. The report counts failures.
- The build uses `vendor/nym-sdk`: release 4.0.0 plus Nym's own fix for a tunnel stall (nymtech/nym #7400, #7416), which
  is not in a release yet. `vendor/check.sh` compares it with the published crate and the patch.
- The Nym client reaches its directory and entry gateway over clearnet. That is how the tunnel is built.
- The proxy covers traffic sent to it. An app or model client that is not pointed at it uses the network directly.
- The mixnet hides the IP address from the RPC host. Addresses, amounts and request contents stay visible to that host.
- A payment that does not confirm blocks new payments on that chain until its outcome is known. The owner can reprice or
  release it with `nym-bsc-proxy payment`; the agent has no tool for that.
- The RPC host can return false data, so it can delay a payment or misreport its outcome. The proxy does not verify chain
  state. The vault's limits do not depend on the host.
- The simulated transport is for tests and the offline demo. Its timings say nothing about the mixnet.
