use std::net::IpAddr;
use std::sync::Arc;

use anyhow::Result;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use serde_json::{json, Map, Value};
use tiny_keccak::{Hasher, Keccak};
use tokio::time::{Duration, Instant};
use url::Url;

use crate::audit::AuditLog;
use crate::config::{Config, Network};
use crate::guard::{Attempt, Guard};
use crate::logs;
use crate::transport::{
    wait_ready, FlowClass, OutboundRequest, Readiness, Transport, TransportError,
};

const MAX_BATCH: usize = 50;
/// Times the attempt number.
const RETRY_PAUSE: Duration = Duration::from_millis(300);
/// Node replies that mean the transaction is in the pool already.
const HAVE_IT: &[&str] = &["already known", "known transaction", "already imported"];

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("unknown network {0}")]
    UnknownNetwork(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("method {0} is refused: it would need a key held by the public node")]
    MethodRefused(&'static str),
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// No node confirmed the transaction, but at least one may have it, even if `detail`
    /// quotes a rejection. Look for the receipt of `tx_hash` before reusing the nonce.
    #[error("broadcast outcome unknown for {tx_hash}: {detail}")]
    BroadcastUnknown { tx_hash: String, detail: String },
    #[error("upstream {host}: {detail}")]
    Upstream { host: String, detail: String },
}

impl ProxyError {
    /// JSON-RPC error code used when this ends up inside a response body.
    pub fn code(&self) -> i64 {
        match self {
            Self::InvalidRequest(_) | Self::UnknownNetwork(_) => -32600,
            Self::MethodRefused(_) => -32601,
            Self::Transport(_) | Self::Upstream { .. } | Self::BroadcastUnknown { .. } => -32000,
        }
    }

    pub fn to_json(&self, id: Value) -> Value {
        let mut error = json!({"code": self.code(), "message": self.to_string()});
        if let Self::BroadcastUnknown { tx_hash, .. } = self {
            error["data"] = json!({"outcome": "unknown", "txHash": tx_hash});
        }
        json!({"jsonrpc": "2.0", "id": id, "error": error})
    }
}

/// JSON-RPC front end. Every request it makes goes through one `Guard`.
pub struct RpcProxy {
    config: Arc<Config>,
    guard: Guard,
}

struct Call {
    /// None marks a notification.
    id: Option<Value>,
    method: String,
    params: Value,
}

#[derive(PartialEq)]
enum Kind {
    Read,
    Broadcast,
    Logs,
}

impl Call {
    fn parse(value: &Value) -> Result<Self, ProxyError> {
        let bad = |m: &str| ProxyError::InvalidRequest(m.to_string());
        let obj = value.as_object().ok_or_else(|| bad("not an object"))?;
        let method = obj
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("missing method"))?;
        if method.is_empty()
            || method.len() > 64
            || !method
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(bad("malformed method name"));
        }
        let params = obj.get("params").cloned().unwrap_or_else(|| json!([]));
        if !(params.is_array() || params.is_object()) {
            return Err(bad("params must be an array or object"));
        }
        if let Some(id) = obj.get("id") {
            if !(id.is_null() || id.is_number() || id.is_string()) {
                return Err(bad("bad id"));
            }
        }
        for (prefix, name) in REFUSED {
            if method.starts_with(prefix) {
                return Err(ProxyError::MethodRefused(name));
            }
        }
        Ok(Self {
            id: obj.get("id").cloned(),
            method: method.to_string(),
            params,
        })
    }

    fn kind(&self) -> Kind {
        match self.method.as_str() {
            "eth_getLogs" => Kind::Logs,
            m if m.starts_with("eth_send") => Kind::Broadcast,
            _ => Kind::Read,
        }
    }

    /// Client ids are replaced so they cannot be used to recognise a client.
    fn upstream_body(&self, id: usize) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": self.method, "params": self.params})
    }

    /// Method name for the audit log. A client can put anything in the method field, an
    /// address included, so names outside this list are not stored.
    fn label(&self) -> &'static str {
        KNOWN
            .iter()
            .find(|m| **m == self.method)
            .copied()
            .unwrap_or("other")
    }

    fn respond(&self, answer: Result<Map<String, Value>, ProxyError>) -> Value {
        let id = self.id.clone().unwrap_or(Value::Null);
        match answer {
            Ok(mut body) => {
                body.insert("jsonrpc".into(), "2.0".into());
                body.insert("id".into(), id);
                Value::Object(body)
            }
            Err(e) => e.to_json(id),
        }
    }
}

const REFUSED: &[(&str, &str)] = &[
    ("personal_", "personal_*"),
    ("admin_", "admin_*"),
    ("miner_", "miner_*"),
    ("eth_sign", "eth_sign*"),
    ("eth_sendTransaction", "eth_sendTransaction"),
];

const KNOWN: &[&str] = &[
    "eth_accounts",
    "eth_blobBaseFee",
    "eth_blockNumber",
    "eth_call",
    "eth_chainId",
    "eth_createAccessList",
    "eth_estimateGas",
    "eth_feeHistory",
    "eth_gasPrice",
    "eth_getBalance",
    "eth_getBlockByHash",
    "eth_getBlockByNumber",
    "eth_getBlockReceipts",
    "eth_getBlockTransactionCountByHash",
    "eth_getBlockTransactionCountByNumber",
    "eth_getCode",
    "eth_getLogs",
    "eth_getProof",
    "eth_getStorageAt",
    "eth_getTransactionByBlockHashAndIndex",
    "eth_getTransactionByBlockNumberAndIndex",
    "eth_getTransactionByHash",
    "eth_getTransactionCount",
    "eth_getTransactionReceipt",
    "eth_maxPriorityFeePerGas",
    "eth_sendRawTransaction",
    "eth_syncing",
    "net_listening",
    "net_peerCount",
    "net_version",
    "web3_clientVersion",
    "web3_sha3",
];

impl RpcProxy {
    pub fn new(
        config: Arc<Config>,
        transport: Arc<dyn Transport>,
        audit: Arc<AuditLog>,
    ) -> Result<Self> {
        config.validate()?;
        let guard = Guard::new(transport, config.policy()?, audit);
        Ok(Self { config, guard })
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    /// The transport to use for any request that is not JSON-RPC.
    pub fn guard(&self) -> &Guard {
        &self.guard
    }

    pub fn readiness(&self) -> Readiness {
        self.guard.readiness()
    }

    pub async fn exit_ip(&self) -> Result<IpAddr, TransportError> {
        self.guard.exit_ip(&self.config.ip_echo_url).await
    }

    /// Handles a single request or a batch. Error objects from the upstream come back
    /// inside `Ok`. For a batch, failures are reported per entry. A body made only of
    /// notifications returns `Value::Null`.
    ///
    /// Reads may be retried on other upstreams and exits. A broadcast is retried only with
    /// the same raw bytes. Anything short of an accepted hash is `BroadcastUnknown`, unless
    /// nothing was sent.
    pub async fn call(&self, network: &str, body: Value) -> Result<Value, ProxyError> {
        let net = self
            .config
            .networks
            .get(network)
            .ok_or_else(|| ProxyError::UnknownNetwork(network.to_string()))?;
        match body {
            Value::Array(entries) => self.batch(net, entries).await,
            single => {
                let call = Call::parse(&single)?;
                let answer = self.one(net, &call).await?;
                Ok(if call.id.is_some() {
                    call.respond(Ok(answer))
                } else {
                    Value::Null
                })
            }
        }
    }

    async fn batch(&self, net: &Network, entries: Vec<Value>) -> Result<Value, ProxyError> {
        if entries.is_empty() || entries.len() > MAX_BATCH {
            return Err(ProxyError::InvalidRequest(format!(
                "a batch must have 1 to {MAX_BATCH} entries"
            )));
        }
        let mut out: Vec<Option<Value>> = vec![None; entries.len()];
        let mut calls = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            match Call::parse(entry) {
                Ok(call) => calls.push((i, call)),
                Err(e) => {
                    let id = entry.get("id").cloned().unwrap_or(Value::Null);
                    out[i] = Some(e.to_json(id));
                }
            }
        }
        let (reads, others): (Vec<_>, Vec<_>) =
            calls.into_iter().partition(|(_, c)| c.kind() == Kind::Read);
        let reads_done = self.read_group(net, reads);
        // In order, because one account may have several nonces in the batch.
        let others_done = async {
            let mut done = Vec::new();
            for (i, call) in others {
                let answer = self.one(net, &call).await;
                done.push((i, call, answer));
            }
            done
        };
        let (a, b) = tokio::join!(reads_done, others_done);
        for (i, call, answer) in a.into_iter().chain(b) {
            if call.id.is_some() {
                out[i] = Some(call.respond(answer));
            }
        }
        let out: Vec<Value> = out.into_iter().flatten().collect();
        Ok(if out.is_empty() {
            Value::Null
        } else {
            Value::Array(out)
        })
    }

    async fn read_group(&self, net: &Network, calls: Vec<(usize, Call)>) -> Vec<Answered> {
        if calls.len() < 2 {
            let mut done = Vec::new();
            for (i, call) in calls {
                let answer = self.one(net, &call).await;
                done.push((i, call, answer));
            }
            return done;
        }
        let bodies = calls.iter().enumerate();
        let body = Value::Array(bodies.map(|(n, (_, c))| c.upstream_body(n)).collect());
        let sent = self
            .post_any(&net.read_rpcs, FlowClass::RpcRead, "batch", &body)
            .await;
        match sent {
            Ok((host, Value::Array(replies))) => calls
                .into_iter()
                .enumerate()
                .map(|(n, (i, call))| {
                    let reply = replies.iter().find(|r| r["id"].as_u64() == Some(n as u64));
                    let answer = match reply {
                        Some(r) => answer_body(&host, r.clone()),
                        None => Err(upstream(&host, "no answer for this batch entry")),
                    };
                    (i, call, answer)
                })
                .collect(),
            Ok((host, _)) => calls
                .into_iter()
                .map(|(i, c)| {
                    (
                        i,
                        c,
                        Err(upstream(&host, "batch was not answered as a batch")),
                    )
                })
                .collect(),
            Err(e) => {
                let detail = Shared::from(&e);
                calls
                    .into_iter()
                    .map(|(i, c)| (i, c, Err(detail.to_error())))
                    .collect()
            }
        }
    }

    async fn one(&self, net: &Network, call: &Call) -> Result<Map<String, Value>, ProxyError> {
        match call.kind() {
            Kind::Read => {
                self.read(&net.read_rpcs, FlowClass::RpcRead, call.label(), call)
                    .await
            }
            Kind::Logs => self.get_logs(net, call).await,
            Kind::Broadcast => self.broadcast(net, call).await,
        }
    }

    async fn read(
        &self,
        pool: &[Url],
        flow: FlowClass,
        label: &str,
        call: &Call,
    ) -> Result<Map<String, Value>, ProxyError> {
        let (host, reply) = self
            .post_any(pool, flow, label, &call.upstream_body(1))
            .await?;
        answer_body(&host, reply)
    }

    async fn broadcast(
        &self,
        net: &Network,
        call: &Call,
    ) -> Result<Map<String, Value>, ProxyError> {
        let tx_hash = tx_hash(&call.params)?;
        if self.guard.readiness().is_ready() {
            tokio::time::sleep(logs::broadcast_delay(&self.config.swizzle)).await;
        }
        let pool = &net.broadcast_rpcs;
        let first = rand::random_range(0..pool.len());
        let body = Bytes::from(call.upstream_body(1).to_string());
        let unknown = |detail: String| ProxyError::BroadcastUnknown {
            tx_hash: tx_hash.clone(),
            detail,
        };
        let deadline = self.deadline();
        let mut attempt = Attempt::first();
        loop {
            let url = &pool[(first + attempt.number as usize - 1) % pool.len()];
            let session = self.guard.session();
            let sent = self
                .post(url, FlowClass::RpcBroadcast, call.label(), &body, attempt)
                .await
                .and_then(|reply| answer_body(url.host_str().unwrap_or_default(), reply));
            let error = match sent {
                Ok(answer) if answer.get("result").is_some_and(|r| *r == tx_hash.as_str()) => {
                    return Ok(answer)
                }
                Ok(answer) => {
                    let Some(error) = answer.get("error") else {
                        return Err(unknown("upstream returned a different hash".into()));
                    };
                    let message = error["message"].as_str().unwrap_or_default();
                    let lower = message.to_ascii_lowercase();
                    if HAVE_IT.iter().any(|m| lower.contains(m)) {
                        return Ok(Map::from_iter([("result".into(), tx_hash.into())]));
                    }
                    // Not proof of a rejection: a node can pass the transaction on and
                    // still answer with an error.
                    let code = error["code"].as_i64().unwrap_or_default();
                    return Err(unknown(format!("upstream answered {code}: {message}")));
                }
                Err(e) => e,
            };
            match &error {
                ProxyError::Transport(TransportError::NotReady(_)) if attempt.number == 1 => {
                    return Err(error)
                }
                ProxyError::Transport(TransportError::Denied(_)) => {
                    return Err(unknown(error.to_string()))
                }
                ProxyError::Transport(_) => self.guard.suspect(session),
                _ => {}
            }
            if !self.may_retry(attempt, deadline).await {
                return Err(unknown(error.to_string()));
            }
            attempt = attempt.next();
        }
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.config.total_deadline_ms)
    }

    /// Waits for a usable session. False when another attempt could overrun the deadline.
    async fn may_retry(&self, done: Attempt, deadline: Instant) -> bool {
        let last_start = deadline - Duration::from_millis(self.config.request_timeout_ms);
        let left = last_start.saturating_duration_since(Instant::now());
        let pause = RETRY_PAUSE * done.number;
        if done.number >= self.config.max_attempts || left <= pause {
            return false;
        }
        tokio::time::sleep(pause).await;
        wait_ready(&self.guard, left - pause).await.is_ok()
    }

    async fn get_logs(&self, net: &Network, call: &Call) -> Result<Map<String, Value>, ProxyError> {
        let pool = net.log_pool();
        let flow = FlowClass::LogScan;
        let filter = call.params.get(0).and_then(Value::as_object);
        let Some(filter) = filter.filter(|f| !f.contains_key("blockHash")) else {
            return self.read(pool, flow, "eth_getLogs", call).await;
        };
        let from = Bound::parse(filter.get("fromBlock"))?;
        let to = Bound::parse(filter.get("toBlock"))?;
        let head = if from == Bound::Latest || to == Bound::Latest {
            let ask = Call {
                id: None,
                method: "eth_blockNumber".into(),
                params: json!([]),
            };
            let reply = self.read(pool, flow, "eth_blockNumber", &ask).await?;
            match reply.get("result").and_then(logs::quantity) {
                Some(n) => n,
                None => return Ok(reply),
            }
        } else {
            0
        };
        let (from, to) = (from.at(head), to.at(head));
        if to == u64::MAX {
            return Err(ProxyError::InvalidRequest("toBlock is out of range".into()));
        }
        if from > to {
            return Err(ProxyError::InvalidRequest(
                "fromBlock is above toBlock".into(),
            ));
        }
        let swizzle = &self.config.swizzle;
        if to - from >= swizzle.log_max_blocks {
            return Err(ProxyError::InvalidRequest(format!(
                "eth_getLogs is limited to {} blocks per call",
                swizzle.log_max_blocks
            )));
        }

        let chunks = futures::stream::iter(logs::log_plan(swizzle, from, to))
            .map(|(start, end)| {
                let mut filter = filter.clone();
                filter.insert("fromBlock".into(), format!("{start:#x}").into());
                filter.insert("toBlock".into(), format!("{:#x}", end - 1).into());
                async move {
                    let chunk = Call {
                        id: None,
                        method: "eth_getLogs".into(),
                        params: json!([filter]),
                    };
                    let mut reply = self
                        .read(pool, flow, "eth_getLogs", &chunk)
                        .await
                        .map_err(ChunkStop::Failed)?;
                    match reply.remove("result") {
                        Some(Value::Array(logs)) => Ok(logs),
                        Some(_) => Err(ChunkStop::Failed(ProxyError::InvalidRequest(
                            "upstream returned no log list".into(),
                        ))),
                        None => Err(ChunkStop::Refused(reply)),
                    }
                }
            })
            .buffer_unordered(swizzle.log_range_concurrency)
            .try_collect::<Vec<_>>()
            .await;
        let chunks = match chunks {
            Ok(c) => c,
            Err(ChunkStop::Refused(reply)) => return Ok(reply),
            Err(ChunkStop::Failed(e)) => return Err(e),
        };
        let merged = logs::merge(chunks, from, to)
            .map_err(|e| upstream(pool[0].host_str().unwrap_or_default(), &e.to_string()))?;
        Ok(Map::from_iter([(
            "result".to_string(),
            Value::Array(merged),
        )]))
    }

    /// Cycles through the pool. Once every upstream has failed on this exit, asks for a
    /// check of the tunnel.
    async fn post_any(
        &self,
        pool: &[Url],
        flow: FlowClass,
        label: &str,
        body: &Value,
    ) -> Result<(String, Value), ProxyError> {
        let body = Bytes::from(body.to_string());
        let deadline = self.deadline();
        let mut attempt = Attempt::first();
        loop {
            let tried = attempt.number as usize;
            let url = &pool[(tried - 1) % pool.len()];
            let session = self.guard.session();
            let error = match self.post(url, flow, label, &body, attempt).await {
                Ok(v) => return Ok((url.host_str().unwrap_or_default().to_string(), v)),
                Err(e) => e,
            };
            let pool_done = tried.is_multiple_of(pool.len());
            let give_up = match &error {
                ProxyError::Transport(TransportError::NotReady(_)) => tried == 1,
                ProxyError::Transport(TransportError::Denied(_)) => true,
                ProxyError::Transport(_) => {
                    if pool_done {
                        self.guard.suspect(session);
                    }
                    false
                }
                // The upstream did answer, so a new exit is unlikely to change it.
                _ => pool_done,
            };
            if give_up || !self.may_retry(attempt, deadline).await {
                return Err(error);
            }
            attempt = attempt.next();
        }
    }

    async fn post(
        &self,
        url: &Url,
        flow: FlowClass,
        label: &str,
        body: &Bytes,
        attempt: Attempt,
    ) -> Result<Value, ProxyError> {
        let mut headers = HeaderMap::new();
        let json = HeaderValue::from_static("application/json");
        headers.insert(header::CONTENT_TYPE, json.clone());
        headers.insert(header::ACCEPT, json);
        let resp = self
            .guard
            .send_attempt(
                OutboundRequest {
                    flow,
                    method: Method::POST,
                    url: url.clone(),
                    headers,
                    body: body.clone(),
                },
                Some(label),
                attempt,
            )
            .await?;
        let host = url.host_str().unwrap_or_default();
        match serde_json::from_slice::<Value>(&resp.body) {
            // Some nodes answer 4xx with a normal JSON-RPC error object.
            Ok(v) if resp.status == StatusCode::OK || v.get("error").is_some() => Ok(v),
            _ if resp.status != StatusCode::OK => Err(upstream(
                host,
                &format!("http status {}", resp.status.as_u16()),
            )),
            _ => Err(upstream(host, "response is not json")),
        }
    }
}

type Answered = (usize, Call, Result<Map<String, Value>, ProxyError>);

enum ChunkStop {
    Refused(Map<String, Value>),
    Failed(ProxyError),
}

/// One upstream failure reported for every entry of a batch.
enum Shared {
    NotReady(String),
    Text(String),
}

impl From<&ProxyError> for Shared {
    fn from(e: &ProxyError) -> Self {
        match e {
            ProxyError::Transport(TransportError::NotReady(r)) => Self::NotReady(r.clone()),
            other => Self::Text(other.to_string()),
        }
    }
}

impl Shared {
    fn to_error(&self) -> ProxyError {
        ProxyError::Transport(match self {
            Self::NotReady(r) => TransportError::NotReady(r.clone()),
            Self::Text(t) => TransportError::Io(t.clone()),
        })
    }
}

#[derive(PartialEq)]
enum Bound {
    Latest,
    At(u64),
}

impl Bound {
    fn parse(v: Option<&Value>) -> Result<Self, ProxyError> {
        match v {
            None | Some(Value::Null) => Ok(Self::Latest),
            Some(v) if v == "latest" => Ok(Self::Latest),
            Some(v) if v == "earliest" => Ok(Self::At(0)),
            Some(v) => logs::quantity(v).map(Self::At).ok_or_else(|| {
                ProxyError::InvalidRequest(
                    "fromBlock and toBlock must be hex numbers, earliest or latest".into(),
                )
            }),
        }
    }

    fn at(&self, head: u64) -> u64 {
        match self {
            Self::Latest => head,
            Self::At(n) => *n,
        }
    }
}

fn upstream(host: &str, detail: &str) -> ProxyError {
    ProxyError::Upstream {
        host: host.to_string(),
        detail: detail.to_string(),
    }
}

fn tx_hash(params: &Value) -> Result<String, ProxyError> {
    let raw = params
        .get(0)
        .and_then(Value::as_str)
        .and_then(|s| s.strip_prefix("0x"))
        .and_then(|s| hex::decode(s).ok())
        .filter(|b| !b.is_empty())
        .ok_or_else(|| ProxyError::InvalidRequest("raw transaction is not 0x hex".into()))?;
    let mut hash = [0u8; 32];
    let mut keccak = Keccak::v256();
    keccak.update(&raw);
    keccak.finalize(&mut hash);
    Ok(format!("0x{}", hex::encode(hash)))
}

/// Keeps only `result` or `error` of an upstream reply.
fn answer_body(host: &str, reply: Value) -> Result<Map<String, Value>, ProxyError> {
    let Value::Object(mut obj) = reply else {
        return Err(upstream(host, "reply is not a json-rpc object"));
    };
    let mut out = Map::new();
    for key in ["error", "result"] {
        match obj.remove(key) {
            Some(v) if key == "result" || !v.is_null() => {
                out.insert(key.to_string(), v);
                return Ok(out);
            }
            _ => {}
        }
    }
    Err(upstream(host, "reply has neither result nor error"))
}
