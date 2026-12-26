use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use http::{header, Method};
use url::Url;

use crate::audit::{AuditLog, NewFlow, Route};
use crate::policy::RoutePolicy;
use crate::transport::{
    FlowClass, OutboundRequest, OutboundResponse, Readiness, Transport, TransportError,
    TransportKind,
};

const MAX_REDIRECTS: usize = 3;

/// Ties the retries of one request together in the audit log.
#[derive(Clone, Copy)]
pub(crate) struct Attempt {
    pub request: u32,
    pub number: u32,
}

impl Attempt {
    pub fn first() -> Self {
        Self {
            request: rand::random(),
            number: 1,
        }
    }

    pub fn next(self) -> Self {
        Self {
            number: self.number + 1,
            ..self
        }
    }
}

fn write(audit: &AuditLog, mut flow: NewFlow) {
    flow.reason = flow.reason.map(|r| mask_addresses(&r));
    if let Err(e) = audit.record(flow) {
        tracing::error!("audit write failed: {e}");
    }
}

/// Wraps a transport with the allowlist check and the audit record. Everything the
/// proxy sends goes through here.
pub struct Guard {
    inner: Arc<dyn Transport>,
    policy: RoutePolicy,
    audit: Arc<AuditLog>,
    exit_ip: Mutex<Option<(u64, String)>>,
}

impl Guard {
    pub fn new(inner: Arc<dyn Transport>, policy: RoutePolicy, audit: Arc<AuditLog>) -> Self {
        if let Some(events) = inner.events() {
            let (audit, route) = (audit.clone(), inner.kind().into());
            events.listen(move |e| {
                write(
                    &audit,
                    NewFlow {
                        flow: FlowClass::Tunnel,
                        host: "nym-tunnel".into(),
                        rpc_method: None,
                        route,
                        status: None,
                        latency_ms: e.elapsed_ms,
                        reason: Some(e.detail),
                        request: rand::random(),
                        attempt: 1,
                        session: e.session,
                    },
                )
            });
        }
        Self {
            inner,
            policy,
            audit,
            exit_ip: Mutex::new(None),
        }
    }

    pub fn audit(&self) -> &Arc<AuditLog> {
        &self.audit
    }

    /// GET redirects are followed if every hop passes the policy. A redirect of any other
    /// method is an error: re-posting could hand a transaction to a read upstream.
    pub async fn send_labeled(
        &self,
        req: OutboundRequest,
        rpc_method: Option<&str>,
    ) -> Result<OutboundResponse, TransportError> {
        self.send_attempt(req, rpc_method, Attempt::first()).await
    }

    pub(crate) async fn send_attempt(
        &self,
        mut req: OutboundRequest,
        rpc_method: Option<&str>,
        attempt: Attempt,
    ) -> Result<OutboundResponse, TransportError> {
        for _ in 0..=MAX_REDIRECTS {
            let resp = self.send_once(&req, rpc_method, attempt).await?;
            if !resp.status.is_redirection() {
                return Ok(resp);
            }
            let target = resp
                .headers
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| req.url.join(v).ok())
                .ok_or_else(|| TransportError::Io("redirect without a usable location".into()))?;
            // The target is chosen by the upstream and can carry anything, for example an
            // address from the request, so it is kept out of the log and the error.
            if self.policy.check(&target).is_err() {
                let host = req.url.host_str().unwrap_or("invalid").to_string();
                let error = TransportError::Denied(format!("in a redirect from {host}"));
                self.record(NewFlow {
                    flow: req.flow,
                    host,
                    rpc_method: rpc_method.map(str::to_string),
                    route: Route::Blocked,
                    status: None,
                    latency_ms: 0,
                    reason: Some("redirect target is not on the allowlist".into()),
                    request: attempt.request,
                    attempt: attempt.number,
                    session: self.inner.session(),
                });
                return Err(error);
            }
            if req.method != Method::GET {
                return Err(TransportError::Io(format!(
                    "refused to follow a redirect of a {} request",
                    req.method
                )));
            }
            req.url = target;
        }
        Err(TransportError::Io("too many redirects".into()))
    }

    fn check(
        &self,
        req: &OutboundRequest,
        url: &Url,
        rpc_method: Option<&str>,
        attempt: Attempt,
    ) -> Result<(), TransportError> {
        self.policy.check(url).map_err(|e| {
            let host = url.host_str().unwrap_or("invalid").to_string();
            self.record(NewFlow {
                flow: req.flow,
                host: host.clone(),
                rpc_method: rpc_method.map(str::to_string),
                route: Route::Blocked,
                status: None,
                latency_ms: 0,
                reason: Some(e.to_string()),
                request: attempt.request,
                attempt: attempt.number,
                session: self.inner.session(),
            });
            TransportError::Denied(host)
        })
    }

    async fn send_once(
        &self,
        req: &OutboundRequest,
        rpc_method: Option<&str>,
        attempt: Attempt,
    ) -> Result<OutboundResponse, TransportError> {
        self.check(req, &req.url, rpc_method, attempt)?;
        let session = self.inner.session();
        let started = Instant::now();
        let result = self.inner.send(req.clone()).await;
        let (route, status, reason) = match &result {
            Ok(r) => (self.inner.kind().into(), Some(r.status.as_u16()), None),
            Err(e @ (TransportError::NotReady(_) | TransportError::Denied(_))) => {
                (Route::Blocked, None, Some(e.to_string()))
            }
            Err(e) => (self.inner.kind().into(), None, Some(e.to_string())),
        };
        self.record(NewFlow {
            flow: req.flow,
            host: req.url.host_str().unwrap_or("invalid").to_string(),
            rpc_method: rpc_method.map(str::to_string),
            route,
            status,
            latency_ms: started.elapsed().as_millis() as u64,
            reason,
            request: attempt.request,
            attempt: attempt.number,
            session,
        });
        result
    }

    fn record(&self, flow: NewFlow) {
        write(&self.audit, flow);
    }

    /// Asks the echo service which address it sees. The full address is returned to the
    /// caller; only the masked form is kept.
    pub async fn exit_ip(&self, echo: &Url) -> Result<IpAddr, TransportError> {
        let resp = self
            .send(OutboundRequest {
                flow: FlowClass::IpEcho,
                method: Method::GET,
                url: echo.clone(),
                headers: http::HeaderMap::new(),
                body: bytes::Bytes::new(),
            })
            .await?;
        let ip: IpAddr = std::str::from_utf8(&resp.body)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| TransportError::Io("echo service did not return an address".into()))?;
        *self.exit_ip.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((self.inner.session(), mask_ip(ip)));
        Ok(ip)
    }

    /// Result of the last `exit_ip` call in the current tunnel session.
    pub fn exit_ip_masked(&self) -> Option<String> {
        if !self.inner.readiness().is_ready() {
            return None;
        }
        let known = self.exit_ip.lock().unwrap_or_else(|e| e.into_inner());
        known
            .as_ref()
            .filter(|(session, _)| *session == self.inner.session())
            .map(|(_, ip)| ip.clone())
    }
}

#[async_trait]
impl Transport for Guard {
    fn kind(&self) -> TransportKind {
        self.inner.kind()
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        self.send_labeled(req, None).await
    }

    fn readiness(&self) -> Readiness {
        self.inner.readiness()
    }

    fn session(&self) -> u64 {
        self.inner.session()
    }

    fn suspect(&self, session: u64) {
        self.inner.suspect(session)
    }

    async fn shutdown(&self) {
        self.inner.shutdown().await
    }
}

/// Applies `mask_ip` to every address in a message, ports kept. Error texts from the SDK
/// can name the entry gateway.
pub fn mask_addresses(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let word = |c: char| c.is_ascii_hexdigit() || c == ':' || c == '.';
        let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
        if end == 0 {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        } else {
            out.push_str(&mask_word(&rest[..end]));
            rest = &rest[end..];
        }
    }
    out
}

/// `word` holds only hex digits, colons and dots.
fn mask_word(word: &str) -> String {
    let bare = word.trim_end_matches(['.', ':']);
    if let Ok(ip) = bare.parse::<std::net::Ipv6Addr>() {
        // "::" and paths such as "a::b" also parse.
        if word.contains(|c: char| c.is_ascii_digit()) {
            return mask_ip(IpAddr::V6(ip)) + &word[bare.len()..];
        }
    }
    if word.contains("::") && word.contains(|c: char| c.is_ascii_digit())
        || word.matches(':').count() >= 6
    {
        return "[masked]".into();
    }
    word.split(':').map(mask_v4).collect::<Vec<_>>().join(":")
}

/// Masks from the second number on in any run of four or more dotted numbers.
fn mask_v4(part: &str) -> String {
    let groups: Vec<_> = part.split('.').collect();
    let number = |g: &&str| !g.is_empty() && g.chars().all(|c| c.is_ascii_digit());
    match groups.windows(4).position(|w| {
        w[1..3].iter().all(number)
            && w[0].ends_with(|c: char| c.is_ascii_digit())
            && w[3].starts_with(|c: char| c.is_ascii_digit())
    }) {
        Some(at) => {
            let head = groups[..=at].join(".");
            let tail = groups[at + 4..].iter().map(|g| format!(".{g}"));
            format!("{head}.x.x.x{}", tail.collect::<String>())
        }
        None => part.to_string(),
    }
}

/// Keeps the first octet (or the first group for IPv6).
pub fn mask_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{}.x.x.x", v4.octets()[0]),
        IpAddr::V6(v6) => format!("{:x}::x", v6.segments()[0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_in_messages_are_masked() {
        for (text, want) in [
            (
                "dial 203.0.113.7:9000: refused",
                "dial 203.x.x.x:9000: refused",
            ),
            ("ws://203.0.113.7:9000/v1", "ws://203.x.x.x:9000/v1"),
            ("node:203.0.113.7.", "node:203.x.x.x."),
            ("ip203.0.113.7", "ip203.x.x.x"),
            ("(203.0.113.7, 198.51.100.2)", "(203.x.x.x, 198.x.x.x)"),
            ("to [2001:db8::7]:9000 failed", "to [2001::x]:9000 failed"),
            ("to 2001:db8:1:2:3:4:5:6: reset", "to 2001::x: reset"),
            ("node:2001:db8:1:2:3:4:5:6", "no[masked]"),
            ("mapped ::ffff:203.0.113.7", "mapped 0::x"),
            ("::ffff:203.0.113.7:9000", "[masked]"),
            ("fe80::1%eth0", "fe80::x%eth0"),
        ] {
            assert_eq!(mask_addresses(text), want);
        }
        for same in [
            "at 12:42:33 v4.0.0 after 20000 ms",
            "nym_sdk::face::Error: bad",
            "session ended: no replies for 15 s",
        ] {
            assert_eq!(mask_addresses(same), same);
        }
    }
}
