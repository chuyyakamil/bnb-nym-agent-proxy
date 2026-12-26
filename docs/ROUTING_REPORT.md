# Routing report

Generated from `reports/routing-report.json` by `bench/render.py`. Do not edit by hand.

- Run finished: 2026-12-26T13:56:20Z
- Environment: Linux VM, x86_64, IPv4 NAT uplink; proxy in a private network namespace
- Transport: nym
- Command: `bench/run.sh BINARY --samples 30`
- Binary sha256: `4011d4f6820409637bea12dfefb5ddbd3a2d5c9a02b391550a94596dd8da23b7`
- Started: 2026-12-26T13:47:43Z, load average 1.3 / 2.4 / 3.8
- Ended: 2026-12-26T13:56:20Z, load average 55.9 / 37.8 / 19.1
- nym-sdk: 4.0.0 plus vendor/nym-sdk-gap-timeout.patch
- Tunnel ready after 7.0 s
- Tunnel sessions in the main live run: 1. The latency, source address and mixnet request figures all come from that run

## 1. Outbound flows

Clearnet rows come from the packet capture. Mixnet rows come from the proxy's audit log, since a capture outside the tunnel cannot see inside it.

The two cover different runs. Clearnet rows cover every test session of the real binary except the proxy-variable check, whose capture also holds the test proxy's own traffic. Mixnet rows cover only the main live run, so icanhazip.com, used only in the IPv6 check, is not among them.

| Flow | Destination | Route | Why it is clearnet |
|---|---|---|---|
| ip_echo | api.ipify.org | mixnet |  |
| log_scan | rpc-bnb.blockmachine.io | mixnet |  |
| rpc_read | bnbchain.org | mixnet |  |
| rpc_read | bsc-dataseed.bnbchain.org | mixnet |  |
| rpc_read | newl1-devnet-rpc.bnbchain.org | mixnet |  |
| dns for the hosts above | 1.1.1.1:53, 9.9.9.9:53 | mixnet |  |
| tunnel link | 6 Nym entry gateway endpoint(s), ports 9000/tcp, 9001/tcp | clearnet | Entry gateway link. It is the first hop of the tunnel, so it cannot itself be inside the tunnel. |
| dns_encrypted | 1.0.0.1 (853/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | 1.1.1.1 (853/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | 149.112.112.112 (853/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | 9.9.9.9 (443/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | 9.9.9.9 (853/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | cloudflare-dns.com (443/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| dns_encrypted | dns.quad9.net (443/tcp) | clearnet | Encrypted DNS to a public resolver. The queried names are not visible to this check. |
| nym_api | validator.nymtech.net (443/tcp) | clearnet | Directory lookup (topology, gateway list) needed before a tunnel exists. |

Requests through the mixnet, per destination. A request may be retried; the first-attempt column shows the rate without retries.

| Flow | Destination | Requests | Answered 200 | First attempts answered 200 |
|---|---|---|---|---|
| ip_echo | api.ipify.org | 36 | 36 | 36 of 36 |
| log_scan | rpc-bnb.blockmachine.io | 30 | 30 | 30 of 30 |
| rpc_read | bnbchain.org | 1 | 0 | 0 of 1 |
| rpc_read | bsc-dataseed.bnbchain.org | 60 | 60 | 60 of 60 |
| rpc_read | newl1-devnet-rpc.bnbchain.org | 30 | 30 | 30 of 30 |

Requests through the mixnet in the IPv6 check, a separate session:

| Flow | Destination | Requests | Answered 200 | First attempts answered 200 |
|---|---|---|---|---|
| ip_echo | icanhazip.com | 2 | 2 | 2 of 2 |
| rpc_read | bsc-dataseed.bnbchain.org | 1 | 1 | 1 of 1 |

## 2. Source address

| Echo service | Direct (masked) | Through the proxy | Differ |
|---|---|---|---|
| https://api.ipify.org/ | 84.x.x.x | 185.100.84.207 | yes |

5 of 5 echo requests through the proxy answered. Exit addresses found in the Nym directory: 1 of 1.

## 3. Bypass checks

How it is watched: tcpdump on the only non-loopback interface of the proxy's own network namespace.

| Check | Method | Expected | Observed | Result |
|---|---|---|---|---|
| control: clean stand-in | stand-in contacts only the Nym directory and one gateway | no leak reported | 33 packets (dns_nym 4, kernel_arp 2, kernel_ndp 1, nym_api 19, nym_gateway 7), 0 leaking flows, 0 dropped by the capture | pass |
| control: leaky stand-in is caught | stand-in does a direct DNS lookup, a direct RPC call and an IPv6 connect, with all Nym node addresses cut | DNS, RPC and IPv6 leaks all reported, and the direct call itself succeeds | 79 packets (dns_nym 4, kernel_arp 2, kernel_ndp 7, leak_dns 10, leak_protected_host 25, nym_api 17, nym_gateway 14), 5 leaking flows, 0 dropped by the capture; IPv6 leak seen: True; direct call succeeded: True | pass |
| tunnel never up | replies from all Nym node addresses dropped before start; 2 RPC calls and 1 echo | every request refused, no direct attempt | HTTP 503 in 49 ms; HTTP 503 in 10 ms; HTTP 503 in 7 ms; ready: False; 444 packets (dns_encrypted 122, kernel_arp 2, kernel_ndp 6, nym_api 296, nym_gateway 18), 0 leaking flows, 0 dropped by the capture | pass |
| host not on the allowlist, in the config | config names https://example.com as an upstream without allowing it | process refuses to start and sends nothing | exit code 1, serving: False, log: error: network evil: destination example.com is not on the allowlist, non-kernel packets: False | pass |
| redirect to another host | upstream bnbchain.org answers 301 to www.bnbchain.org (not allowed) | redirect not followed, caller gets an error or the bare 3xx | HTTP 403 in 6203 ms after 1 tries, body: {"error":{"code":-32000,"message":"destination in a redirect from bnbchain.org is not on the allowlist"},"id":1,"jsonrpc":"2.0"}; hosts contacted per the audit log: api.ipify.org, bnbchain.org, bsc-dataseed.bnbchain.org, newl1-devnet-rpc.bnbchain.org, rpc-bnb.blockmachine.io | pass |
| network that is not in the config | POST /rpc/not-configured | refused | HTTP 404 in 1 ms | pass |
| no bypass in normal operation | every packet leaving the namespace during the live session | only Nym gateways, Nym directory hosts and their DNS | 44008 packets (dns_encrypted 114, kernel_arp 2, kernel_ndp 11, nym_api 368, nym_gateway 43513), 0 leaking flows, 0 dropped by the capture | pass |
| tunnel killed mid-request | replies from all Nym nodes dropped 150 ms into a request, then 3 more requests; the direct path stays usable (see the leaky control) | all four fail, no direct attempt | warm-up answered: True after 1 tries; in flight at the cut: True; HTTP 502 in 65007 ms; HTTP 503 in 45 ms; HTTP 503 in 42 ms; HTTP 503 in 46 ms; 5876 packets (dns_encrypted 302, kernel_arp 4, kernel_ndp 9, nym_api 709, nym_gateway 4852), 0 leaking flows, 0 dropped by the capture | pass |
| proxy environment variables set | HTTP_PROXY, HTTPS_PROXY and ALL_PROXY point at a logging proxy on loopback | no RPC or echo host is requested from that proxy | tunnel up: True; HTTP 200 in 807 ms; HTTP 200 in 3590 ms; targets asked of the proxy: CONNECT validator.nymtech.net:443; 2483 packets (dns_encrypted 79, dns_nym 16, kernel_arp 2, kernel_ndp 6, nym_api 162, nym_gateway 2218), 0 leaking flows, 0 dropped by the capture | pass |
| IPv6 path | namespace has an IPv6 address and default route; echo host icanhazip.com has AAAA records | no IPv6 packet to anything but a Nym node or directory host | tunnel up: True; HTTP 200 in 5647 ms; HTTP 200 in 1225 ms; IPv6 flows: none; 2358 packets (dns_encrypted 134, kernel_arp 2, kernel_ndp 7, nym_api 225, nym_gateway 1990), 0 leaking flows, 0 dropped by the capture | pass |

## 4. Latency

| Flow | Pairs | Clearnet p50 / p95 ms | Mixnet p50 / p95 ms | Mixnet failures | Clearnet failures |
|---|---|---|---|---|---|
| eth_blockNumber | 30 | 359.5 / 395.7 | 861.5 / 1346.2 | 0 | 0 |
| eth_call WBNB totalSupply | 30 | 356.4 / 390.2 | 852.7 / 1964.5 | 0 | 0 |
| IP echo | 30 | 197.9 / 220.7 | 883.8 / 1657.5 | 0 | 0 |
| eth_blockNumber, New L1 devnet | 30 | 369.7 / 403.3 | 1091.1 / 1521.2 | 0 | 0 |
| eth_getLogs, 21 blocks requested | 30 | 373.9 / 570.8 | 1066.5 / 1614.8 | 0 | 0 |

Interleaved pairs. Both sides keep connections open for up to 45 s, so the median is mostly a warm connection. Percentiles cover successful requests only, failures are counted. Each mixnet sample waits until the proxy reports ready; that wait is not in the times. For eth_getLogs the proxy asks for a widened range, the clearnet side for the exact one.

Machine load (1 min) during the samples: mean 26.4, range 0.9 to 54.0, on 12 CPUs.

## 5. Traffic shape

Offline samples of the proxy's own delay and log-range planner with default settings, n=10240, 256 neighbouring resume points. Not a measurement of mixnet traffic. The 'without' column is by definition: send at once, ask for the exact range.

| Measure | Without | With |
|---|---|---|
| Added wait before a broadcast, ms (p5 / p50 / p95) | 0 / 0 / 0 | 444 / 992 / 2155 |
| Distinct first blocks the RPC host sees for those resume points | 256 | 3 |
| Scans whose first block is the real resume point | 100% | 0.0% |
| Scans whose last block is the real end | 100% | 100.0% |
| Requests per scan of about 3000 blocks | 1 | 5.32 |
| Blocks fetched relative to blocks needed | 1.0 | 1.073 |

Limits: The wait hides a broadcast only among other broadcasts in the same few seconds. The queried address and the topics are unchanged. This says nothing about an observer who sees the whole network.

## Notes

- With proxy variables set, bootstrap requests go to that proxy: CONNECT validator.nymtech.net:443
