//! Wires the core proxy, the tools and the wallet together from one config file.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nym_bsc_core::audit::AuditLog;
use nym_bsc_core::config::Config;
use nym_bsc_core::guard::Guard;
use nym_bsc_core::proxy::{ProxyError, RpcProxy};
use nym_bsc_core::transport::{
    self, FlowClass, OutboundRequest, Transport, TransportError, TransportKind,
};
use serde_json::Value;
use url::Url;

use crate::config::AgentConfig;
use crate::payments::Wallet;
use crate::rpc::{ChainRpc, GatewayStatus, HostReplies, RpcFailure, StatusSource};
use crate::tools::{Gateway, NetworkInfo};

pub struct App {
    pub config: Arc<Config>,
    pub audit: Arc<AuditLog>,
    pub proxy: Arc<RpcProxy>,
}

impl App {
    pub fn new(config: Config) -> Result<Self, String> {
        let transport = transport::from_config(&config).map_err(|e| format!("{e:#}"))?;
        Self::with_transport(config, transport)
    }

    pub fn with_transport(config: Config, transport: Arc<dyn Transport>) -> Result<Self, String> {
        let text = |e| format!("{e:#}");
        let audit = Arc::new(AuditLog::open(&config.audit_db_path).map_err(text)?);
        let config = Arc::new(config);
        let proxy =
            Arc::new(RpcProxy::new(config.clone(), transport, audit.clone()).map_err(text)?);
        Ok(Self {
            config,
            audit,
            proxy,
        })
    }

    fn rpc(&self) -> Arc<dyn ChainRpc> {
        Arc::new(ProxyRpc {
            proxy: self.proxy.clone(),
            config: self.config.clone(),
        })
    }

    /// None when payments are off. Reads the key only when they are on.
    pub fn wallet(&self) -> Result<Option<Wallet>, String> {
        let payments = AgentConfig::from_yaml(self.config.agent.as_ref())?.payments;
        if !payments.enabled {
            return Ok(None);
        }
        for chain_id in payments.vaults.keys() {
            if !self
                .config
                .networks
                .values()
                .any(|n| n.chain_id == *chain_id)
            {
                return Err(format!(
                    "agent.payments: no network has chain id {chain_id}"
                ));
            }
        }
        let signer = crate::key::load(&payments)?;
        Ok(Some(Wallet::new(payments, signer, self.rpc())))
    }

    pub fn gateway(&self) -> Result<Gateway, String> {
        let wallet = self.wallet()?;
        let networks = self
            .config
            .networks
            .iter()
            .map(|(name, n)| {
                let info = NetworkInfo {
                    chain_id: n.chain_id,
                    has_log_rpc: !n.log_rpcs.is_empty(),
                };
                (name.clone(), info)
            })
            .collect();
        let status = Arc::new(CoreStatus {
            proxy: self.proxy.clone(),
        });
        Ok(Gateway::new(self.rpc(), status, networks, wallet))
    }

    /// Looks up the exit address once the tunnel is up, so privacy_status can show it.
    pub fn spawn_exit_ip_lookup(&self) {
        let (proxy, config) = (self.proxy.clone(), self.config.clone());
        tokio::spawn(async move {
            let limit = Duration::from_millis(config.tunnel_connect_timeout_ms);
            if transport::wait_ready(proxy.guard(), limit).await.is_err() {
                return;
            }
            if let Err(e) = proxy.exit_ip().await {
                tracing::warn!("exit address lookup failed: {e}");
            }
        });
    }
}

/// One JSON-RPC read from one given host, with no retry.
pub async fn ask_host(guard: &Guard, url: &Url, body: &Value) -> Result<Value, String> {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    let request = OutboundRequest {
        flow: FlowClass::RpcRead,
        method: http::Method::POST,
        url: url.clone(),
        headers,
        body: body.to_string().into(),
    };
    let reply = guard
        .send_labeled(request, body["method"].as_str())
        .await
        .map_err(|e| e.to_string())?;
    let mut json: Value = serde_json::from_slice(&reply.body)
        .map_err(|_| format!("HTTP {} without JSON", reply.status))?;
    match json["result"].take() {
        Value::Null => Err("no result in the reply".into()),
        result => Ok(result),
    }
}

struct ProxyRpc {
    proxy: Arc<RpcProxy>,
    config: Arc<Config>,
}

#[async_trait]
impl ChainRpc for ProxyRpc {
    async fn call(&self, network: &str, body: Value) -> Result<Value, RpcFailure> {
        self.proxy
            .call(network, body)
            .await
            .map_err(|e| RpcFailure {
                message: e.to_string(),
                // Denied is not enough: a redirect to a refused host is reported after the
                // request was delivered.
                maybe_sent: !matches!(
                    &e,
                    ProxyError::Transport(TransportError::NotReady(_))
                        | ProxyError::UnknownNetwork(_)
                        | ProxyError::InvalidRequest(_)
                        | ProxyError::MethodRefused(_)
                ),
            })
    }

    async fn call_hosts(&self, network: &str, body: Value, want: usize) -> HostReplies {
        let mut out = HostReplies::default();
        let Some(net) = self.config.networks.get(network) else {
            return out;
        };
        let mut left: Vec<&Url> = Vec::new();
        for url in &net.read_rpcs {
            if !left.iter().any(|u| u.host_str() == url.host_str()) {
                left.push(url);
            }
        }
        out.hosts = left.len();
        let limit = Duration::from_millis(self.config.request_timeout_ms);
        for _ in 0..2 {
            let mut failed = Vec::new();
            for url in left {
                if out.results.len() >= want {
                    return out;
                }
                if let Err(e) = transport::wait_ready(self.proxy.guard(), limit).await {
                    out.last_error = Some(e.to_string());
                    return out;
                }
                match ask_host(self.proxy.guard(), url, &body).await {
                    Ok(v) => out.results.push(v),
                    Err(e) => {
                        out.last_error = Some(e);
                        failed.push(url);
                    }
                }
            }
            left = failed;
        }
        out
    }
}

struct CoreStatus {
    proxy: Arc<RpcProxy>,
}

pub fn kind_name(kind: TransportKind) -> &'static str {
    match kind {
        TransportKind::Nym => "nym",
        TransportKind::Simulated => "simulated",
        TransportKind::Clearnet => "clearnet",
    }
}

#[async_trait]
impl StatusSource for CoreStatus {
    async fn status(&self, flow_limit: usize) -> GatewayStatus {
        let guard = self.proxy.guard();
        let recent = guard.audit().recent(flow_limit).unwrap_or_default();
        GatewayStatus {
            transport: kind_name(guard.kind()).into(),
            ready: guard.readiness().is_ready(),
            exit_ip_masked: guard.exit_ip_masked(),
            fail_closed: true,
            recent_flows: recent
                .iter()
                .filter_map(|f| serde_json::to_value(f).ok())
                .collect(),
        }
    }
}

impl App {
    pub fn guard(&self) -> &nym_bsc_core::guard::Guard {
        self.proxy.guard()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nym_bsc_core::transport::OutboundResponse;

    /// a.invalid always fails, b.invalid fails once. Answers name the host.
    #[derive(Default)]
    struct Hosts(std::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl Transport for Hosts {
        fn kind(&self) -> TransportKind {
            TransportKind::Simulated
        }

        async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
            let host = req.url.host_str().unwrap().to_string();
            let mut asked = self.0.lock().unwrap();
            asked.push(host.clone());
            let times = asked.iter().filter(|h| **h == host).count();
            if host == "a.invalid" || (host == "b.invalid" && times == 1) {
                return Err(TransportError::Io("down".into()));
            }
            Ok(OutboundResponse {
                status: http::StatusCode::OK,
                headers: http::HeaderMap::new(),
                body: serde_json::json!({"result": host}).to_string().into(),
            })
        }
    }

    #[tokio::test]
    async fn call_hosts_counts_each_host_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_yaml(&format!(
            r#"
transport_mode: simulated
allow_hosts: [a.invalid, b.invalid, c.invalid, d.invalid, api.ipify.org]
audit_db_path: "{}/audit.db"
networks:
  t:
    chain_id: 97
    read_rpcs: ["https://a.invalid", "https://c.invalid/1", "https://c.invalid/2", "https://b.invalid"]
    broadcast_rpcs: ["https://d.invalid"]
"#,
            dir.path().display()
        ))
        .unwrap();
        let app = App::with_transport(config, Arc::new(Hosts::default())).unwrap();
        let body = serde_json::json!({"method": "eth_getTransactionCount"});
        let got = app.rpc().call_hosts("t", body.clone(), 2).await;
        assert_eq!(got.hosts, 3);
        assert_eq!(got.results, ["c.invalid", "b.invalid"]);
        let got = app.rpc().call_hosts("t", body, 3).await;
        assert_eq!(got.results.len(), 2);
        assert!(got.last_error.is_some());
    }
}
