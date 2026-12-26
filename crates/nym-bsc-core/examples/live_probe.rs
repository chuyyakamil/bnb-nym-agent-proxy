//! Sends the same requests over clearnet and through one mixnet tunnel, using the
//! production HTTP code for both. Prints one JSON line per request.
//! Usage: live_probe raw [rounds]    one attempt per request
//!        live_probe seq LETTERS     one session, requests in this order (see `letter`)
//!        live_probe proxy [rounds]  eth_chainId through RpcProxy, retries included

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method};
use nym_bsc_core::audit::AuditLog;
use nym_bsc_core::config::{Config, Network};
use nym_bsc_core::policy::RoutePolicy;
use nym_bsc_core::proxy::RpcProxy;
use nym_bsc_core::transport::clearnet::ClearnetTransport;
use nym_bsc_core::transport::nym::{NymOptions, NymTransport, ProbeHost};
use nym_bsc_core::transport::{wait_ready, FlowClass, OutboundRequest, Transport};
use serde_json::json;
use url::Url;

const TARGETS: &[(&str, &str)] = &[
    ("GET", "https://api.ipify.org/"),
    ("POST", "https://postman-echo.com/post"),
    ("POST", "https://bsc-testnet-dataseed.bnbchain.org/"),
    ("POST", "https://bsc-prebsc-dataseed.bnbchain.org/"),
    ("POST", "https://rpc-bnb.blockmachine.io/"),
    ("POST", "https://bsc-dataseed.bnbchain.org/"),
    ("POST", "https://newl1-devnet-rpc.bnbchain.org/"),
];
const LIMIT: Duration = Duration::from_secs(25);

fn request(method: &str, url: &str) -> Result<OutboundRequest> {
    let mut headers = HeaderMap::new();
    let mut body = Bytes::new();
    if method == "POST" {
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        body =
            Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#);
    }
    Ok(OutboundRequest {
        flow: FlowClass::RpcRead,
        method: Method::from_bytes(method.as_bytes())?,
        url: Url::parse(url)?,
        headers,
        body,
    })
}

fn letter(c: char) -> Result<(&'static str, &'static str)> {
    Ok(match c {
        'g' => ("GET", "https://api.ipify.org/"),
        'h' => ("GET", "https://postman-echo.com/get"),
        'p' => ("POST", "https://postman-echo.com/post"),
        'e' => ("POST", "https://bsc-testnet-dataseed.bnbchain.org/"),
        _ => anyhow::bail!("letters are g, h, p and e"),
    })
}

async fn run(
    t: &dyn Transport,
    list: &[(&'static str, &'static str)],
    rounds: usize,
) -> Result<()> {
    for round in 0..rounds {
        for (method, url) in list {
            wait_ready(t, Duration::from_secs(300)).await?;
            let session = t.session();
            let started = Instant::now();
            let got = t.send(request(method, url)?).await;
            let ms = started.elapsed().as_millis() as u64;
            let (status, note) = match &got {
                Ok(r) => {
                    let text = String::from_utf8_lossy(&r.body);
                    // Only RPC answers are printed; echo bodies contain an address.
                    let rpc = text.contains("jsonrpc") && !url.contains("echo");
                    let note = if rpc {
                        text.trim().to_string()
                    } else {
                        String::new()
                    };
                    (Some(r.status.as_u16()), note)
                }
                Err(e) => (None, e.to_string()),
            };
            println!(
                "{}",
                json!({"at": chrono::Utc::now().to_rfc3339(), "via": t.kind(), "session": session, "round": round, "method": method, "url": url,
                    "status": status, "ms": ms, "note": note})
            );
        }
    }
    Ok(())
}

/// One network per host, so each host gets its own pass rate.
async fn run_proxy(rounds: usize) -> Result<()> {
    let mut config = Config::from_yaml(include_str!("../../../nym-bsc.example.yaml"))?;
    config.networks.clear();
    for (_, url) in TARGETS.iter().skip(2) {
        let url = Url::parse(url)?;
        let host = url.host_str().unwrap_or_default().to_string();
        config.networks.insert(
            host.clone(),
            Network {
                chain_id: 0,
                label: host,
                read_rpcs: vec![url.clone()],
                broadcast_rpcs: vec![url],
                log_rpcs: vec![],
                allow_shared_upstream: true,
            },
        );
    }
    let config = Arc::new(config);
    let audit = Arc::new(AuditLog::in_memory()?);
    let nym = Arc::new(NymTransport::start(NymOptions::from_config(&config)?));
    let proxy = RpcProxy::new(config.clone(), nym.clone(), audit.clone())?;
    for _ in 0..rounds {
        for name in config.networks.keys() {
            wait_ready(nym.as_ref(), Duration::from_secs(300)).await?;
            let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "eth_chainId", "params": []});
            let started = Instant::now();
            let got = proxy.call(name, ask).await;
            println!(
                "{}",
                json!({"host": name, "ms": started.elapsed().as_millis() as u64,
                    "ok": got.as_ref().is_ok_and(|v| v["result"].is_string()),
                    "error": got.err().map(|e| e.to_string())})
            );
        }
    }
    nym.shutdown().await;
    for flow in audit.recent(1000)?.iter().rev() {
        println!("{}", json!({"flow": flow}));
    }
    for rate in audit.success_by_host()? {
        println!("{}", json!({"rate": rate}));
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,nym_sdk=info,nym_bsc_core=info".into()),
        )
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    let arg = args.next();
    let letters = arg.clone().unwrap_or_default();
    let rounds = if mode == "seq" {
        1
    } else {
        arg.map_or(Ok(2), |a| a.parse())?
    };
    match mode.as_str() {
        "raw" | "seq" => {}
        "proxy" => return run_proxy(rounds).await,
        _ => anyhow::bail!("first argument must be raw, seq or proxy"),
    }
    let hosts = TARGETS
        .iter()
        .map(|(_, u)| u.trim_start_matches("https://").split('/').next().unwrap());
    let policy = RoutePolicy::new(hosts)?;

    let list = match mode.as_str() {
        "seq" => letters.chars().map(letter).collect::<Result<Vec<_>>>()?,
        _ => TARGETS.to_vec(),
    };
    run(&ClearnetTransport::new(policy.clone(), LIMIT), &list, 1).await?;

    let started = Instant::now();
    let nym = NymTransport::start(NymOptions {
        policy,
        ipr: None,
        dns_servers: vec!["1.1.1.1:53".parse()?, "9.9.9.9:53".parse()?],
        request_timeout: LIMIT,
        connect_timeout: Duration::from_secs(120),
        health_interval: None,
        max_concurrent: 6,
        probe_hosts: vec![ProbeHost {
            name: "api.ipify.org".into(),
            port: 443,
        }],
    });
    if let Some(events) = nym.events() {
        events.listen(|e| {
            println!(
                "{}",
                json!({"event": e.detail, "session": e.session, "ms": e.elapsed_ms})
            );
        });
    }
    let up = wait_ready(&nym, Duration::from_secs(180)).await;
    println!(
        "{}",
        json!({"tunnel_ready": up.is_ok(), "ms": started.elapsed().as_millis() as u64,
            "error": up.as_ref().err().map(|e| e.to_string())})
    );
    if up.is_ok() {
        run(&nym, &list, rounds).await?;
    }
    nym.shutdown().await;
    Ok(())
}
