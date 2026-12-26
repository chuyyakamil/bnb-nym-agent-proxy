use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::console;
use crate::proxy::{ProxyError, RpcProxy};
use crate::transport::{Transport, TransportError, TransportKind};

const MAX_BODY: usize = 2 * 1024 * 1024;
const FLOWS_LIMIT: usize = 500;

struct App {
    proxy: Arc<RpcProxy>,
    started: Instant,
    /// Port the listener is really bound to; browsers put it in Host and Origin.
    port: u16,
}

/// `addr` is the bound address, used to check Host and Origin.
pub fn router(proxy: Arc<RpcProxy>, addr: SocketAddr) -> Router {
    let app = Arc::new(App {
        proxy,
        started: Instant::now(),
        port: addr.port(),
    });
    Router::new()
        .route("/rpc/{network}", post(rpc))
        .route("/api/status", get(status))
        .route("/api/flows", get(flows))
        .route("/api/events", get(events))
        .route("/api/report", get(report))
        .route("/api/ip-echo", get(ip_echo))
        .fallback(get(console_file))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(app.clone(), local_only))
        .with_state(app)
}

/// Binds the configured loopback address and serves until `stop` resolves.
pub async fn serve(
    proxy: Arc<RpcProxy>,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let addr = proxy.config().listen_addr;
    ensure!(
        addr.ip().is_loopback(),
        "listen_addr must be a loopback address"
    );
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    let addr = listener.local_addr()?;
    tracing::info!("listening on http://{addr}");
    let app = router(proxy.clone(), addr);
    // No graceful drain: an open /api/events stream would hold it forever.
    tokio::select! {
        r = async { axum::serve(listener, app).await } => r?,
        _ = stop => {}
    }
    proxy.guard().shutdown().await;
    Ok(())
}

/// A page from any site can send requests to a loopback port, and DNS rebinding can make
/// them look same-origin, so both Host and Origin are checked.
async fn local_only(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if !host_ok(headers, app.port) {
        return refuse("host header is not a loopback name");
    }
    let allowed = &app.proxy.config().allowed_origins;
    let origin = headers.get(header::ORIGIN).cloned();
    let extra = match &origin {
        None => {
            if headers
                .get("sec-fetch-site")
                .is_some_and(|v| v == "cross-site")
            {
                return refuse("cross-site request");
            }
            None
        }
        Some(o) if own_origin(o, app.port) => None,
        Some(o) if allowed.iter().any(|a| a.as_bytes() == o.as_bytes()) => Some(o.clone()),
        Some(_) => return refuse("origin is not allowed"),
    };
    let preflight = req.method() == Method::OPTIONS && extra.is_some();
    let mut resp = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    if let Some(origin) = extra {
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(header::VARY, HeaderValue::from_static("origin"));
        if preflight {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("content-type"),
            );
        }
    }
    resp
}

fn refuse(reason: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error": reason}))).into_response()
}

fn local_names(port: u16) -> [String; 3] {
    [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
}

fn host_ok(headers: &HeaderMap, port: u16) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    local_names(port)
        .iter()
        .any(|n| host.as_bytes().eq_ignore_ascii_case(n.as_bytes()))
}

fn own_origin(origin: &HeaderValue, port: u16) -> bool {
    local_names(port)
        .iter()
        .any(|n| origin.as_bytes() == format!("http://{n}").as_bytes())
}

async fn rpc(State(app): State<Arc<App>>, Path(network): Path<String>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        let err = json!({"jsonrpc": "2.0", "id": null,
            "error": {"code": -32700, "message": "parse error"}});
        return (StatusCode::BAD_REQUEST, Json(err)).into_response();
    };
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    match app.proxy.call(&network, body).await {
        Ok(Value::Null) => StatusCode::NO_CONTENT.into_response(),
        Ok(v) => Json(v).into_response(),
        Err(e) => (status_of(&e), Json(e.to_json(id))).into_response(),
    }
}

fn status_of(e: &ProxyError) -> StatusCode {
    match e {
        ProxyError::UnknownNetwork(_) => StatusCode::NOT_FOUND,
        ProxyError::InvalidRequest(_) => StatusCode::BAD_REQUEST,
        ProxyError::MethodRefused(_) => StatusCode::FORBIDDEN,
        ProxyError::Upstream { .. } => StatusCode::BAD_GATEWAY,
        ProxyError::BroadcastUnknown { .. } => StatusCode::GATEWAY_TIMEOUT,
        ProxyError::Transport(t) => transport_status(t),
    }
}

fn transport_status(e: &TransportError) -> StatusCode {
    match e {
        TransportError::NotReady(_) => StatusCode::SERVICE_UNAVAILABLE,
        TransportError::Denied(_) => StatusCode::FORBIDDEN,
        TransportError::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
        TransportError::Io(_) => StatusCode::BAD_GATEWAY,
    }
}

async fn status(State(app): State<Arc<App>>) -> Json<Value> {
    let guard = app.proxy.guard();
    let readiness = guard.readiness();
    Json(json!({
        "transport": guard.kind(),
        "ready": readiness.is_ready(),
        "state": match &readiness {
            crate::transport::Readiness::Connecting => "connecting",
            crate::transport::Readiness::Ready => "ready",
            crate::transport::Readiness::Down(_) => "down",
        },
        "reason": match &readiness {
            crate::transport::Readiness::Down(reason) => Some(reason),
            _ => None,
        },
        "exit_ip_masked": guard.exit_ip_masked(),
        "uptime_s": app.started.elapsed().as_secs(),
        "fail_closed": guard.kind() != TransportKind::Clearnet,
        "warnings": app.proxy.config().warnings(),
    }))
}

async fn flows(State(app): State<Arc<App>>) -> Response {
    match app.proxy.guard().audit().recent(FLOWS_LIMIT) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => {
            tracing::error!("audit read failed: {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = app.proxy.guard().audit().subscribe();
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(flow) => {
                    let event = Event::default().json_data(&flow).unwrap_or_default();
                    return Some((Ok(event), rx));
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn console_file(State(app): State<Arc<App>>, uri: Uri) -> Response {
    console::serve(&app.proxy.config().console_dir, uri.path()).await
}

async fn report(State(app): State<Arc<App>>) -> Response {
    let text = tokio::fs::read(&app.proxy.config().report_path).await;
    match text.map(|t| serde_json::from_slice::<Value>(&t)) {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(_)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "report file is not valid json"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "no report has been generated"})),
        )
            .into_response(),
    }
}

/// One fresh request per call. The address belongs to the exit gateway; on a clearnet
/// transport it would be the user's own, so that case is refused.
async fn ip_echo(State(app): State<Arc<App>>) -> Response {
    if app.proxy.guard().kind() == TransportKind::Clearnet {
        return refuse("not available without the mixnet");
    }
    match app.proxy.exit_ip().await {
        Ok(ip) => Json(json!({"ip": ip})).into_response(),
        Err(e) => (transport_status(&e), Json(json!({"error": e.to_string()}))).into_response(),
    }
}
