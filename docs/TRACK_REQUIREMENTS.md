# Nym track requirements

Checked 2026-12-26 against the pages linked in each row. Submissions close 2027-01-15 23:59 UTC ([announcement][blog]); judging ends 2027-01-22 23:59 UTC.

The track asks for "a BNB Chain wallet, dApp or agent that routes its network traffic through the Nym mixnet", with proof that the routing works ([event page][hq]). No smart contract is required.

## Routing report

| ID | Requirement | Evidence needed | Owner | Source |
|---|---|---|---|---|
| R1 | List each outbound flow as mixnet or clearnet | Flow table built from the audit log of a real run: destination, purpose, route | bench | [event page][hq] |
| R2 | Explain every clearnet exception | A reason per clearnet row. Nym's template always expects two: topology from `validator.nymtech.net`, and the entry gateway WebSocket (`wss://`, usually port 9001). Direct baseline requests are clearnet too and need their own rows | bench | [report template][rr] |
| R3 | Compare the source IP with and without the mixnet | One echo service used for both paths, both answers, and a check that the mixnet answer is the IP of the Nym exit in use. The direct address is masked before publishing | bench | [event page][hq], [report template][rr] |
| R4 | Show the check that detects or prevents a routing bypass | A test that tries to leave directly and fails, a control showing that the same test succeeds without the guard, and a packet capture of the run | core, bench | [event page][hq], [integration guide][int] |
| R5 | Compare latency for at least three real flows | Per flow: direct and mixnet p50 and p95, sample count, failures, command, date. Simulated runs do not count | bench | [event page][hq] |
| R6 | State what the destination still sees | Request content, timing and account identifiers for the RPC host; hostnames for the DNS resolver | bench | [integration guide][int] |

Nym separates detection, positive proof and enforcement. Enforcement means the platform removes the direct path, for example a network namespace or container with no other route. An in-process check alone is detection ([integration guide][int]).

## Judging

| ID | Weight | Criterion | Evidence needed | Owner | Source |
|---|---|---|---|---|---|
| J1 | 30% | Network-flow coverage | RPC reads, broadcast, DNS and agent API calls all in the flow table on the mixnet route, with exceptions explained | core, agent, bench | [event page][hq] |
| J2 | 25% | Routing report | R1 to R6 in one document that can be reproduced from the repository | bench | [event page][hq] |
| J3 | 25% | End-to-end functionality on BNB Chain | A user or agent completes a task against a real BNB network through the proxy. A local anvil run is a contract test and does not show this | agent, core | [event page][hq] |
| J4 | 20% | Use of the BNB stack | Each item in the next section that is claimed has a command and its output | core, agent, contracts | [event page][hq] |

## BNB stack

Chain ids below were confirmed with a live `eth_chainId` call on 2026-12-26.

| Network | Chain id | Official RPC hosts | Notes | Source |
|---|---|---|---|---|
| BSC mainnet | 56 | `bsc-dataseed.bnbchain.org`, `bsc-dataseed.defibit.io`, `bsc-dataseed.ninicoin.io`, `bsc-dataseed-public.bnbchain.org` | 10K requests per 5 minutes. `eth_getLogs` is disabled on the mainnet endpoints. `rpc-bnb.blockmachine.io` is listed and answered it | [BSC RPC][bscrpc] |
| BSC testnet | 97 | `bsc-testnet-dataseed.bnbchain.org`, `bsc-testnet.bnbchain.org`, `bsc-prebsc-dataseed.bnbchain.org` | Only the third answered `eth_getLogs` in our check | [BSC RPC][bscrpc] |
| opBNB mainnet | 204 | `opbnb-mainnet-rpc.bnbchain.org`, `opbnb.publicnode.com` | | [opBNB network info][opbnb] |
| opBNB testnet | 5611 | `opbnb-testnet-rpc.bnbchain.org`, `opbnb-testnet.publicnode.com` | | [opBNB network info][opbnb] |
| New L1 devnet | 1105 | `newl1-devnet-rpc.bnbchain.org`; transactions also through `newl1-devnet-gateway.bnbchain.org` | Devnet only and documented as unstable. The gateway acknowledges receipt and gives no delivery tracking, so poll the node RPC | [New L1][newl1] |

| ID | Item | How this project can use it | Evidence needed | Owner | Source |
|---|---|---|---|---|---|
| B1 | BNB Chain MCP server (`@bnb-chain/mcp`) | Run it unmodified with its RPC pointed at the proxy | Tool call output plus the matching audit rows on the mixnet route | agent | [bnbchain-mcp][mcp] |
| B2 | New L1 devnet | Read calls through the proxy. Its docs say that submitting a transaction can expose network metadata whatever the proof hides | Chain id and block number fetched over the mixnet | core | [New L1][newl1] |
| B3 | opBNB | Same proxy, second network | As B2 | core | [opBNB network info][opbnb] |
| B4 | ERC-8004 agent identity | Read an agent's registry entry through the proxy. Registering an agent is a public transaction and needs project owner approval | Read output; a transaction hash only if approved | agent | [BNB Agent SDK][sdk] |
| B5 | AgentSpendVault contract | Caps what a compromised agent key can spend. It gives no onchain privacy | Test run and a local anvil flow, labelled local | contracts | this repository |

Not used: Greenfield (bulk uploads are outside the track) and B402 (merchant-to-facilitator traffic is outside the track).

## Out of scope for the track

Grid trading, MEV-sensitive swaps, bulk uploads, B402 merchant-to-facilitator traffic and onchain address privacy ([event page][hq]). The project must not claim any of them.

## Submission

All four links are mandatory on HackQuest ([event page][hq]). Each one is a public action for the project owner.

| ID | Requirement | Evidence needed | Owner |
|---|---|---|---|
| S1 | Project codebase | Public repository with a licence, build steps and the routing report | lead, project owner |
| S2 | App website | Public URL that shows the product and labels any simulated data | dashboard, project owner |
| S3 | X post introducing the product | Post URL | project owner |
| S4 | Video pitch | Video URL with a live mixnet run on screen | lead, project owner |
| S5 | Disclosure of earlier work | Any code written before the event is named in the README; the platform terms disqualify undisclosed earlier work ([terms][tos]) | lead |

[blog]: https://www.bnbchain.org/en/blog/introducing-the-bnb-chain-privacy-hackathon-with-65-000-in-base-prizes
[hq]: https://www.hackquest.io/hackathons/BNB-Privacy-Hackathon
[tos]: https://www.hackquest.io/terms-of-service
[rr]: https://nym.com/docs/developers/routing-report
[int]: https://nym.com/docs/developers/integrating
[bscrpc]: https://docs.bnbchain.org/bnb-smart-chain/developers/json_rpc/json-rpc-endpoint/
[newl1]: https://docs.bnbchain.org/newl1/get-started/network-info/
[opbnb]: https://docs.bnbchain.org/bnb-opbnb/get-started/network-info/
[mcp]: https://github.com/bnb-chain/bnbchain-mcp
[sdk]: https://github.com/bnb-chain/bnbagent-sdk
