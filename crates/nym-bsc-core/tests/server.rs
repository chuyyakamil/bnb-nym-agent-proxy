#![allow(clippy::disallowed_types)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use nym_bsc_core::audit::AuditLog;
use nym_bsc_core::config::Config;
use nym_bsc_core::proxy::RpcProxy;
use nym_bsc_core::server::router;
use nym_bsc_core::transport::simulated::SimulatedTransport;
use nym_bsc_core::transport::Readiness;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn start() -> (SocketAddr, Arc<SimulatedTransport>) {
    start_with("/nonexistent/console".into()).await
}

async fn start_with(console_dir: PathBuf) -> (SocketAddr, Arc<SimulatedTransport>) {
    let mut config = Config::from_yaml(include_str!("../../../nym-bsc.example.yaml")).unwrap();
    config.allowed_origins = vec!["http://dash.test".into()];
    config.report_path = "/nonexistent/report.json".into();
    config.console_dir = console_dir;
    let sim = Arc::new(SimulatedTransport::for_config(&config));
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let proxy = Arc::new(RpcProxy::new(Arc::new(config), sim.clone(), audit).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(proxy, addr);
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, sim)
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &str,
    body: &str,
) -> (u16, String) {
    let host = if extra.to_lowercase().contains("host:") {
        String::new()
    } else {
        format!("Host: {addr}\r\n")
    };
    let text = format!(
        "{method} {path} HTTP/1.1\r\n{host}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(text.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    (out[9..12].parse().unwrap(), out)
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

const CHAIN_ID: &str = r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#;

#[tokio::test]
async fn foreign_host_and_origin_are_refused() {
    let (addr, sim) = start().await;
    for extra in [
        "Host: evil.test\r\n".to_string(),
        format!("Host: evil.test:{}\r\n", addr.port()),
        "Host: 127.0.0.1:1\r\n".to_string(),
        "Origin: https://evil.test\r\n".to_string(),
        "Origin: null\r\n".to_string(),
        "Origin: http://127.0.0.1:1\r\n".to_string(),
        "Sec-Fetch-Site: cross-site\r\n".to_string(),
    ] {
        let (code, _) = send(addr, "POST", "/rpc/bsc", &extra, CHAIN_ID).await;
        assert_eq!(code, 403, "{extra}");
    }
    assert!(sim.requests().is_empty());

    let own = format!("Origin: http://{addr}\r\n");
    assert_eq!(send(addr, "POST", "/rpc/bsc", &own, CHAIN_ID).await.0, 200);
    let (code, text) = send(
        addr,
        "GET",
        "/api/status",
        "Origin: http://dash.test\r\n",
        "",
    )
    .await;
    assert_eq!(code, 200);
    assert!(text.contains("access-control-allow-origin: http://dash.test"));
}

#[tokio::test]
async fn endpoints() {
    let (addr, sim) = start().await;
    let (code, text) = send(addr, "POST", "/rpc/bsc", "", CHAIN_ID).await;
    assert_eq!((code, &body(&text)["result"]), (200, &json!("0x38")));
    assert_eq!(send(addr, "POST", "/rpc/nope", "", CHAIN_ID).await.0, 404);
    assert_eq!(send(addr, "POST", "/rpc/bsc", "", "{").await.0, 400);
    assert_eq!(send(addr, "GET", "/api/report", "", "").await.0, 404);

    let (_, text) = send(addr, "GET", "/api/ip-echo", "", "").await;
    assert_eq!(body(&text)["ip"], "192.0.2.1");
    let status = body(&send(addr, "GET", "/api/status", "", "").await.1);
    assert_eq!(status["transport"], "simulated");
    assert_eq!(status["exit_ip_masked"], "192.x.x.x");
    let flows = body(&send(addr, "GET", "/api/flows", "", "").await.1);
    assert_eq!(flows[0]["flow"], "ip_echo");
    assert_eq!(flows[1]["route"], "simulated");

    sim.set_readiness(Readiness::Down("x".into()));
    assert_eq!(send(addr, "POST", "/rpc/bsc", "", CHAIN_ID).await.0, 503);
    let status = body(&send(addr, "GET", "/api/status", "", "").await.1);
    assert_eq!(
        (&status["ready"], &status["exit_ip_masked"]),
        (&json!(false), &Value::Null)
    );
}

#[tokio::test]
async fn console_stays_inside_its_directory() {
    let top = std::env::temp_dir().join(format!("nym-bsc-console-{}", std::process::id()));
    let dir = top.join("console");
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(top.join("secret.txt"), "SECRET").unwrap();
    std::fs::write(dir.join(".hidden"), "SECRET").unwrap();
    std::fs::write(dir.join("index.html"), "<p>console</p>").unwrap();
    std::fs::write(dir.join("assets/app.js"), "1").unwrap();
    std::os::unix::fs::symlink(top.join("secret.txt"), dir.join("link.txt")).unwrap();
    let (addr, _) = start_with(dir).await;

    let (code, text) = send(addr, "GET", "/", "", "").await;
    assert_eq!(code, 200);
    assert!(text.contains("<p>console</p>") && text.contains("content-type: text/html"));
    assert!(text.contains("content-security-policy: default-src 'none'; script-src 'self'"));
    let (code, text) = send(addr, "GET", "/assets/app.js", "", "").await;
    assert_eq!(code, 200);
    assert!(text.contains("content-type: text/javascript"));

    let outside = format!("/{}", top.join("secret.txt").display());
    for path in [
        "/../secret.txt",
        "/assets/../../secret.txt",
        "/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/..\\secret.txt",
        "/.hidden",
        "/link.txt",
        "/assets",
        "/missing.js",
        outside.as_str(),
    ] {
        let (code, text) = send(addr, "GET", path, "", "").await;
        assert!(code == 404 || code == 400, "{path} {code}");
        assert!(!text.contains("SECRET"), "{path}");
    }
    for extra in ["Host: evil.test\r\n", "Origin: https://evil.test\r\n"] {
        assert_eq!(send(addr, "GET", "/", extra, "").await.0, 403);
    }
    assert_eq!(send(addr, "POST", "/", "", "").await.0, 405);
    std::fs::remove_dir_all(top).unwrap();
}

#[tokio::test]
async fn missing_console_gets_a_plain_message() {
    let (addr, _) = start().await;
    let (code, text) = send(addr, "GET", "/", "", "").await;
    assert_eq!(code, 404);
    assert!(text.contains("content-type: text/plain") && text.contains("not built"));
    assert_eq!(send(addr, "GET", "/api/status", "", "").await.0, 200);
}
