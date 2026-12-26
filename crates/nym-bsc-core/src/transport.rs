mod http1;
pub mod nym;
pub mod simulated;

#[cfg(feature = "clearnet-baseline")]
pub mod clearnet;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// Live Nym mixnet through nym-smolmix.
    Nym,
    /// In-process model used by tests. Never reaches the network.
    Simulated,
    /// Direct sockets. Compiled only with the `clearnet-baseline` feature.
    Clearnet,
}

/// Labels every outbound request so the routing report can account for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowClass {
    RpcRead,
    RpcBroadcast,
    LogScan,
    AgentApi,
    IpEcho,
    /// Not a request: a tunnel session that came up, died or failed to start.
    Tunnel,
}

#[derive(Clone, Debug)]
pub struct OutboundRequest {
    pub flow: FlowClass,
    pub method: http::Method,
    pub url: Url,
    pub headers: http::HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub struct OutboundResponse {
    pub status: http::StatusCode,
    pub headers: http::HeaderMap,
    pub body: Bytes,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("tunnel is not ready: {0}")]
    NotReady(String),
    #[error("destination {0} is not on the allowlist")]
    Denied(String),
    #[error("request timed out after {0} ms")]
    Timeout(u64),
    #[error("transport failure: {0}")]
    Io(String),
}

impl TransportError {
    /// False when the failure happened before any request byte could be written.
    pub fn may_have_been_sent(&self) -> bool {
        matches!(self, Self::Timeout(_) | Self::Io(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    Connecting,
    Ready,
    Down(String),
}

impl Readiness {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

#[derive(Clone, Debug)]
pub struct SessionEvent {
    pub session: u64,
    /// Setup time for a new session, lifetime for one that ended.
    pub elapsed_ms: u64,
    pub detail: String,
}

type Hook = Box<dyn Fn(SessionEvent) + Send + Sync>;

/// Holds events until someone listens, since a transport starts before its audit log.
#[derive(Default)]
pub struct EventSink(Mutex<(Option<Hook>, Vec<SessionEvent>)>);

impl EventSink {
    pub fn listen(&self, hook: impl Fn(SessionEvent) + Send + Sync + 'static) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        inner.1.drain(..).for_each(&hook);
        inner.0 = Some(Box::new(hook));
    }

    pub fn emit(&self, event: SessionEvent) {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &inner.0 {
            Some(hook) => hook(event),
            None => inner.1.push(event),
        }
    }
}

/// The only way out of the process. DNS and TLS happen inside implementations.
#[async_trait]
pub trait Transport: Send + Sync {
    fn kind(&self) -> TransportKind;
    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError>;

    /// Last known state. Reads memory only, never the network.
    fn readiness(&self) -> Readiness {
        Readiness::Ready
    }

    /// Changes on every reconnect, since the exit gateway may change with it.
    fn session(&self) -> u64 {
        0
    }

    /// Asks for a health check if `session` is still the current one. Only a failed check
    /// replaces it: every request shares the session, and one upstream can cause errors.
    fn suspect(&self, _session: u64) {}

    /// Where session changes are reported. None if the transport has no sessions.
    fn events(&self) -> Option<&EventSink> {
        None
    }

    /// Stops the transport for good. Later sends fail.
    async fn shutdown(&self) {}
}

/// Builds the transport named in the config. The Nym one starts connecting in the
/// background and rejects requests until it is ready.
pub fn from_config(config: &crate::config::Config) -> anyhow::Result<Arc<dyn Transport>> {
    use crate::config::TransportMode;
    Ok(match config.transport_mode {
        TransportMode::Nym => Arc::new(nym::NymTransport::start(nym::NymOptions::from_config(
            config,
        )?)),
        TransportMode::Simulated => Arc::new(simulated::SimulatedTransport::for_config(config)),
    })
}

/// Polls `readiness` until the transport is ready or `limit` passes.
pub async fn wait_ready(
    transport: &dyn Transport,
    limit: std::time::Duration,
) -> Result<(), TransportError> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let state = transport.readiness();
        if state.is_ready() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(TransportError::NotReady(match state {
                Readiness::Down(reason) => reason,
                _ => format!("still connecting after {} s", limit.as_secs()),
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
