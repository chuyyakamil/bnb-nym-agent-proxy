//! In-process stand-in for tests and offline demos. Opens no sockets. Its timings come
//! from the model below and say nothing about the live mixnet.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tiny_keccak::{Hasher, Keccak};

use super::{
    FlowClass, OutboundRequest, OutboundResponse, Readiness, Transport, TransportError,
    TransportKind,
};
use crate::config::Config;

const LOG_LIMIT: usize = 1000;
const HEAD_BLOCK: u64 = 5_000_000;

pub type Upstream = Arc<dyn Fn(&OutboundRequest) -> OutboundResponse + Send + Sync>;

#[derive(Clone, Debug)]
pub struct SimOptions {
    pub seed: u64,
    /// Entry gateway, three mix nodes, exit gateway.
    pub hops: u32,
    pub link_delay: Duration,
    /// Mean of the exponential wait added at each hop.
    pub mix_delay_mean: Duration,
    /// Chance that a packet is lost on one hop.
    pub loss: f64,
    pub retransmit_after: Duration,
    /// Round trips per request: DNS, TCP, TLS, HTTP.
    pub round_trips: u32,
    pub timeout: Duration,
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            seed: 1,
            hops: 5,
            link_delay: Duration::from_millis(20),
            mix_delay_mean: Duration::from_millis(15),
            loss: 0.0,
            retransmit_after: Duration::from_secs(1),
            round_trips: 4,
            timeout: Duration::from_secs(25),
        }
    }
}

pub struct SimulatedTransport {
    opts: SimOptions,
    upstream: Upstream,
    state: Mutex<SimState>,
}

struct SimState {
    readiness: Readiness,
    session: u64,
    broken: bool,
    faults: VecDeque<TransportError>,
    seen: HashMap<[u8; 32], u64>,
    requests: VecDeque<OutboundRequest>,
}

impl SimulatedTransport {
    pub fn new(opts: SimOptions, upstream: Upstream) -> Self {
        Self {
            opts,
            upstream,
            state: Mutex::new(SimState {
                readiness: Readiness::Ready,
                session: 1,
                broken: false,
                faults: VecDeque::new(),
                seen: HashMap::new(),
                requests: VecDeque::new(),
            }),
        }
    }

    pub fn for_config(config: &Config) -> Self {
        let opts = SimOptions {
            timeout: Duration::from_millis(config.request_timeout_ms),
            ..SimOptions::default()
        };
        Self::new(opts, canned_upstream(config))
    }

    pub fn set_readiness(&self, readiness: Readiness) {
        let mut state = self.state();
        if readiness.is_ready() && !state.readiness.is_ready() {
            state.session += 1;
        }
        state.readiness = readiness;
    }

    /// The next send fails with `error`. Calls queue up.
    pub fn push_fault(&self, error: TransportError) {
        self.state().faults.push_back(error);
    }

    /// Nothing gets through until a health check replaces the session.
    pub fn break_session(&self) {
        self.state().broken = true;
    }

    /// Requests that reached the simulated upstream, oldest first.
    pub fn requests(&self) -> Vec<OutboundRequest> {
        self.state().requests.iter().cloned().collect()
    }

    fn state(&self) -> MutexGuard<'_, SimState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Same seed, same request, same repeat count: same delay, in any task order.
    fn delay(&self, digest: [u8; 32], repeat: u64) -> Option<Duration> {
        let mut draws = Draws::new(self.opts.seed, digest, repeat);
        let mut total = Duration::ZERO;
        for _ in 0..self.opts.round_trips * 2 {
            let mut tries = 0;
            loop {
                let mut lost = false;
                for _ in 0..self.opts.hops {
                    let wait = -(1.0 - draws.unit()).ln();
                    total += self.opts.link_delay + self.opts.mix_delay_mean.mul_f64(wait);
                    lost |= draws.unit() < self.opts.loss;
                }
                if !lost {
                    break;
                }
                tries += 1;
                total += self.opts.retransmit_after;
                if tries > 10 || total > self.opts.timeout {
                    return None;
                }
            }
        }
        (total <= self.opts.timeout).then_some(total)
    }
}

#[async_trait]
impl Transport for SimulatedTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Simulated
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        let digest = digest(&req);
        let (repeat, broken) = {
            let mut state = self.state();
            match &state.readiness {
                Readiness::Ready => {}
                Readiness::Connecting => return Err(TransportError::NotReady("connecting".into())),
                Readiness::Down(r) => return Err(TransportError::NotReady(r.clone())),
            }
            if let Some(fault) = state.faults.pop_front() {
                return Err(fault);
            }
            let broken = state.broken;
            let n = state.seen.entry(digest).or_insert(0);
            *n += 1;
            (*n, broken)
        };
        let delay = self.delay(digest, repeat).filter(|_| !broken);
        match delay {
            Some(d) => tokio::time::sleep(d).await,
            None => {
                tokio::time::sleep(self.opts.timeout).await;
                return Err(TransportError::Timeout(self.opts.timeout.as_millis() as u64));
            }
        }
        let resp = (self.upstream)(&req);
        let mut state = self.state();
        if state.requests.len() == LOG_LIMIT {
            state.requests.pop_front();
        }
        state.requests.push_back(req);
        Ok(resp)
    }

    fn readiness(&self) -> Readiness {
        self.state().readiness.clone()
    }

    fn session(&self) -> u64 {
        self.state().session
    }

    fn suspect(&self, session: u64) {
        let mut state = self.state();
        if state.session == session && state.broken {
            state.broken = false;
            state.session += 1;
        }
    }

    async fn shutdown(&self) {
        self.state().readiness = Readiness::Down("stopped".into());
    }
}

struct Draws {
    key: [u8; 32],
    n: u64,
}

impl Draws {
    fn new(seed: u64, digest: [u8; 32], repeat: u64) -> Self {
        let mut h = Sha256::new();
        h.update(seed.to_le_bytes());
        h.update(digest);
        h.update(repeat.to_le_bytes());
        Self {
            key: h.finalize().into(),
            n: 0,
        }
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(self.n.to_le_bytes());
        self.n += 1;
        let out: [u8; 32] = h.finalize().into();
        let mut word = [0u8; 8];
        word.copy_from_slice(&out[..8]);
        (u64::from_le_bytes(word) >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn digest(req: &OutboundRequest) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(req.method.as_str());
    h.update([0]);
    h.update(req.url.as_str());
    h.update([0]);
    h.update(&req.body);
    h.finalize().into()
}

pub fn json_response(value: &Value) -> OutboundResponse {
    OutboundResponse {
        status: StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::from(value.to_string()),
    }
}

/// Fixed answers for the common read methods, one log every 100 blocks, and a hash for
/// any raw transaction. Unknown methods get a JSON-RPC error.
pub fn canned_upstream(config: &Config) -> Upstream {
    let mut chains = HashMap::new();
    for net in config.networks.values() {
        for url in net
            .read_rpcs
            .iter()
            .chain(&net.broadcast_rpcs)
            .chain(&net.log_rpcs)
        {
            if let Some(host) = url.host_str() {
                chains.insert(host.to_string(), net.chain_id);
            }
        }
    }
    Arc::new(move |req| {
        if req.flow == FlowClass::IpEcho {
            return OutboundResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                // TEST-NET-1, never a real exit.
                body: Bytes::from_static(b"192.0.2.1"),
            };
        }
        let chain = chains
            .get(req.url.host_str().unwrap_or_default())
            .copied()
            .unwrap_or(0);
        match serde_json::from_slice::<Value>(&req.body) {
            Ok(Value::Array(calls)) => json_response(&Value::Array(
                calls.iter().map(|c| canned_answer(chain, c)).collect(),
            )),
            Ok(call) => json_response(&canned_answer(chain, &call)),
            Err(_) => OutboundResponse {
                status: StatusCode::NOT_FOUND,
                headers: HeaderMap::new(),
                body: Bytes::new(),
            },
        }
    })
}

fn canned_answer(chain: u64, call: &Value) -> Value {
    let result = match call["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!(format!("{chain:#x}")),
        "net_version" => json!(chain.to_string()),
        "eth_blockNumber" => json!(format!("{HEAD_BLOCK:#x}")),
        "eth_gasPrice" | "eth_maxPriorityFeePerGas" => json!("0x3b9aca00"),
        "eth_estimateGas" => json!("0x5208"),
        "eth_getBalance" => json!("0xde0b6b3a7640000"),
        "eth_getTransactionCount" => json!("0x0"),
        "eth_getCode" | "eth_call" => json!("0x"),
        "eth_getTransactionReceipt" | "eth_getTransactionByHash" => Value::Null,
        "eth_getLogs" => canned_logs(&call["params"][0]),
        "eth_sendRawTransaction" => {
            let raw = call["params"][0].as_str().unwrap_or_default();
            let bytes = hex::decode(raw.trim_start_matches("0x")).unwrap_or_default();
            json!(format!("0x{}", hex::encode(keccak(&bytes))))
        }
        _ => {
            return json!({"jsonrpc": "2.0", "id": call["id"],
                "error": {"code": -32601, "message": "method not simulated"}})
        }
    };
    json!({"jsonrpc": "2.0", "id": call["id"], "result": result})
}

fn canned_logs(filter: &Value) -> Value {
    let bound = |key: &str| {
        filter[key]
            .as_str()
            .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            .unwrap_or(HEAD_BLOCK)
    };
    let (from, to) = (bound("fromBlock"), bound("toBlock").min(HEAD_BLOCK));
    let logs = (from.div_ceil(100)..=to / 100).map(|n| {
        let block = n * 100;
        json!({
            "address": filter["address"].as_str().unwrap_or("0x0000000000000000000000000000000000000000"),
            "topics": [], "data": "0x", "removed": false,
            "blockNumber": format!("{block:#x}"),
            "blockHash": format!("0x{block:064x}"),
            "transactionHash": format!("0x{:064x}", block + 1),
            "transactionIndex": "0x0", "logIndex": "0x0",
        })
    });
    Value::Array(logs.collect())
}

fn keccak(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut k = Keccak::v256();
    k.update(bytes);
    k.finalize(&mut out);
    out
}
