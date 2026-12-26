# AgentSpendVault

Holds native BNB for an AI agent whose key is online. If the key or the prompt is compromised, the
chain limits how much can leave and who can receive it. Every payment, balance and address is public:
the vault gives no onchain privacy.

## Rules

- Day: a fixed UTC calendar day (`block.timestamp / 1 days`), not a rolling 24 hours. Up to
  `2 * dailyLimit` can leave in a short span around midnight UTC. Unused budget does not carry over.
- `setLimits` applies at once and today's spend still counts. A new limit below what was spent leaves 0
  until midnight. A limit of 0 stops payments. Replacing the agent does not reset the spend.
- The owner is fixed at deployment and cannot be the agent. The zero address is rejected everywhere
  except in `setAgent`, where it revokes the agent. The vault cannot be its own agent, recipient or
  withdrawal target.
- A payment to a recipient that reverts fails with `TransferFailed` and uses no budget or reference. Set a gas limit
  on `pay`: an allowed recipient can burn the gas it is given.
- There is no reentrancy guard. Spend is recorded before the transfer, so nested calls share one budget.
- `memo` is a unique payment reference. Zero reverts with `InvalidMemo`, a second use with `MemoUsed`. A
  reference stays used across days, agent changes, limit changes and pause. A reverted payment does not
  use it up. `isMemoUsed` tells whether a reference was paid.
- The duplicate check is per reference. The same bill under a new reference is a new payment, bounded
  only by the limits, so derive the reference from the bill.
- Pause blocks `pay` only. The owner can always withdraw, outside the limits.
- `remainingToday` ignores pause and the vault balance.
- Native BNB only. ERC-20 tokens sent to the vault are lost.

The owner key can take everything and cannot be replaced, so use a hardware wallet or a multisig. Do not
allow the agent's own address as a recipient unless you accept losing the daily limit to a stolen key.

## Test

Foundry 1.11.0. forge-std v1.18.0 is copied into `vendor/`. From this directory:

    forge test
    forge coverage --no-match-coverage 'test|lib'
    forge test --gas-report
    slither . --filter-paths 'lib|test|script'

## Deploy to BSC testnet

Import the deployer key once, then deploy. The key stays in an encrypted keystore.

    cast wallet import nymbsc-deployer --interactive

    export VAULT_OWNER=0x...  VAULT_AGENT=0x...
    export PER_TX_LIMIT_WEI=10000000000000000  DAILY_LIMIT_WEI=50000000000000000
    forge script script/Deploy.s.sol --rpc-url https://bsc-testnet-dataseed.bnbchain.org \
      --account nymbsc-deployer --sender <deployer address> --legacy --broadcast

Keep `--legacy`. Without it forge 1.11.0 offered a gas price of 1 wei, while the node asks for 0.1 gwei.
The script refuses any chain id except 97 and 31337.

For a local chain, run `anvil --chain-id 97` and use the same command with
`--rpc-url http://127.0.0.1:8545`. The proxy uses the same default port, so give anvil another `--port`
if both run.

Then, as the owner, allow a recipient and fund the vault:

    cast send <vault> 'setRecipient(address,bool)' <recipient> true --rpc-url <url> --account <owner> --legacy
    cast send <vault> --value 0.1ether --rpc-url <url> --account <owner> --legacy

These commands use a public RPC directly, so that RPC sees your IP address.

## Gas

Measured on anvil, 2026-12-26. Cost uses the testnet gas price read that day, 0.1 gwei.

| Action | Gas | tBNB |
| --- | --- | --- |
| Deploy | 762,025 | 0.000076 |
| First payment to a new address | 109,470 | 0.000011 |
| `setRecipient` | 45,828 | 0.0000046 |

On BSC testnet the vault's first payment used 134,806 gas ([record](../docs/TESTNET_PAYMENT.md)).

Forge adds a margin and asks for about 0.000099 tBNB to deploy.

`artifacts/AgentSpendVault.json` holds the ABI and creation bytecode (solc 0.8.28, 200 optimizer runs, cancun).
