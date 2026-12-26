# Reply ordering in nym-sdk 4.0.0, measured through this proxy

nym-sdk 4.0.0 holds every later reply frame behind a lost one with no time limit. Upstream reported it as
nymtech/nym #7400 and fixed it in #7416; `vendor/` is 4.0.0 with that fix. Both arms are the same probe
(`examples/live_probe.rs`), built once with the stock crate and once with `vendor/`.

How to read the tables:

- This compares our proxy core on each SDK, not the SDKs alone. Both arms replace sessions that stop answering:
  in run 1 after a health check with no result in 20 s, in run 2 mostly after 15 s without replies. In run 2, 31 of the
  35 stock failures are "session lost during the request".
- Requests in one process share sessions, so they are not independent and the 95 % (Wilson) intervals are too narrow.
  The per-process counts are given for that reason.
- The backport is not shown to be faster. In both runs the median of answered requests is higher with it. Slow
  requests that the stock arm loses may be answered here, but that is not shown.
- The arms ran side by side, with processes of both started together. Exits were chosen by the SDK.
- "clearnet" is a control from the same process without the mixnet.
- "Failed to start" counts attempts to open a session. The probe then waited for the next one, so no request was
  skipped.

Repeat with `run.sh NAME ROUNDS WIDTH`; tables come from `summary.py raw/NAME`. Raw logs are in `raw/`. The code has
changed since these runs, so a new build has other hashes.

## Run 1

The probe was built before the proxy got its stall lookups (DNS lookups after 3 s without replies). The intervals
overlap.

```
80a84a30cf9c6d4e50558a05d4db0e57a184ee4f89d60c25e523d7edb238371d  stock
d327f1f0f99be07cdac354cf617d436ac50b3e4e313041366d48a9e1fd5db753  backport
```

Live mixnet, 2026-12-26T12:25:07 to 2026-12-26T12:30:30 UTC. First attempts only, no retries.

| Arm | Host | Answered | Attempts | 95 % interval | Median ms | Max ms |
|---|---|---|---|---|---|---|
| stock | api.ipify.org | 9 | 12 | 47% to 91% | 1194 | 7320 |
| stock | bsc-testnet-dataseed.bnbchain.org | 20 | 24 | 64% to 93% | 1230 | 24858 |
| stock | clearnet | 60 | 60 | 94% to 100% | 210 | 873 |
| stock | postman-echo.com | 19 | 24 | 60% to 91% | 1186 | 14468 |
| stock | all mixnet | 48 | 60 | 68% to 88% | 1190 | 24858 |
| backport | api.ipify.org | 11 | 12 | 65% to 99% | 3824 | 21099 |
| backport | bsc-testnet-dataseed.bnbchain.org | 21 | 24 | 69% to 96% | 924 | 19667 |
| backport | clearnet | 60 | 60 | 94% to 100% | 212 | 853 |
| backport | postman-echo.com | 21 | 24 | 69% to 96% | 2634 | 19520 |
| backport | all mixnet | 53 | 60 | 78% to 94% | 1677 | 21099 |

| Arm | Processes | Requests not sent | Sessions ready | Sessions lost | Failed to start | Median setup ms |
|---|---|---|---|---|---|---|
| stock | 6 | 0 | 10 | 4 | 6 | 10990 |
| backport | 6 | 0 | 9 | 3 | 1 | 13422 |

Answered out of 10 mixnet requests, per process:

- stock: 6, 10, 6, 10, 10, 6
- backport: 6, 10, 8, 9, 10, 10

Errors, stock:

- 5 x request timed out after 25000 ms
- 4 x transport failure: session lost during the request
- 1 x transport failure: dns: no answer for bsc-testnet-dataseed.bnbchain.org
- 1 x transport failure: dns: no answer for postman-echo.com
- 1 x transport failure: http: connection error

Errors, backport:

- 4 x request timed out after 25000 ms
- 3 x transport failure: session lost during the request

## Run 2

Planned at 120 requests per arm before it started. Both probes include the stall lookups, so the two runs are not
pooled. Another job was compiling on the same machine during part of this run; both arms were exposed to it.

```
0ed2c803cffab8daf34b6e97b1ff18fc490013abeb1caea3055f6ea3a0b377b9  stock
bbb9827e66bab5e0927d2125085fee1fc7543403da9b2d503f5f02871a21cbb6  backport
```

Live mixnet, 2026-12-26T13:15:46 to 2026-12-26T13:28:07 UTC. First attempts only, no retries.

| Arm | Host | Answered | Attempts | 95 % interval | Median ms | Max ms |
|---|---|---|---|---|---|---|
| stock | api.ipify.org | 21 | 24 | 69% to 96% | 837 | 4461 |
| stock | bsc-testnet-dataseed.bnbchain.org | 30 | 48 | 48% to 75% | 2240 | 17983 |
| stock | clearnet | 120 | 120 | 97% to 100% | 210 | 1013 |
| stock | postman-echo.com | 34 | 48 | 57% to 82% | 1046 | 12839 |
| stock | all mixnet | 85 | 120 | 62% to 78% | 1033 | 17983 |
| backport | api.ipify.org | 23 | 24 | 80% to 99% | 4276 | 11773 |
| backport | bsc-testnet-dataseed.bnbchain.org | 45 | 48 | 83% to 98% | 1807 | 11552 |
| backport | clearnet | 120 | 120 | 97% to 100% | 212 | 1018 |
| backport | postman-echo.com | 48 | 48 | 93% to 100% | 2167 | 18878 |
| backport | all mixnet | 116 | 120 | 92% to 99% | 2260 | 18878 |

| Arm | Processes | Requests not sent | Sessions ready | Sessions lost | Failed to start | Median setup ms |
|---|---|---|---|---|---|---|
| stock | 12 | 0 | 41 | 31 | 12 | 10590 |
| backport | 12 | 0 | 13 | 1 | 2 | 12509 |

Answered out of 10 mixnet requests, per process:

- stock: 7, 7, 7, 3, 3, 5, 10, 6, 9, 10, 9, 9
- backport: 7, 9, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10

Errors, stock:

- 31 x transport failure: session lost during the request
- 2 x transport failure: tls: tls handshake eof
- 1 x request timed out after 25000 ms
- 1 x transport failure: http: connection closed before message completed

Errors, backport:

- 3 x request timed out after 25000 ms
- 1 x transport failure: tls: tls handshake eof

## Release proxy, four read methods

`methods.py BINARY 30 OUT`: a release build with `vendor/`, called over HTTP on BSC testnet, one request at a time, 30
per method. Live mixnet, 2026-12-26. A caller sees the result after the proxy's own retries. Each run is one process and
a few minutes long, so the runs do not show that one build is better than another. Reported by build, not pooled.

| Run | Binary sha256 | UTC | Answered | First attempt | Sessions lost |
|---|---|---|---|---|---|
| methods-1 | `1e31ff41...` | 12:42:24 to 12:48:00 | 120 of 120 | 135 of 136 | 1 |
| methods-2 | `6c16f747...` | 13:03:55 to 13:07:39 | 120 of 120 | 133 of 133 | 0 |
| methods-3, final build | `4011d4f6...` | 13:41:59 to 13:45:08 | 120 of 120 | 133 of 133 | 0 |

"First attempt" counts the proxy's outbound RPC calls; one eth_getLogs becomes several. Full hashes are in
`raw/methods-N/sha256.txt`.

Median and longest time per call in ms:

| Method | methods-1 | methods-2 | methods-3 |
|---|---|---|---|
| eth_chainId | 941 / 11872 | 900 / 9043 | 1173 / 8218 |
| eth_blockNumber | 970 / 12057 | 880 / 5677 | 945 / 2704 |
| eth_call | 841 / 8770 | 830 / 4535 | 979 / 2775 |
| eth_getLogs | 2002 / 69828 | 2000 / 10215 | 1490 / 8997 |

Idle CPU of the proxy over 120 s, in % of one core: 13.2, 13.9 and 12.4.
