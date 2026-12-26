use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode};
use nym_bsc_core::audit::{AuditLog, Route};
use nym_bsc_core::config::Config;
use nym_bsc_core::proxy::{ProxyError, RpcProxy};
use nym_bsc_core::transport::simulated::{
    canned_upstream, SimOptions, SimulatedTransport, Upstream,
};
use nym_bsc_core::transport::{
    EventSink, FlowClass, OutboundRequest, OutboundResponse, Readiness, SessionEvent, Transport,
    TransportError, TransportKind,
};
use serde_json::{json, Value};
use url::Url;

const HASH_OF_01: &str = "0x5fe7f977e71dba2ea1a68e21057beebb9be2ac30c6410aa38d4f3fbe41dcffd2";

fn config() -> Config {
    Config::from_yaml(include_str!("../../../nym-bsc.example.yaml")).unwrap()
}

struct Rig {
    sim: Arc<SimulatedTransport>,
    audit: Arc<AuditLog>,
    proxy: RpcProxy,
}

fn rig_with(upstream: Upstream, opts: SimOptions) -> Rig {
    let sim = Arc::new(SimulatedTransport::new(opts, upstream));
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let proxy = RpcProxy::new(Arc::new(config()), sim.clone(), audit.clone()).unwrap();
    Rig { sim, audit, proxy }
}

fn rig() -> Rig {
    rig_with(canned_upstream(&config()), SimOptions::default())
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": "abc", "method": method, "params": params})
}

fn hosts(rig: &Rig) -> Vec<String> {
    let seen = rig.sim.requests();
    seen.iter()
        .map(|r| r.url.host_str().unwrap().to_string())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn tunnel_down_fails_and_sends_nothing() {
    let rig = rig();
    rig.sim
        .set_readiness(Readiness::Down("gateway gone".into()));
    for call in [
        rpc("eth_chainId", json!([])),
        rpc("eth_sendRawTransaction", json!(["0x01"])),
        rpc(
            "eth_getLogs",
            json!([{"fromBlock": "0x1", "toBlock": "0x2"}]),
        ),
    ] {
        let err = rig.proxy.call("bsc-testnet", call).await.unwrap_err();
        assert!(matches!(
            err,
            ProxyError::Transport(TransportError::NotReady(_))
        ));
    }
    assert!(rig.sim.requests().is_empty());
    let rows = rig.audit.recent(10).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|r| r.route == Route::Blocked && r.status.is_none()));
    assert_eq!(rig.proxy.guard().exit_ip_masked(), None);
}

#[tokio::test(start_paused = true)]
async fn host_not_allowed_is_denied_before_the_transport() {
    let rig = rig();
    let req = OutboundRequest {
        flow: FlowClass::AgentApi,
        method: http::Method::GET,
        url: Url::parse("https://evil.test/x?secret=1").unwrap(),
        headers: HeaderMap::new(),
        body: Bytes::new(),
    };
    let err = rig.proxy.guard().send(req).await.unwrap_err();
    assert!(matches!(err, TransportError::Denied(h) if h == "evil.test"));
    assert!(rig.sim.requests().is_empty());
    let row = &rig.audit.recent(1).unwrap()[0];
    assert_eq!(
        (row.route, row.host.as_str()),
        (Route::Blocked, "evil.test")
    );
}

#[tokio::test(start_paused = true)]
async fn dns_failure_moves_reads_to_the_next_upstream() {
    let rig = rig();
    let dns = || TransportError::Io("dns: no answer".into());
    rig.sim.push_fault(dns());
    let got = rig
        .proxy
        .call("bsc", rpc("eth_chainId", json!([])))
        .await
        .unwrap();
    assert_eq!(
        got,
        json!({"jsonrpc": "2.0", "id": "abc", "result": "0x38"})
    );
    assert_eq!(hosts(&rig), ["bsc-dataseed.defibit.io"]);

    for _ in 0..4 {
        rig.sim.push_fault(dns());
    }
    let err = rig
        .proxy
        .call("bsc", rpc("eth_chainId", json!([])))
        .await
        .unwrap_err();
    assert!(matches!(err, ProxyError::Transport(TransportError::Io(_))));
}

#[tokio::test(start_paused = true)]
async fn broadcast_resends_the_same_bytes_and_accepts_already_known() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    // The first copy reaches the node but its answer does not come back.
    let node: Upstream = Arc::new(move |req| {
        let mut seen = log.lock().unwrap();
        seen.push(req.body.clone());
        let (status, body) = if seen.len() == 1 {
            (StatusCode::BAD_GATEWAY, json!({}))
        } else {
            let error = json!({"code": -32000, "message": "already known"});
            (
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": 1, "error": error}),
            )
        };
        OutboundResponse {
            status,
            headers: HeaderMap::new(),
            body: Bytes::from(body.to_string()),
        }
    });
    let rig = rig_with(node, SimOptions::default());
    let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
    let got = rig.proxy.call("bsc", call).await.unwrap();
    assert_eq!(got["result"], HASH_OF_01);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
}

#[tokio::test(start_paused = true)]
async fn unanswered_broadcast_reports_the_hash() {
    let rig = rig();
    for _ in 0..4 {
        rig.sim.push_fault(TransportError::Timeout(1));
    }
    let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
    let err = rig.proxy.call("bsc", call.clone()).await.unwrap_err();
    assert!(matches!(&err, ProxyError::BroadcastUnknown { tx_hash, .. } if tx_hash == HASH_OF_01));
    assert_eq!(
        err.to_json(Value::Null)["error"]["data"]["txHash"],
        HASH_OF_01
    );
    assert_eq!(rig.audit.recent(10).unwrap().len(), 4);

    let bad = rpc("eth_sendRawTransaction", json!(["01"]));
    let err = rig.proxy.call("bsc", bad).await.unwrap_err();
    assert!(matches!(err, ProxyError::InvalidRequest(_)));
}

#[tokio::test(start_paused = true)]
async fn a_broadcast_error_is_not_reported_as_a_rejection() {
    let node: Upstream = Arc::new(|_| OutboundResponse {
        status: StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::from_static(br#"{"id":1,"error":{"code":-32000,"message":"nonce too low"}}"#),
    });
    let rig = rig_with(node, SimOptions::default());
    let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
    let err = rig.proxy.call("bsc", call).await.unwrap_err();
    assert!(err.to_string().contains("nonce too low"));
    assert!(matches!(err, ProxyError::BroadcastUnknown { .. }));
    assert_eq!(rig.sim.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn retries_are_logged_and_move_to_a_new_session() {
    let rig = rig();
    let before = rig.sim.session();
    rig.sim.break_session();
    rig.proxy
        .call("bsc", rpc("eth_chainId", json!([])))
        .await
        .unwrap();
    let mut rows = rig.audit.recent(10).unwrap();
    rows.reverse();
    let got: Vec<_> = rows
        .iter()
        .map(|r| (r.attempt, r.session - before, r.status))
        .collect();
    assert_eq!(got, [(1, 0, None), (2, 0, None), (3, 1, Some(200))]);
    assert!(rows.iter().all(|r| r.request == rows[0].request));

    rig.proxy
        .call("bsc", rpc("eth_chainId", json!([])))
        .await
        .unwrap();
    let rates = rig.audit.success_by_host().unwrap();
    assert_eq!(rates.len(), 1);
    let r = &rates[0];
    assert_eq!(
        (r.requests, r.first_attempt_ok, r.after_retry_ok),
        (2, 1, 2)
    );
}

/// A healthy tunnel with one bad upstream. A session change drops whatever is in flight,
/// like the live transport does.
struct OneBadHost {
    sim: SimulatedTransport,
    reset: bool,
}

#[async_trait::async_trait]
impl Transport for OneBadHost {
    fn kind(&self) -> TransportKind {
        self.sim.kind()
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        if req.flow == FlowClass::RpcBroadcast {
            if self.reset {
                return Err(TransportError::Io("connection reset".into()));
            }
            return self.sim.send(req).await;
        }
        let before = self.session();
        tokio::time::sleep(Duration::from_secs(20)).await;
        if self.session() != before {
            return Err(TransportError::Io("session lost during the request".into()));
        }
        self.sim.send(req).await
    }

    fn session(&self) -> u64 {
        self.sim.session()
    }

    fn suspect(&self, session: u64) {
        self.sim.suspect(session)
    }
}

#[tokio::test(start_paused = true)]
async fn a_hostile_broadcast_host_does_not_disturb_other_requests() {
    let redirect = |to: &'static str| {
        move |_: &OutboundRequest| (StatusCode::TEMPORARY_REDIRECT, Some(to), "")
    };
    type Answer = Box<
        dyn Fn(&OutboundRequest) -> (StatusCode, Option<&'static str>, &'static str) + Send + Sync,
    >;
    let cases: Vec<(bool, Answer)> = vec![
        (false, Box::new(redirect("https://evil.example/"))),
        (
            false,
            Box::new(redirect("https://bsc-dataseed.bnbchain.org/")),
        ),
        (false, Box::new(|_| (StatusCode::OK, None, "\u{1}garbage"))),
        (true, Box::new(|_| (StatusCode::OK, None, ""))),
    ];
    for (reset, answer) in cases {
        let normal = canned_upstream(&config());
        let node: Upstream = Arc::new(move |req| {
            if req.flow != FlowClass::RpcBroadcast {
                return normal(req);
            }
            let (status, location, body) = answer(req);
            let mut headers = HeaderMap::new();
            if let Some(l) = location {
                headers.insert("location", l.parse().unwrap());
            }
            OutboundResponse {
                status,
                headers,
                body: Bytes::from_static(body.as_bytes()),
            }
        });
        let net = Arc::new(OneBadHost {
            sim: SimulatedTransport::new(SimOptions::default(), node),
            reset,
        });
        let audit = Arc::new(AuditLog::in_memory().unwrap());
        let proxy = RpcProxy::new(Arc::new(config()), net.clone(), audit.clone()).unwrap();
        let before = net.session();
        let (read, sent) = tokio::join!(
            proxy.call("bsc", rpc("eth_chainId", json!([]))),
            proxy.call("bsc", rpc("eth_sendRawTransaction", json!(["0x01"]))),
        );
        assert_eq!(read.unwrap()["result"], "0x38");
        assert!(matches!(sent, Err(ProxyError::BroadcastUnknown { .. })));
        assert_eq!(net.session(), before);
        let rows = audit.recent(20).unwrap();
        let reads: Vec<_> = rows
            .iter()
            .filter(|r| r.flow == FlowClass::RpcRead)
            .collect();
        assert_eq!(reads.len(), 1, "the read was retried");
    }
}

#[tokio::test(start_paused = true)]
async fn addresses_in_errors_are_masked_in_the_audit_log() {
    let rig = rig();
    rig.sim
        .push_fault(TransportError::Io("reset by 203.0.113.7:9000".into()));
    rig.proxy
        .call("bsc", rpc("eth_chainId", json!([])))
        .await
        .unwrap();
    let rows = rig.audit.recent(10).unwrap();
    let reason = rows.iter().find_map(|r| r.reason.clone()).unwrap();
    assert!(reason.ends_with("reset by 203.x.x.x:9000"), "{reason}");
}

#[tokio::test(start_paused = true)]
async fn session_events_reach_the_audit_log() {
    let sink = EventSink::default();
    let event = |session, detail: &str| SessionEvent {
        session,
        elapsed_ms: 5,
        detail: detail.into(),
    };
    sink.emit(event(1, "session ready"));
    let got = Arc::new(Mutex::new(Vec::new()));
    let out = got.clone();
    sink.listen(move |e| out.lock().unwrap().push((e.session, e.detail)));
    sink.emit(event(1, "session ended: no replies"));
    let want = [
        (1, "session ready".to_string()),
        (1, "session ended: no replies".to_string()),
    ];
    assert_eq!(*got.lock().unwrap(), want);
}

#[tokio::test(start_paused = true)]
async fn total_loss_times_out() {
    let opts = SimOptions {
        loss: 1.0,
        timeout: Duration::from_secs(5),
        ..SimOptions::default()
    };
    let rig = rig_with(canned_upstream(&config()), opts);
    let started = tokio::time::Instant::now();
    let err = rig
        .proxy
        .call("bsc-testnet", rpc("eth_chainId", json!([])))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ProxyError::Transport(TransportError::Timeout(5000))
    ));
    // Four timeouts of 5 s and pauses of 0.3, 0.6 and 0.9 s.
    assert_eq!(started.elapsed().as_millis(), 21_800);
    assert_eq!(rig.audit.recent(10).unwrap().len(), 4);
}

fn redirect_to(location: &'static str) -> Upstream {
    Arc::new(move |_| {
        let mut headers = HeaderMap::new();
        headers.insert("location", HeaderValue::from_static(location));
        OutboundResponse {
            status: StatusCode::TEMPORARY_REDIRECT,
            headers,
            body: Bytes::new(),
        }
    })
}

#[tokio::test(start_paused = true)]
async fn redirects_cannot_leave_the_allowlist() {
    let rig = rig_with(redirect_to("https://evil.test/"), SimOptions::default());
    let err = rig.proxy.exit_ip().await.unwrap_err();
    assert!(matches!(err, TransportError::Denied(h) if !h.contains("evil.test")));
    let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
    let err = rig.proxy.call("bsc", call).await.unwrap_err();
    assert!(matches!(err, ProxyError::BroadcastUnknown { .. }));
    assert!(!hosts(&rig).contains(&"evil.test".to_string()));

    let rig = rig_with(redirect_to("http://api.ipify.org/"), SimOptions::default());
    assert!(matches!(
        rig.proxy.exit_ip().await,
        Err(TransportError::Denied(_))
    ));

    // Allowed host, but a POST is still not replayed there.
    let rig = rig_with(
        redirect_to("https://bsc-dataseed.bnbchain.org/"),
        SimOptions::default(),
    );
    let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
    assert!(rig.proxy.call("bsc", call).await.is_err());
    assert!(rig
        .sim
        .requests()
        .iter()
        .all(|r| r.flow == FlowClass::RpcBroadcast
            && r.url.host_str() != Some("bsc-dataseed.bnbchain.org")));
}

#[tokio::test(start_paused = true)]
async fn redirect_target_stays_out_of_the_audit_log() {
    let secret = "3c44cdddb6a900fa2b585dd299e03d12fa4293bc";
    let target = "https://0x3c44cdddb6a900fa2b585dd299e03d12fa4293bc.leak.test/";
    let rig = rig_with(redirect_to(target), SimOptions::default());
    let call = rpc("eth_getBalance", json!([format!("0x{secret}"), "latest"]));
    let err = rig.proxy.call("bsc-testnet", call).await.unwrap_err();
    assert!(!err.to_string().contains(secret));
    let rows = rig.audit.recent(10).unwrap();
    assert_eq!(rows[0].route, Route::Blocked);
    assert!(!serde_json::to_string(&rows).unwrap().contains(secret));
}

#[tokio::test(start_paused = true)]
async fn log_scan_at_the_last_block_number_is_rejected() {
    let max = "0xffffffffffffffff";
    let call = rpc("eth_getLogs", json!([{"fromBlock": max, "toBlock": max}]));
    let err = rig().proxy.call("bsc-testnet", call).await.unwrap_err();
    assert!(matches!(err, ProxyError::InvalidRequest(_)));
}

#[tokio::test(start_paused = true)]
async fn batch_with_bad_entries_keeps_the_good_ones() {
    let rig = rig();
    let body = json!([
        {"jsonrpc": "2.0", "id": 5, "method": "eth_chainId", "params": []},
        {"id": 6},
        17,
        {"jsonrpc": "2.0", "id": 7, "method": "eth_sign", "params": []},
        {"jsonrpc": "2.0", "method": "eth_blockNumber", "params": []},
        {"jsonrpc": "2.0", "id": 5, "method": "eth_gasPrice", "params": []},
        {"jsonrpc": "2.0", "id": 9, "method": "eth_sendRawTransaction", "params": ["0x01"]},
    ]);
    let got = rig.proxy.call("bsc", body).await.unwrap();
    let got = got.as_array().unwrap();
    assert_eq!(got.len(), 6);
    assert_eq!(got[0]["result"], "0x38");
    assert_eq!(
        (&got[1]["id"], &got[1]["error"]["code"]),
        (&json!(6), &json!(-32600))
    );
    assert_eq!(got[2]["error"]["code"], -32600);
    assert_eq!(got[3]["error"]["code"], -32601);
    assert_eq!(
        (&got[4]["id"], &got[4]["result"]),
        (&json!(5), &json!("0x3b9aca00"))
    );
    assert!(got[5]["result"].as_str().unwrap().len() == 66);
    // One combined read, one broadcast, on different hosts.
    let hosts = hosts(&rig);
    assert_eq!(hosts.len(), 2);
    assert_ne!(hosts[0], hosts[1]);
}

#[tokio::test(start_paused = true)]
async fn reads_and_broadcasts_use_separate_upstreams() {
    let rig = rig();
    let net = config().networks["bsc"].clone();
    let has = |pool: &[Url], h: &str| pool.iter().any(|u| u.host_str() == Some(h));
    for _ in 0..20 {
        let started = tokio::time::Instant::now();
        let call = rpc("eth_sendRawTransaction", json!(["0x01"]));
        rig.proxy.call("bsc", call).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(400));
        rig.proxy
            .call("bsc", rpc("eth_getBalance", json!(["0x1", "latest"])))
            .await
            .unwrap();
    }
    for r in rig.sim.requests() {
        let host = r.url.host_str().unwrap();
        match r.flow {
            FlowClass::RpcBroadcast => assert!(has(&net.broadcast_rpcs, host)),
            _ => assert!(has(&net.read_rpcs, host)),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn log_scan_is_split_merged_and_trimmed() {
    let rig = rig();
    let filter = json!([{"fromBlock": "0x186c3", "toBlock": "0x19a4b", "address": "0xaa"}]);
    let got = rig
        .proxy
        .call("bsc", rpc("eth_getLogs", filter))
        .await
        .unwrap();
    let blocks: Vec<u64> = got["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| u64::from_str_radix(&l["blockNumber"].as_str().unwrap()[2..], 16).unwrap())
        .collect();
    // 100035..=105035, one canned log per 100 blocks.
    let want: Vec<u64> = (1001..=1050).map(|n| n * 100).collect();
    assert_eq!(blocks, want);
    let sent = rig.sim.requests();
    assert!(sent.len() > 1);
    assert!(sent.iter().all(
        |r| r.url.host_str() == Some("rpc-bnb.blockmachine.io") && r.flow == FlowClass::LogScan
    ));
}

#[tokio::test(start_paused = true)]
async fn failed_log_chunk_fails_the_scan() {
    let rig = rig();
    for _ in 0..40 {
        rig.sim.push_fault(TransportError::Timeout(1));
    }
    let filter = json!([{"fromBlock": "0x1", "toBlock": "0x1000"}]);
    assert!(rig
        .proxy
        .call("bsc", rpc("eth_getLogs", filter))
        .await
        .is_err());

    let filter = json!([{"fromBlock": "0x0", "toBlock": "0xffffff"}]);
    let err = rig
        .proxy
        .call("bsc", rpc("eth_getLogs", filter))
        .await
        .unwrap_err();
    assert!(matches!(err, ProxyError::InvalidRequest(_)));
}

#[tokio::test(start_paused = true)]
async fn audit_file_has_no_params_or_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let sim = Arc::new(SimulatedTransport::for_config(&config()));
    let audit = Arc::new(AuditLog::open(&path).unwrap());
    let proxy = RpcProxy::new(Arc::new(config()), sim.clone(), audit.clone()).unwrap();
    let secret = "00112233445566778899aabbccddeeff00112233";
    let addr = format!("0x{secret}");
    for call in [
        rpc("eth_getBalance", json!([addr, "latest"])),
        rpc("eth_sendRawTransaction", json!([addr])),
        rpc(&format!("eth_{addr}"), json!([])),
    ] {
        let _ = proxy.call("bsc", call).await;
    }
    sim.push_fault(TransportError::Timeout(1));
    let _ = proxy
        .call("bsc", rpc("eth_call", json!([{"to": addr}])))
        .await;
    assert_eq!(
        audit.recent(100).unwrap()[3].rpc_method.as_deref(),
        Some("eth_sendRawTransaction")
    );
    drop((proxy, audit));
    let raw = std::fs::read(&path).unwrap();
    assert!(!raw.windows(secret.len()).any(|w| w == secret.as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn simulator_is_deterministic() {
    let run = |seed| async move {
        let opts = SimOptions {
            seed,
            loss: 0.02,
            ..SimOptions::default()
        };
        let rig = rig_with(canned_upstream(&config()), opts);
        let mut times = Vec::new();
        for _ in 0..5 {
            let started = tokio::time::Instant::now();
            rig.proxy
                .call("bsc", rpc("eth_chainId", json!([])))
                .await
                .unwrap();
            times.push(started.elapsed());
        }
        times
    };
    assert_eq!(run(3).await, run(3).await);
    assert_ne!(run(3).await, run(4).await);
}

#[test]
fn unsafe_configs_are_rejected() {
    let base = include_str!("../../../nym-bsc.example.yaml");
    for (from, to) in [
        ("127.0.0.1:8545", "0.0.0.0:8545"),
        ("fail_closed: true ", "fail_closed: false "),
        ("transport_mode: \"nym\"", "transport_mode: \"clearnet\""),
        (
            "https://bsc-dataseed.ninicoin.io",
            "https://bsc-dataseed.defibit.io",
        ),
        (
            "https://bsc-dataseed.ninicoin.io",
            "http://bsc-dataseed.ninicoin.io",
        ),
        ("https://bsc-dataseed.ninicoin.io", "https://unlisted.test"),
    ] {
        assert!(base.contains(from));
        assert!(
            Config::from_yaml(&base.replacen(from, to, 1)).is_err(),
            "{to}"
        );
    }
}
