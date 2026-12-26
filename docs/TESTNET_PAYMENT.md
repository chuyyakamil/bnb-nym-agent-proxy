# One agent payment on BSC testnet through Nym

Run on 2026-12-26, 14:52:16 to 14:54:34 UTC, with the final build (sha256 `4011d4f6...`). Chain id 97.

An MCP client called `prepare_payment` and `send_payment`, and the agent key paid 0.00001 tBNB out of the vault. The
owner's four transactions were signed with `cast` and sent through the same proxy.

| Step | From | Transaction | Block | Gas |
|---|---|---|---|---|
| Deploy the vault | owner | [0x6afaa739...](https://testnet.bscscan.com/tx/0x6afaa7391abba9468f6135df866293f13dfd41095cfa93aefe5b1c820bb385f7) | 150746038 | 762,025 |
| Allow the recipient | owner | [0xe0e33dcb...](https://testnet.bscscan.com/tx/0xe0e33dcbc7e7cec00a8e056861f9c619bc334dc1b94c7542051f8f7f2cd5cf98) | 150746095 | 45,840 |
| Fund the vault | owner | [0xa29d4e3e...](https://testnet.bscscan.com/tx/0xa29d4e3e4dc65484028b9e2b206d6fa0f8ab539ced2a7100ee5f12e208106234) | 150746119 | 21,055 |
| Give the agent gas money | owner | [0xcd94088b...](https://testnet.bscscan.com/tx/0xcd94088b2e94101cafcea295379731dd2adc869f4d563ef8b65c938b0964dc75) | 150746146 | 21,000 |
| **Agent payment** | agent | [0xbe92e0c4...](https://testnet.bscscan.com/tx/0xbe92e0c4304422f6827b7344819574539bcb59ac78753b22c09eca7329a120df) | 150746214 | 134,806 |

Vault: [0xB602905721a273AE520562B96394f6f397F47686](https://testnet.bscscan.com/address/0xB602905721a273AE520562B96394f6f397F47686).
Limits: 0.00002 tBNB per payment, 0.00005 per day. The amounts are small because the test wallet held 0.000166 tBNB.

## What it shows

- The payment confirmed 15 s after the `send_payment` call. The vault emitted one `Paid` event with the hash of
  `testnet-invoice-0001`, and the recipient's balance rose by the amount paid.
- The same reference again was refused with `already_paid`. An amount over the per-payment limit was refused too. Neither
  refusal broadcast a transaction.
- The proxy's audit log has 67 rows, all on the `mixnet` route: 63 RPC calls, 2 address checks and 2 tunnel starts. All
  65 requests got HTTP 200 on the first try.
- The deployment input is the creation code in `contracts/artifacts/AgentSpendVault.json` followed by the four
  constructor values. The transactions, balances and nonces were read again from a second operator's node.

## What it does not show

- The recipient is our own second address, not a third party.
- The refusals came from the gateway, which asks the vault before it signs. `contracts/test` covers the vault refusing on
  its own.
- No packet capture ran during this payment. The route comes from the proxy's own log. The capture test is in
  [ROUTING_REPORT.md](ROUTING_REPORT.md).
- It is one payment, so it says nothing about how often payments succeed.

Data: [reports/testnet-payment.json](../reports/testnet-payment.json) and
[reports/testnet-payment-audit.json](../reports/testnet-payment-audit.json).
