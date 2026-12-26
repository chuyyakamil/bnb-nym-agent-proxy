# Threat model

What each party can and cannot learn when a wallet, app or agent uses this proxy. The proxy hides the network address
behind BNB Chain requests. It does not hide what the requests say.

## What leaves outside the tunnel

- Before the tunnel exists, the Nym client looks up and contacts the Nym API, then connects to an entry gateway. Those
  connections stay outside the tunnel because they build it. `docs/ROUTING_REPORT.md` lists the ones seen in a capture.
- RPC, IP echo and their DNS lookups are sent inside the tunnel. If it is down, they fail.

## Internet provider or local network

- Sees: your address, encrypted DNS connections to public resolvers, the Nym API connection, a long-lived connection to one entry gateway,
  and its volume and timing. It can tell that you use Nym: the TLS handshake names the API host, and often the gateway.
- Does not see: which RPC hosts you use, the names looked up for them, or any request.
- The Nym client sends cover traffic, which makes volume a weaker signal. We have not measured how much weaker.

## Nym entry gateway

- Sees: your address and the volume and timing of your packets.
- Does not see: the destination or the content.

## Nym exit gateway

- Sees: destination addresses and ports, plain DNS questions sent to the resolver, the host name in the TLS handshake,
  sizes and timing.
- Does not see: your address, or the content of a request, which is inside TLS to the RPC host.
- Can: drop or delay traffic, or forge a DNS answer. A forged answer leads to a failed certificate check.
- The DNS resolver sees the same names, coming from the exit gateway.

## RPC operator

- Sees: every request in full, including account addresses, contract calls, log filters and signed transactions, plus
  the exit gateway's address and the time.
- Does not see: your address.
- Can: return false data. The proxy does not verify chain state.

## Local attacker

- Another process of any user on the machine can reach the loopback port and send requests through the proxy.
- A process running as your user can read the config and the audit log, which holds hosts, RPC methods and times.
- An app that is not pointed at the proxy uses the network directly. The proxy cannot stop it; use an OS-level rule such
  as a network namespace for that. The leak check in `bench/` covers the proxy process only.
- Root on the machine defeats all of this.

## What stays linkable

- **Reused addresses.** Transactions and balances on a public chain link to the address whatever the route.
- **Account queries on one RPC.** Asking one operator about several of your addresses tells it they belong together.
- **Read, then broadcast.** Reads and broadcasts go to different hosts where a network has more than one. They share one
  tunnel, so both hosts see the same exit address, and operators who compare notes can match them by time.
- **Kept connections.** Requests on one TLS connection come from one client as far as the RPC host can tell.
- **Timing.** The random wait before a broadcast is a few seconds at most. On a quiet network that is a small crowd.
- **Log ranges.** The first block is rounded, but the last block, the address and the topics are sent as asked.
- **An observer of both ends**, or of the whole network, may still match traffic by timing. We make no claim against it.

## Limits of the leak check

- It captures one machine for the length of the run. It does not prove that later versions or other settings are clean.
- It recognises a gateway by its address in the Nym directory. Operators declare those addresses themselves, so the check
  ignores entries that claim a public resolver or an RPC host. Any other false entry would look like a gateway.
- The Nym client resolves its own hosts over encrypted DNS. The check sees the resolver, not the names asked for.
- It cannot see inside the tunnel. Mixnet rows in the report come from the proxy's own audit log, backed by the source
  address comparison and by the absence of those hosts in the capture.
