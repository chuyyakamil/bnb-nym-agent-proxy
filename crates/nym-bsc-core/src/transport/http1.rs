use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{header, HeaderValue, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1::{handshake, SendRequest};
use hyper_util::rt::TokioIo;
use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;

use super::{FlowClass, OutboundRequest, OutboundResponse, TransportError};

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_IDLE: Duration = Duration::from_secs(45);
const MAX_IDLE_PER_KEY: usize = 4;

pub(super) type Sender = SendRequest<Full<Bytes>>;

/// Broadcasts never share a connection with other flows, even on the same host.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct PoolKey {
    host: String,
    broadcast: bool,
}

impl PoolKey {
    pub fn new(host: &str, flow: FlowClass) -> Self {
        Self {
            host: host.to_string(),
            broadcast: flow == FlowClass::RpcBroadcast,
        }
    }
}

pub(super) struct Http {
    tls: Arc<ClientConfig>,
    tls_no_resume: Arc<ClientConfig>,
    idle: Mutex<HashMap<PoolKey, Vec<(Sender, Instant)>>>,
}

impl Http {
    pub fn new() -> Result<Self, rustls::Error> {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        // A session ticket would let a shared host tie a broadcast to earlier reads.
        let mut tls_no_resume = tls.clone();
        tls_no_resume.resumption = Resumption::disabled();
        Ok(Self {
            tls: Arc::new(tls),
            tls_no_resume: Arc::new(tls_no_resume),
            idle: Mutex::new(HashMap::new()),
        })
    }

    pub fn checkout(&self, key: &PoolKey) -> Option<Sender> {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let list = idle.get_mut(key)?;
        while let Some((sender, since)) = list.pop() {
            if since.elapsed() < MAX_IDLE && sender.is_ready() {
                return Some(sender);
            }
        }
        None
    }

    pub fn checkin(&self, key: PoolKey, sender: Sender) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let list = idle.entry(key).or_default();
        if sender.is_closed() || list.len() >= MAX_IDLE_PER_KEY {
            return;
        }
        list.push((sender, Instant::now()));
    }

    pub async fn open<S>(&self, key: &PoolKey, stream: S) -> Result<Sender, TransportError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let name = ServerName::try_from(key.host.clone())
            .map_err(|_| TransportError::Io("invalid server name".into()))?;
        let config = if key.broadcast {
            &self.tls_no_resume
        } else {
            &self.tls
        };
        let tls = TlsConnector::from(config.clone())
            .connect(name, stream)
            .await
            .map_err(tls_err)?;
        let (sender, conn) = handshake(TokioIo::new(tls)).await.map_err(http_err)?;
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::debug!("connection closed: {e}");
            }
        });
        Ok(sender)
    }
}

pub(super) enum Failure {
    /// The connection was already closed and no byte of the request was written.
    Unsent,
    Other(TransportError),
}

pub(super) async fn exchange(
    sender: &mut Sender,
    req: &OutboundRequest,
) -> Result<OutboundResponse, Failure> {
    let request = build(req).map_err(Failure::Other)?;
    if sender.ready().await.is_err() {
        return Err(Failure::Unsent);
    }
    let resp = match sender.try_send_request(request).await {
        Ok(resp) => resp,
        Err(mut e) => {
            return Err(if e.take_message().is_some() {
                Failure::Unsent
            } else {
                Failure::Other(http_err(e.into_error()))
            })
        }
    };
    let (parts, body) = resp.into_parts();
    let body = Limited::new(body, MAX_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|e| Failure::Other(TransportError::Io(format!("response body: {e}"))))?
        .to_bytes();
    Ok(OutboundResponse {
        status: parts.status,
        headers: parts.headers,
        body,
    })
}

fn build(req: &OutboundRequest) -> Result<Request<Full<Bytes>>, TransportError> {
    let path = match req.url.query() {
        Some(q) => format!("{}?{q}", req.url.path()),
        None => req.url.path().to_string(),
    };
    let host = req.url.host_str().unwrap_or_default();
    let mut out = Request::builder()
        .method(req.method.clone())
        .uri(path)
        .body(Full::new(req.body.clone()))
        .map_err(|e| TransportError::Io(format!("bad request: {e}")))?;
    *out.headers_mut() = req.headers.clone();
    out.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(host).map_err(|_| TransportError::Io("bad host".into()))?,
    );
    Ok(out)
}

/// Certificate errors quote names out of the certificate, which whoever is on the path can
/// choose. They would end up in the audit log.
fn tls_err(e: std::io::Error) -> TransportError {
    let inner = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>());
    TransportError::Io(match inner {
        Some(rustls::Error::InvalidCertificate(_)) => "tls: certificate rejected".into(),
        _ => format!("tls: {e}"),
    })
}

fn http_err(e: hyper::Error) -> TransportError {
    TransportError::Io(format!("http: {e}"))
}
