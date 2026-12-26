//! Live transport. DNS, TCP and TLS all run inside one smolmix tunnel.
//!
//! The Nym client itself has to reach the Nym API and its entry gateway over the normal
//! network before the tunnel exists, and stays connected to that gateway afterwards.

use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::{FuturesUnordered, StreamExt};
use hickory_proto::op::{Message, Query, ResponseCode};
use hickory_proto::rr::{Name, RData, RecordType};
use nym_smolmix::{Recipient, SmolmixError, Tunnel};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::time::timeout;

use super::http1::{exchange, Failure, Http, PoolKey};
use super::{
    EventSink, FlowClass, OutboundRequest, OutboundResponse, Readiness, SessionEvent, Transport,
    TransportError, TransportKind,
};
use crate::config::Config;
use crate::guard::mask_addresses;
use crate::policy::RoutePolicy;

const DNS_ATTEMPT: Duration = Duration::from_secs(5);
const DNS_ROUNDS: usize = 2;
const DNS_CACHE_MAX: Duration = Duration::from_secs(300);
/// Requests are waiting and nothing has arrived for this long: send DNS lookups. nym-sdk
/// skips a lost reply frame only when a later one comes in, so an answer also frees
/// whatever was held behind the gap.
const STALL_AFTER: Duration = Duration::from_secs(3);
const STALL_LOOKUPS: u32 = 4;
const STALL_LOOKUP: Duration = Duration::from_secs(3);
const STALL_TICK: Duration = Duration::from_secs(1);
const PROBE_LIMIT: Duration = Duration::from_secs(20);
const PROBE_HOSTS: usize = 3;
const PROBE_STAGGER: Duration = Duration::from_secs(4);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(15);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Prefix of the not-ready reason when the entry gateway grants no free bandwidth.
pub const BANDWIDTH_REFUSED: &str = "free bandwidth claim refused";

#[derive(Clone, Debug)]
pub struct NymOptions {
    pub policy: RoutePolicy,
    pub ipr: Option<Recipient>,
    pub dns_servers: Vec<SocketAddr>,
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    /// None turns the idle probe off.
    pub health_interval: Option<Duration>,
    pub max_concurrent: usize,
    /// A session is usable if a TLS handshake with any of these works. Tried in order.
    pub probe_hosts: Vec<ProbeHost>,
}

impl NymOptions {
    pub fn from_config(config: &Config) -> anyhow::Result<Self> {
        let policy = config.policy()?;
        let ipr = config
            .ipr_address
            .as_deref()
            .map(|a| a.parse::<Recipient>())
            .transpose()
            .map_err(|e| anyhow::anyhow!("ipr_address: {e}"))?;
        let probe_hosts = probe_hosts(config);
        anyhow::ensure!(!probe_hosts.is_empty(), "no read upstream configured");
        Ok(Self {
            policy,
            ipr,
            dns_servers: config.mixnet_dns_servers.clone(),
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            connect_timeout: Duration::from_millis(config.tunnel_connect_timeout_ms),
            health_interval: (config.health_check_interval_s > 0)
                .then(|| Duration::from_secs(config.health_check_interval_s)),
            max_concurrent: config.max_concurrent_requests,
            probe_hosts,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProbeHost {
    pub name: String,
    pub port: u16,
}

/// Read upstreams to check sessions with. A new operator counts most, then a new network,
/// then the order in the config.
fn probe_hosts(config: &Config) -> Vec<ProbeHost> {
    let mut left: Vec<(&str, ProbeHost)> = Vec::new();
    for (network, n) in &config.networks {
        for url in &n.read_rpcs {
            if let Some(name) = url.host_str() {
                let port = url.port_or_known_default().unwrap_or(443);
                let name = name.to_string();
                left.push((network, ProbeHost { name, port }));
            }
        }
    }
    let mut picked: Vec<(&str, ProbeHost)> = Vec::new();
    while picked.len() < PROBE_HOSTS {
        left.retain(|(_, h)| picked.iter().all(|(_, p)| p.name != h.name));
        let best = (0..left.len()).min_by_key(|&i| {
            let (network, host) = &left[i];
            let operator = operator(&host.name);
            (
                picked
                    .iter()
                    .any(|(_, p)| self::operator(&p.name) == operator),
                picked.iter().any(|(n, _)| n == network),
            )
        });
        match best {
            Some(i) => picked.push(left.remove(i)),
            None => break,
        }
    }
    picked.into_iter().map(|(_, h)| h).collect()
}

/// The last two labels. Good enough to order hosts by.
fn operator(host: &str) -> &str {
    match host.rmatch_indices('.').nth(1) {
        Some((at, _)) => &host[at + 1..],
        None => host,
    }
}

/// Ok as soon as one item passes. The next one starts when an earlier one fails or takes
/// longer than PROBE_STAGGER, so one dead upstream cannot decide the result.
async fn any_passes<T, F>(items: &[T], check: impl Fn(T) -> F) -> Result<(), TransportError>
where
    T: Clone,
    F: Future<Output = Result<(), TransportError>>,
{
    let work = async {
        let mut left = items.iter().cloned();
        let mut running = FuturesUnordered::new();
        let mut last = TransportError::Io("nothing to probe".into());
        loop {
            if let Some(item) = left.next() {
                running.push(check(item));
            } else if running.is_empty() {
                return Err(last);
            }
            tokio::select! {
                Some(done) = running.next() => match done {
                    Ok(()) => return Ok(()),
                    Err(e) => last = e,
                },
                _ = tokio::time::sleep(PROBE_STAGGER), if left.len() > 0 => {}
            }
        }
    };
    timeout(PROBE_LIMIT, work)
        .await
        .unwrap_or(Err(TransportError::Timeout(PROBE_LIMIT.as_millis() as u64)))
}

#[derive(Clone)]
struct State {
    readiness: Readiness,
    session: Option<Arc<Session>>,
}

/// One tunnel and everything learned through it. Connections, TLS tickets and DNS answers
/// are dropped with it, so a new exit cannot be tied to the previous one by them.
struct Session {
    id: u64,
    tunnel: Tunnel,
    since: Instant,
    http: Http,
    dns_cache: Mutex<HashMap<String, (Vec<Ipv4Addr>, Instant)>>,
    suspect: Notify,
    traffic: Arc<Traffic>,
    dead: watch::Sender<Option<String>>,
}

/// When something last came back, and whether anything is being waited for.
struct Traffic(Mutex<(tokio::time::Instant, usize)>);

impl Traffic {
    fn new() -> Self {
        Self(Mutex::new((tokio::time::Instant::now(), 0)))
    }

    fn received(&self) {
        lock(&self.0).0 = tokio::time::Instant::now();
    }

    fn wait(self: &Arc<Self>) -> Waiting {
        let mut t = lock(&self.0);
        if t.1 == 0 {
            t.0 = tokio::time::Instant::now();
        }
        t.1 += 1;
        Waiting(self.clone())
    }

    fn stalled(&self) -> bool {
        let t = lock(&self.0);
        t.1 > 0 && t.0.elapsed() >= STALL_AFTER
    }
}

struct Waiting(Arc<Traffic>);

impl Drop for Waiting {
    fn drop(&mut self) {
        lock(&self.0 .0).1 -= 1;
    }
}

struct Metered<S> {
    inner: S,
    traffic: Arc<Traffic>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Metered<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let done = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.traffic.received();
        }
        done
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Metered<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct Shared {
    opts: NymOptions,
    state: watch::Sender<State>,
    stop: watch::Sender<bool>,
    permits: Semaphore,
    events: EventSink,
    last_id: AtomicU64,
}

pub struct NymTransport {
    shared: Arc<Shared>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl NymTransport {
    /// Returns at once; the tunnel comes up in the background. Needs a tokio runtime.
    pub fn start(opts: NymOptions) -> Self {
        let shared = Arc::new(Shared {
            permits: Semaphore::new(opts.max_concurrent),
            opts,
            state: watch::Sender::new(State {
                readiness: Readiness::Connecting,
                session: None,
            }),
            stop: watch::Sender::new(false),
            events: EventSink::default(),
            last_id: AtomicU64::new(0),
        });
        let supervisor = tokio::spawn(supervise(shared.clone()));
        Self {
            shared,
            supervisor: Mutex::new(Some(supervisor)),
        }
    }
}

impl Drop for NymTransport {
    fn drop(&mut self) {
        self.shared.stop.send_replace(true);
    }
}

async fn supervise(shared: Arc<Shared>) {
    let mut stop = shared.stop.subscribe();
    let mut backoff = BACKOFF_MIN;
    loop {
        let started = Instant::now();
        let built = tokio::select! {
            _ = stop.wait_for(|s| *s) => break,
            r = bring_up(&shared) => r,
        };
        match built.map_err(|e| mask_addresses(&e)) {
            Ok(session) => {
                backoff = BACKOFF_MIN;
                shared.report(session.id, started, "session ready".into());
                shared.state.send_replace(State {
                    readiness: Readiness::Ready,
                    session: Some(session.clone()),
                });
                tracing::info!("tunnel ready");
                let reason = tokio::select! {
                    _ = stop.wait_for(|s| *s) => None,
                    r = watch_health(&shared, &session) => Some(mask_addresses(&r)),
                };
                let detail = reason.as_deref().unwrap_or("stopped");
                shared.set_down(detail);
                session.dead.send_replace(Some(detail.to_string()));
                if let Some(reason) = &reason {
                    tracing::warn!("session {} replaced: {reason}", session.id);
                    shared.report(
                        session.id,
                        session.since,
                        format!("session ended: {reason}"),
                    );
                }
                let closing = async move {
                    let _ = timeout(SHUTDOWN_LIMIT, session.tunnel.shutdown()).await;
                };
                if reason.is_none() {
                    closing.await;
                    break;
                }
                tokio::spawn(closing);
            }
            Err(reason) => {
                tracing::warn!("tunnel down: {reason}; next attempt in {backoff:?}");
                shared.report(0, started, format!("session failed to start: {reason}"));
                shared.set_down(&reason);
                tokio::select! {
                    _ = stop.wait_for(|s| *s) => break,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
    shared.set_down("stopped");
}

async fn bring_up(shared: &Shared) -> Result<Arc<Session>, String> {
    let limit = shared.opts.connect_timeout;
    let mut builder = Tunnel::builder();
    if let Some(ipr) = &shared.opts.ipr {
        builder = builder.ipr_address(*ipr);
    }
    let tunnel = timeout(limit, builder.build())
        .await
        .map_err(|_| format!("no tunnel after {} s", limit.as_secs()))?
        .map_err(|e| start_failure(&e))?;
    let session = Session {
        id: shared.last_id.fetch_add(1, Ordering::Relaxed) + 1,
        tunnel,
        since: Instant::now(),
        http: Http::new().map_err(|e| e.to_string())?,
        dns_cache: Mutex::new(HashMap::new()),
        suspect: Notify::new(),
        traffic: Arc::new(Traffic::new()),
        dead: watch::Sender::new(None),
    };
    if let Err(e) = session.probe(&shared.opts).await {
        tokio::spawn(async move {
            let _ = timeout(SHUTDOWN_LIMIT, session.tunnel.shutdown()).await;
        });
        return Err(format!("probe through a new session failed: {e}"));
    }
    Ok(Arc::new(session))
}

/// The SDK has no typed error for a refused free bandwidth claim, so the text is checked.
fn start_failure(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(e) = source {
        let next = e.to_string();
        if !text.contains(&next) {
            text = format!("{text}: {next}");
        }
        source = e.source();
    }
    let lower = text.to_ascii_lowercase();
    if ["bandwidth", "credential", "ticketbook"]
        .iter()
        .any(|w| lower.contains(w))
    {
        format!("{BANDWIDTH_REFUSED}: {text}")
    } else {
        text
    }
}

/// Returns why the session has to be replaced. smolmix has no liveness query, and a
/// session can stop delivering replies with no error at all.
async fn watch_health(shared: &Shared, session: &Session) -> String {
    watch(
        &session.suspect,
        shared.opts.health_interval,
        || session.probe(&shared.opts),
        || session.stall(&shared.opts),
    )
    .await
}

async fn watch<P, S>(
    suspect: &Notify,
    every: Option<Duration>,
    probe: impl Fn() -> P,
    stall: impl Fn() -> S,
) -> String
where
    P: Future<Output = Result<(), TransportError>>,
    S: Future<Output = ()>,
{
    loop {
        let idle = async {
            match every {
                Some(every) => tokio::time::sleep(every).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = suspect.notified() => {}
            _ = stall() => {
                let limit = STALL_AFTER + STALL_LOOKUPS * STALL_LOOKUP;
                return format!("no replies for {} s", limit.as_secs());
            }
            _ = idle => {}
        }
        if let Err(e) = probe().await {
            return format!("no replies: {e}");
        }
    }
}

#[async_trait]
impl Transport for NymTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Nym
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        let shared = &self.shared;
        shared
            .opts
            .policy
            .check(&req.url)
            .map_err(|e| TransportError::Denied(e.host().to_string()))?;
        let state = shared.state.borrow().clone();
        let Some(session) = state.session else {
            return Err(TransportError::NotReady(match state.readiness {
                Readiness::Down(reason) => reason,
                _ => "connecting".into(),
            }));
        };
        let mut dead = session.dead.subscribe();
        let work = async {
            let _permit = shared
                .permits
                .acquire()
                .await
                .map_err(|_| TransportError::NotReady("stopped".into()))?;
            let _waiting = session.traffic.wait();
            session.request(&shared.opts, &req).await
        };
        let limit = shared.opts.request_timeout;
        let result = tokio::select! {
            r = timeout(limit, work) => {
                r.unwrap_or(Err(TransportError::Timeout(limit.as_millis() as u64)))
            }
            _ = dead.wait_for(Option::is_some) => {
                return Err(TransportError::Io("session lost during the request".into()));
            }
        };
        match result {
            Err(TransportError::Timeout(ms)) => {
                session.suspect.notify_one();
                Err(TransportError::Timeout(ms))
            }
            Err(TransportError::Io(e)) => Err(TransportError::Io(mask_addresses(&e))),
            other => other,
        }
    }

    fn readiness(&self) -> Readiness {
        self.shared.state.borrow().readiness.clone()
    }

    /// 0 while there is none.
    fn session(&self) -> u64 {
        self.shared
            .state
            .borrow()
            .session
            .as_ref()
            .map_or(0, |s| s.id)
    }

    fn suspect(&self, session: u64) {
        let current = self.shared.state.borrow().session.clone();
        if let Some(current) = current.filter(|s| s.id == session) {
            current.suspect.notify_one();
        }
    }

    fn events(&self) -> Option<&EventSink> {
        Some(&self.shared.events)
    }

    async fn shutdown(&self) {
        self.shared.stop.send_replace(true);
        let handle = lock(&self.supervisor).take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

impl Shared {
    fn set_down(&self, reason: &str) {
        self.state.send_replace(State {
            readiness: Readiness::Down(reason.to_string()),
            session: None,
        });
    }

    fn report(&self, session: u64, since: Instant, detail: String) {
        self.events.emit(SessionEvent {
            session,
            elapsed_ms: since.elapsed().as_millis() as u64,
            detail,
        });
    }
}

impl Session {
    async fn connect(
        &self,
        to: SocketAddr,
    ) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + 'static, SmolmixError> {
        let inner = self.tunnel.tcp_connect(to).await?;
        self.traffic.received();
        Ok(Metered {
            inner,
            traffic: self.traffic.clone(),
        })
    }

    async fn stall(&self, opts: &NymOptions) {
        loop {
            tokio::time::sleep(STALL_TICK).await;
            if self.traffic.stalled() && !self.answers(opts).await {
                return;
            }
        }
    }

    /// False if neither the lookups nor any open request gets anything back. A slow
    /// upstream also stalls a request, and that is no reason to change the exit.
    async fn answers(&self, opts: &NymOptions) -> bool {
        let servers = opts.dns_servers.iter().cycle();
        let hosts = opts.probe_hosts.iter().cycle();
        for (server, host) in servers.zip(hosts).take(STALL_LOOKUPS as usize) {
            // An error code is a reply too.
            let lookup = ask(&self.tunnel, *server, &host.name);
            if let Ok(Ok(_)) = timeout(STALL_LOOKUP, lookup).await {
                self.traffic.received();
            }
            if !self.traffic.stalled() {
                return true;
            }
        }
        false
    }

    async fn probe(&self, opts: &NymOptions) -> Result<(), TransportError> {
        any_passes(&opts.probe_hosts, |host| self.probe_one(opts, host)).await
    }

    /// DNS, TCP and a TLS handshake. DNS alone is too weak: sessions were seen to answer
    /// one lookup and then nothing. The connection is kept for reads.
    async fn probe_one(&self, opts: &NymOptions, host: ProbeHost) -> Result<(), TransportError> {
        let (addrs, _) = resolve(&self.tunnel, &opts.dns_servers, &host.name).await?;
        let ip = addrs
            .first()
            .ok_or_else(|| TransportError::Io("dns: no address".into()))?;
        let stream = self
            .connect((*ip, host.port).into())
            .await
            .map_err(|e| TransportError::Io(format!("connect: {e}")))?;
        let key = PoolKey::new(&host.name, FlowClass::RpcRead);
        let sender = self.http.open(&key, stream).await?;
        self.http.checkin(key, sender);
        Ok(())
    }

    async fn request(
        &self,
        opts: &NymOptions,
        req: &OutboundRequest,
    ) -> Result<OutboundResponse, TransportError> {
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
        let addrs = self.lookup(opts, host).await?;
        let port = req.url.port_or_known_default().unwrap_or(443);
        let mut last = TransportError::Io("no address to connect to".into());
        for ip in addrs.iter().take(2) {
            match self.connect((*ip, port).into()).await {
                Ok(stream) => {
                    let mut sender = self.http.open(&key, stream).await?;
                    return match exchange(&mut sender, req).await {
                        Ok(resp) => {
                            self.http.checkin(key, sender);
                            Ok(resp)
                        }
                        Err(Failure::Unsent) => {
                            Err(TransportError::Io("connection closed early".into()))
                        }
                        Err(Failure::Other(e)) => Err(e),
                    };
                }
                Err(e) => last = TransportError::Io(format!("connect: {e}")),
            }
        }
        lock(&self.dns_cache).remove(host);
        Err(last)
    }

    async fn lookup(&self, opts: &NymOptions, host: &str) -> Result<Vec<Ipv4Addr>, TransportError> {
        if let Some((addrs, until)) = lock(&self.dns_cache).get(host) {
            if *until > Instant::now() {
                return Ok(addrs.clone());
            }
        }
        let (addrs, ttl) = resolve(&self.tunnel, &opts.dns_servers, host).await?;
        lock(&self.dns_cache).insert(
            host.to_string(),
            (addrs.clone(), Instant::now() + ttl.min(DNS_CACHE_MAX)),
        );
        Ok(addrs)
    }
}

/// A lookup over the tunnel's UDP. IPv4 only, as the tunnel stack has no IPv6 address.
async fn resolve(
    tunnel: &Tunnel,
    servers: &[SocketAddr],
    host: &str,
) -> Result<(Vec<Ipv4Addr>, Duration), TransportError> {
    let mut last = TransportError::Io("dns: no server configured".into());
    for server in std::iter::repeat_n(servers, DNS_ROUNDS).flatten() {
        match timeout(DNS_ATTEMPT, query(tunnel, *server, host)).await {
            Ok(Ok(found)) => return Ok(found),
            Ok(Err(e)) => last = e,
            Err(_) => last = TransportError::Io(format!("dns: no answer for {host}")),
        }
    }
    Err(last)
}

async fn query(
    tunnel: &Tunnel,
    server: SocketAddr,
    host: &str,
) -> Result<(Vec<Ipv4Addr>, Duration), TransportError> {
    ask(tunnel, server, host)
        .await?
        .map_err(|e| TransportError::Io(format!("dns: {e}")))
}

/// Ok for any reply that matches the query, error codes included.
async fn ask(tunnel: &Tunnel, server: SocketAddr, host: &str) -> Result<Answer, TransportError> {
    let io = |e: String| TransportError::Io(format!("dns: {e}"));
    let id: u16 = rand::random();
    let packet = encode_query(id, host).map_err(io)?;
    let udp = tunnel.udp_socket().await.map_err(|e| io(e.to_string()))?;
    udp.send_to(&packet, server)
        .await
        .map_err(|e| io(e.to_string()))?;
    let mut buf = vec![0u8; 4096];
    loop {
        let (n, from) = udp
            .recv_from(&mut buf)
            .await
            .map_err(|e| io(e.to_string()))?;
        if from != server {
            continue;
        }
        if let Some(answer) = decode_answer(id, host, &buf[..n]) {
            return Ok(answer);
        }
    }
}

fn encode_query(id: u16, host: &str) -> Result<Vec<u8>, String> {
    let mut name = Name::from_ascii(host).map_err(|e| e.to_string())?;
    name.set_fqdn(true);
    let mut msg = Message::new();
    msg.set_id(id).set_recursion_desired(true);
    msg.add_query(Query::query(name, RecordType::A));
    msg.to_vec().map_err(|e| e.to_string())
}

type Answer = Result<(Vec<Ipv4Addr>, Duration), String>;

/// None means the packet does not belong to this query and should be skipped.
fn decode_answer(id: u16, host: &str, packet: &[u8]) -> Option<Answer> {
    let msg = Message::from_vec(packet).ok()?;
    let mut name = Name::from_ascii(host).ok()?;
    name.set_fqdn(true);
    if msg.id() != id || msg.queries().first().map(Query::name) != Some(&name) {
        return None;
    }
    if msg.response_code() != ResponseCode::NoError {
        return Some(Err(format!("{host}: {}", msg.response_code())));
    }
    let mut ttl = u32::MAX;
    let mut addrs = Vec::new();
    for record in msg.answers() {
        if let RData::A(a) = record.data() {
            if is_public(a.0) {
                addrs.push(a.0);
                ttl = ttl.min(record.ttl());
            }
        }
    }
    Some(if addrs.is_empty() {
        Err(format!("{host}: no usable A record"))
    } else {
        Ok((addrs, Duration::from_secs(ttl.into())))
    })
}

fn is_public(ip: Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::op::MessageType;
    use hickory_proto::rr::{rdata::A, Record};

    fn reply(id: u16, host: &str, code: ResponseCode, ips: &[[u8; 4]]) -> Vec<u8> {
        let mut msg = Message::from_vec(&encode_query(id, host).unwrap()).unwrap();
        msg.set_message_type(MessageType::Response)
            .set_response_code(code);
        for ip in ips {
            msg.add_answer(Record::from_rdata(
                Name::from_ascii(format!("{host}.")).unwrap(),
                60,
                RData::A(A((*ip).into())),
            ));
        }
        msg.to_vec().unwrap()
    }

    #[test]
    fn dns_answers() {
        let ok = reply(7, "a.test", ResponseCode::NoError, &[[8, 8, 4, 4]]);
        let (addrs, ttl) = decode_answer(7, "a.test", &ok).unwrap().unwrap();
        assert_eq!(addrs, [Ipv4Addr::new(8, 8, 4, 4)]);
        assert_eq!(ttl.as_secs(), 60);
        assert!(decode_answer(8, "a.test", &ok).is_none());
        assert!(decode_answer(7, "b.test", &ok).is_none());
        assert!(decode_answer(7, "a.test", b"junk").is_none());
    }

    #[test]
    fn dns_failures_are_errors() {
        let nx = reply(7, "a.test", ResponseCode::NXDomain, &[]);
        // Some: it matches the query, so it proves delivery.
        assert!(decode_answer(7, "a.test", &nx).unwrap().is_err());
        let private = reply(
            7,
            "a.test",
            ResponseCode::NoError,
            &[[127, 0, 0, 1], [10, 0, 0, 1]],
        );
        assert!(decode_answer(7, "a.test", &private).unwrap().is_err());
    }

    #[test]
    fn probe_hosts_cover_operators_then_networks() {
        let text = include_str!("../../../../nym-bsc.example.yaml");
        let mut config = Config::from_yaml(text).unwrap();
        let names = |c: &Config| -> Vec<_> { probe_hosts(c).into_iter().map(|h| h.name).collect() };
        assert_eq!(
            names(&config),
            [
                "bsc-dataseed.bnbchain.org",
                "bsc-dataseed.defibit.io",
                "bsc-testnet-dataseed.bnbchain.org"
            ]
        );
        let policy = config.policy().unwrap();
        for host in probe_hosts(&config) {
            let url = format!("https://{}:{}/", host.name, host.port);
            policy.check(&url.parse().unwrap()).unwrap();
        }
        config.networks.retain(|name, _| name == "bsc-testnet");
        assert_eq!(names(&config), ["bsc-testnet-dataseed.bnbchain.org"]);
    }

    #[derive(Clone, Copy)]
    enum Host {
        Works,
        Refuses,
        Stalls,
    }

    async fn visit(host: Host) -> Result<(), TransportError> {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match host {
            Host::Works => Ok(()),
            Host::Refuses => Err(TransportError::Io("refused".into())),
            Host::Stalls => std::future::pending().await,
        }
    }

    /// Runs the session watcher over these hosts. None means the session was kept.
    async fn after_suspicion(hosts: &[Host]) -> Option<String> {
        let suspect = Notify::new();
        suspect.notify_one();
        let watching = watch(
            &suspect,
            None,
            || any_passes(hosts, visit),
            std::future::pending::<()>,
        );
        timeout(Duration::from_secs(60), watching).await.ok()
    }

    #[tokio::test(start_paused = true)]
    async fn one_working_probe_host_keeps_the_session() {
        use Host::*;
        for (hosts, seconds) in [
            (vec![Works, Works], 1),
            (vec![Refuses, Works], 2),
            (vec![Stalls, Works], 5),
            (vec![Stalls, Refuses, Works], 6),
            (vec![Stalls, Stalls, Works], 9),
        ] {
            let started = tokio::time::Instant::now();
            any_passes(&hosts, visit).await.unwrap();
            assert_eq!(started.elapsed().as_secs(), seconds);
            assert_eq!(after_suspicion(&hosts).await, None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_is_replaced_when_every_probe_host_fails() {
        use Host::*;
        for (hosts, seconds) in [
            (vec![Refuses, Refuses, Refuses], 3),
            (vec![Stalls, Refuses, Stalls], 20),
            (vec![Stalls], 20),
        ] {
            let started = tokio::time::Instant::now();
            let reason = after_suspicion(&hosts).await.unwrap();
            assert!(reason.starts_with("no replies"), "{reason}");
            assert_eq!(started.elapsed().as_secs(), seconds);
        }
    }

    #[test]
    fn refused_bandwidth_has_its_own_reason() {
        let refused = std::io::Error::other("gateway: only accepting bandwidth credentials");
        assert!(start_failure(&refused).starts_with(BANDWIDTH_REFUSED));
        let other = std::io::Error::other("connection reset");
        assert_eq!(start_failure(&other), "connection reset");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_failed_check_ends_a_session() {
        let suspect = Notify::new();
        let checks = AtomicU64::new(0);
        let watching = watch(
            &suspect,
            None,
            || async {
                match checks.fetch_add(1, Ordering::Relaxed) {
                    0..=4 => Ok(()),
                    _ => Err(TransportError::Timeout(1)),
                }
            },
            std::future::pending::<()>,
        );
        tokio::pin!(watching);
        for n in 1..=5 {
            suspect.notify_one();
            let waited = timeout(Duration::from_secs(1), &mut watching).await;
            assert!(waited.is_err(), "ended after good check {n}");
            assert_eq!(checks.load(Ordering::Relaxed), n);
        }
        suspect.notify_one();
        assert!(watching.await.starts_with("no replies"));
    }

    #[tokio::test(start_paused = true)]
    async fn stall_needs_a_waiting_request_and_no_bytes() {
        let traffic = Arc::new(Traffic::new());
        let quiet = STALL_AFTER + Duration::from_secs(1);
        tokio::time::advance(quiet).await;
        assert!(!traffic.stalled(), "idle");

        let waiting = traffic.wait();
        assert!(!traffic.stalled(), "idle time counted");
        tokio::time::advance(quiet).await;
        assert!(traffic.stalled());

        let mut reader = Metered {
            inner: &b"x"[..],
            traffic: traffic.clone(),
        };
        let mut buf = [0u8; 1];
        tokio::io::AsyncReadExt::read_exact(&mut reader, &mut buf)
            .await
            .unwrap();
        assert!(!traffic.stalled(), "a byte arrived");

        tokio::time::advance(quiet).await;
        drop(waiting);
        assert!(!traffic.stalled(), "nothing waits");
    }
}
