//! Smallest live check: DNS, TLS and HTTP through a smolmix tunnel.
//! Prints the exit address, which belongs to the Nym exit gateway.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use hickory_proto::op::{Message, Query};
use hickory_proto::rr::{Name, RData, RecordType};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use nym_smolmix::Tunnel;
use tokio::time::timeout;

const STEP: Duration = Duration::from_secs(60);

async fn resolve(tunnel: &Tunnel, host: &str) -> Result<Ipv4Addr> {
    let udp = tunnel.udp_socket().await?;
    let mut msg = Message::new();
    msg.set_id(0x4e59).set_recursion_desired(true);
    msg.add_query(Query::query(Name::from_ascii(host)?, RecordType::A));
    udp.send_to(&msg.to_vec()?, "1.1.1.1:53".parse::<SocketAddr>()?)
        .await?;
    let mut buf = vec![0u8; 1500];
    let (n, _) = timeout(STEP, udp.recv_from(&mut buf))
        .await
        .context("dns timeout")??;
    let answer = Message::from_vec(&buf[..n])?;
    for r in answer.answers() {
        if let RData::A(a) = r.data() {
            return Ok(a.0);
        }
    }
    bail!("no A record for {host}")
}

async fn https(
    tunnel: &Tunnel,
    method: &str,
    host: &str,
    path: &str,
    body: &'static str,
) -> Result<String> {
    let t = Instant::now();
    let ip = resolve(tunnel, host).await?;
    println!("  dns   {host} ok at {} ms", t.elapsed().as_millis());
    let tcp = timeout(STEP, tunnel.tcp_connect((ip, 443).into()))
        .await
        .context("tcp timeout")??;
    println!("  tcp   ok at {} ms", t.elapsed().as_millis());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string())?;
    let tls = timeout(
        STEP,
        tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp),
    )
    .await
    .context("tls timeout")??;
    println!("  tls   ok at {} ms", t.elapsed().as_millis());
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    let req = http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", host)
        .header("user-agent", "curl/8")
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from_static(body.as_bytes())))?;
    let resp = timeout(STEP, send.send_request(req))
        .await
        .context("http timeout")??;
    let status = resp.status();
    let body = timeout(STEP, resp.into_body().collect())
        .await
        .context("body timeout")??
        .to_bytes();
    println!("  http  {status} at {} ms", t.elapsed().as_millis());
    Ok(String::from_utf8_lossy(&body).trim().to_string())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,nym_smolmix=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let t = Instant::now();
    let tunnel = timeout(Duration::from_secs(180), Tunnel::new())
        .await
        .context("tunnel timeout after 180 s")??;
    println!("tunnel up in {} ms", t.elapsed().as_millis());
    let a = https(&tunnel, "GET", "api.ipify.org", "/", "").await;
    println!("echo: {a:?}");
    let b = https(
        &tunnel,
        "POST",
        "bsc-testnet-dataseed.bnbchain.org",
        "/",
        r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#,
    )
    .await;
    println!("eth_chainId: {b:?}");
    let _ = timeout(Duration::from_secs(20), tunnel.shutdown()).await;
    a?;
    b?;
    Ok(())
}
