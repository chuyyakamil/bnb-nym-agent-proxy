//! Direct sockets for the latency baseline. Not part of the default build.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::time::Duration;

use async_trait::async_trait;
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::http1::{exchange, Failure, Http, PoolKey};
use super::{OutboundRequest, OutboundResponse, Transport, TransportError, TransportKind};
use crate::policy::RoutePolicy;

/// Uses the system resolver and the same TLS, HTTP and pooling code as the Nym transport.
pub struct ClearnetTransport {
    policy: RoutePolicy,
    limit: Duration,
    http: Http,
}

impl ClearnetTransport {
    pub fn new(policy: RoutePolicy, limit: Duration) -> Self {
        Self {
            policy,
            limit,
            http: Http::new().expect("static tls config"),
        }
    }

    async fn request(&self, req: &OutboundRequest) -> Result<OutboundResponse, TransportError> {
        let host = req.url.host_str().unwrap_or_default();
        let key = PoolKey::new(host, req.flow);
        if let Some(mut sender) = self.http.checkout(&key) {
            match exchange(&mut sender, req).await {
                Ok(resp) => {
                    self.http.checkin(key, sender);
                    return Ok(resp);
                }
                Err(Failure::Unsent) => {}
                Err(Failure::Other(e)) => return Err(e),
            }
        }
        let stream = TcpStream::connect((host, 443))
            .await
            .map_err(|e| TransportError::Io(format!("connect: {e}")))?;
        let mut sender = self.http.open(&key, stream).await?;
        match exchange(&mut sender, req).await {
            Ok(resp) => {
                self.http.checkin(key, sender);
                Ok(resp)
            }
            Err(Failure::Unsent) => Err(TransportError::Io("connection closed early".into())),
            Err(Failure::Other(e)) => Err(e),
        }
    }
}

#[async_trait]
impl Transport for ClearnetTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Clearnet
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        self.policy
            .check(&req.url)
            .map_err(|e| TransportError::Denied(e.host().to_string()))?;
        timeout(self.limit, self.request(&req))
            .await
            .unwrap_or(Err(TransportError::Timeout(self.limit.as_millis() as u64)))
    }
}
