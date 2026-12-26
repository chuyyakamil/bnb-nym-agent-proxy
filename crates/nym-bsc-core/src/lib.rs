//! Proxy core for BNB Chain JSON-RPC whose only network exit is the Nym mixnet.
//!
//! Cover traffic: the Nym client shipped in nym-sdk sends loop cover packets (200 ms mean
//! by default) and fills a Poisson-paced main stream (20 ms mean by default) between this
//! machine and the mixnet. This crate leaves those defaults alone and adds no cover
//! packets. It does send health checks: a DNS lookup and a TLS handshake with one to three
//! of the configured read hosts once a minute and after a failed request, and DNS lookups
//! every few seconds while a request waits with nothing coming back. What it adds is at the
//! request level: a random wait before a transaction broadcast, separate upstream hosts for
//! reads and broadcasts, and widened, overlapping, shuffled `eth_getLogs` ranges.
//!
//! Limits: the exit gateway sees destination addresses, DNS names and timing (not the
//! TLS payload). An RPC operator sees every request in full, including addresses in it.
//! Reads and broadcasts share one tunnel, so both operators see the same exit address.
//!
//! Dependency: the client holds no credential and asks its entry gateway for free
//! bandwidth, at start and again whenever the balance runs low. How much is granted and
//! for how long is up to the gateway. A refusal at start is reported as a not-ready reason
//! of its own; running out later looks like a session with no replies and causes a
//! reconnect. In both cases requests fail and nothing is sent outside the mixnet.

pub mod audit;
pub mod config;
mod console;
pub mod guard;
pub mod logs;
pub mod policy;
pub mod proxy;
pub mod server;
pub mod transport;
