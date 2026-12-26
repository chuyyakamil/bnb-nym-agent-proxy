# vendor/nym-sdk

nym-sdk 4.0.0 from crates.io with one upstream fix that no release contains yet:
[nymtech/nym#7416](https://github.com/nymtech/nym/pull/7416) for
[nymtech/nym#7400](https://github.com/nymtech/nym/issues/7400). Nym found and fixed the bug; this is a backport.
License: Apache-2.0, see `nym-sdk/LICENSE`. The three changed files carry a notice.

The bug: replies from the exit are numbered, and 4.0.0 holds every reply behind a lost one with no time limit. One lost
reply stops the tunnel. With the fix, the IP packet router stream skips a missing reply once later ones have waited
1.5 s. The check runs when a reply arrives. Other streams keep strict ordering.

    vendor/check.sh    # the tree is 4.0.0 plus nym-sdk-gap-timeout.patch
    vendor/test.sh     # stream unit tests: early, duplicate, late and missing frames

`test.sh` works on a temporary copy and cuts off the tests in `paths.rs`: they need a helper missing from the published
nym-test-utils 4.0.0.

To drop the patch, delete this directory and the `[patch.crates-io]` entry in the root `Cargo.toml`. The proxy builds on
the unpatched crate and fails closed there too: a stuck session is replaced, and requests fail in the meantime.

## Privacy

Read from the code, not measured:

- The patch only changes when received replies are handed to the local TCP/IP stack. Packet format, padding, cover
  traffic, delays and route selection are in other code and are unchanged.
- Observers can see an indirect effect: the TCP stack gets replies earlier, so its acknowledgements and retransmissions
  go out at other times and in other numbers than with a stuck tunnel.
- The sequence number is not used against replay. Repeated fragments are dropped before this point by the Nym client,
  and TCP and TLS inside the tunnel have their own checks. A number that was already passed is still dropped.
- The exit gateway sets these numbers. By skipping some it can lose replies, which it can also do by not sending them.
