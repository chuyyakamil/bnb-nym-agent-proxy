# nym-bsc-proxy

An AI agent can pay on BNB Chain from a budget that a contract enforces, and its RPC traffic leaves through the Nym mixnet.

The agent talks to a local MCP server. It can read chain state and ask for payments. Payments come out of an
`AgentSpendVault` contract that caps each payment, caps each day, pays only recipients the owner has allowed, and pays
each invoice reference once. If the agent's key or prompt is compromised, those caps still hold.

Wallets and apps can use the same process as a normal JSON-RPC endpoint on 127.0.0.1. When the mixnet tunnel is down,
requests fail. There is no direct route to fall back to.

## Quick start

Needs a Rust toolchain (built with 1.101), a C compiler and cmake. Node 22.18 or later builds the local web page; without
that step the page at `/` is empty and the proxy still works. The first Rust build compiles the Nym client and takes
several minutes.

    (cd dashboard && npm ci && npm run build)
    cargo build --release
    cp nym-bsc.example.yaml nym-bsc.yaml
    ./target/release/nym-bsc-proxy check --config nym-bsc.yaml

`check` waits for the tunnel, looks up the exit address, and compares the chain id of every configured host with the
config. It exits 1 if anything is wrong.

    ./target/release/nym-bsc-proxy serve --config nym-bsc.yaml

Then point a wallet or app at `http://127.0.0.1:8545/rpc/bsc-testnet`. The other network names are in the config file:
`bsc`, `opbnb`, `opbnb-testnet` and `newl1`.

To see it work first, run `scripts/demo.sh offline` or `scripts/demo.sh live`. The [judge guide](docs/JUDGE_GUIDE.md)
maps each hackathon requirement to the file or command that shows it.

`nym-bsc-proxy report` prints the routing report named by `report_path`.

## Connect an MCP client

Claude Code:

    claude mcp add nym-bsc -- /path/to/nym-bsc-proxy mcp --config /path/to/nym-bsc.yaml

Cursor (`.cursor/mcp.json`) and other clients that take a JSON config:

    {
      "mcpServers": {
        "nym-bsc": {
          "command": "/path/to/nym-bsc-proxy",
          "args": ["mcp", "--config", "/path/to/nym-bsc.yaml"]
        }
      }
    }

The client chooses the working directory, so use absolute paths inside the config file too. `mcp` opens its own tunnel
and does not need `serve`. Tool calls return an error until the tunnel is up.

| Tool | What it does |
|---|---|
| `get_balance`, `get_block`, `get_transaction_receipt` | Read chain state |
| `call_contract` | Read-only contract call |
| `get_logs` | Logs of one contract, at most 5000 blocks and 200 entries per call |
| `estimate_fee` | Gas and fee estimate |
| `privacy_status` | Transport, readiness, masked exit address, recent requests |
| `prepare_payment` | Takes a recipient, an amount and the bill's `reference`; checks them against the vault and returns a `payment_id`; signs nothing |
| `send_payment` | Signs and broadcasts that prepared payment; called again, reports its outcome |

The server uses the official Rust MCP SDK. It answers protocol version 2026-07-28 and clients that still use the older
`initialize` handshake.

## Turn on payments

Payments are off by default.

1. Deploy a vault, allow a recipient and fund it. See [contracts/README.md](contracts/README.md).
2. Put the agent's key in a file with mode 0600. Use a new key that holds only gas money. An environment variable works
   too (`key_env`).
3. Edit the config:

       agent:
         payments:
           enabled: true
           key_file: "/path/to/agent.key"
           vaults:
             97: "0xYourVault"

A chain without an entry in `vaults` cannot be paid on. Any chain that is not a known test chain also needs
`allow_mainnet: true`.

Keep your client's approval prompt on for `send_payment`. The contract limits what a misled agent can spend. It does not
stop it from spending inside those limits.

### Paying a bill once

`reference` is the bill's own invoice or order id. Its keccak256 hash goes onchain as the payment memo, and the vault
refuses a memo it has already paid. The same bill under a different reference counts as a different bill.

The gateway saves each signed payment to disk before it broadcasts it. If a node times out or answers with an error, the
payment counts as unknown, and new payments on that chain wait until its outcome is known. Calling `send_payment` again
with the same id checks the outcome and, if there is none, sends the same signed bytes.

The records are in `~/.local/state/nym-bsc-proxy` (change it with `agent.payments.state_dir`). They contain raw signed
transactions, so the directory must belong to you with mode 0700, and its files 0600. Otherwise payments stop with
`state_error`. A lock there stops a second gateway process from paying with the same key.

### When a payment does not confirm

These commands are for the owner. The agent has no tool for them. Close the MCP client first, because it holds the lock.

    nym-bsc-proxy payment show --config nym-bsc.yaml
    nym-bsc-proxy payment replace pay-3 --config nym-bsc.yaml
    nym-bsc-proxy payment release pay-3 --config nym-bsc.yaml

`show` lists each waiting payment with its nonce, the chain's nonce and what to do next. `replace` signs the same call,
reference and nonce again at a gas price at least 10% higher, up to `max_gas_price_gwei`; `--gas-price-wei` sets the
price. One nonce can be used once, so at most one version is mined. `release` gives up on a payment only after two looks,
`replaced_after_s` apart, find its nonce used, no receipt for any version and the reference unpaid. If the vault later
shows the reference as paid, the record changes to paid.

Settings under `agent.payments`, with their defaults:

| Setting | Default | Meaning |
|---|---|---|
| `max_gas_price_gwei` | 10 | Highest gas price the gateway signs |
| `min_gas_price_wei` | 50000000 on chain 56, 100000000 on 97, 1000000 elsewhere | Map of chain id to lowest gas price; a lower answer from a node is raised to it |
| `max_gas`, `min_gas` | 200000, 100000 | Bounds for the gas limit |
| `prepared_ttl_s` | 300 | How long a prepared payment can be sent |
| `replaced_after_s` | 120 | Time between the two looks, at least 30 |

## Limits

- Payments, balances and addresses are public onchain. The mixnet hides your IP address from the RPC host, not the
  transaction. [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) says who can see what.
- The RPC host can lie. The gateway keeps the gas price and gas limit inside the configured bounds, checks the chain id,
  and reports the transaction hash it computed itself. It does not verify chain state, so a lying host can still delay a
  payment or misreport its outcome. The vault's own checks do not depend on the host.
- The key's first nonce must come from two hosts that agree, if the network lists two different `read_rpcs` hosts. The
  example config lists two for BSC only. On BSC testnet and New L1 the official docs name a single operator, so one
  host's word is taken there.
- The tunnel counts as working if one of up to three `read_rpcs` hosts answers. With a single read host in the config, an
  outage of that host takes the proxy down.
- A payment signed with a nonce far ahead of the chain cannot be mined, repriced or released. To drop it, the vault owner
  calls `setAgent` with a new key and the config is pointed at that key. The vault then refuses the old transaction.
- Use the agent key for nothing else. If its nonce moves ahead of the gateway's record, payments stop with `nonce_ahead`.
  Check the vault's `Paid` events, then remove the key's `.json` file from the state directory to continue.
- The minimum gas prices are what public nodes asked for on 2026-12-26. If a chain raises its minimum, set
  `min_gas_price_wei`, or use `payment replace` on a payment that is already stuck.
- An idle MCP client that has made a payment keeps the lock on the agent key until it exits.
- The mixnet route can still fail or stall, and our samples are small. On 2026-12-26 the final build answered all 150
  latency samples of the routing report in one session. Six runs of `scripts/demo.sh live`, back to back, all passed, but 3 of
  the 9 session starts timed out and had to be repeated, so the tunnel took 8 to 39 s to be ready. Before the SDK fix in
  `vendor/` was added, three runs of `check` all failed and one of three live demo runs did.
- One payment has been made on a public network: BSC testnet, through the mixnet, to our own second address
  ([record](docs/TESTNET_PAYMENT.md)). All other payment tests ran on a local chain or a fake node.
- Payments are in the native coin only.
- The key file check needs Unix file permissions.

## Tests

    cargo test
    cargo test -p nym-bsc-agent --test anvil_e2e -- --ignored --nocapture

The second command needs `anvil` from Foundry. It starts a local chain, deploys the vault, pays through the MCP tools,
checks the receipt, and checks that the vault refuses a payment over a limit, to an unknown recipient, or with a used
reference. A local chain cannot be reached through the mixnet, so that test uses a loopback transport that exists only in
the test file. It shows that payments work. It says nothing about routing.

`scripts/verify.sh` runs everything: format, clippy, Rust and contract tests, the dashboard build and the routing report
checks. It also needs rustfmt, clippy, Foundry, Node and python3.

## Earlier work

Work on this repository started on 2026-12-26. Code by others: the libraries in `Cargo.lock` and
`dashboard/package-lock.json`, `vendor/nym-sdk` and `contracts/vendor/forge-std`.

## License

Apache-2.0, see [LICENSE](LICENSE). The Solidity files in `contracts/` are MIT, see [contracts/LICENSE](contracts/LICENSE).
`vendor/nym-sdk` is Nym's crate under Apache-2.0 with one upstream fix added; the patch is next to it.
