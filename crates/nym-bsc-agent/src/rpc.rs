use alloy_primitives::U256;
use async_trait::async_trait;
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::ToolError;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct RpcFailure {
    pub message: String,
    /// False only when no request byte can have left.
    pub maybe_sent: bool,
}

#[async_trait]
pub trait ChainRpc: Send + Sync {
    async fn call(&self, network: &str, body: Value) -> Result<Value, RpcFailure>;

    /// Asks different read hosts until `want` of them have given a result.
    async fn call_hosts(&self, network: &str, body: Value, want: usize) -> HostReplies;
}

#[derive(Debug, Clone, Default)]
pub struct HostReplies {
    /// Different hosts in the config.
    pub hosts: usize,
    /// At most one result per host.
    pub results: Vec<Value>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GatewayStatus {
    pub transport: String,
    pub ready: bool,
    pub exit_ip_masked: Option<String>,
    pub fail_closed: bool,
    pub recent_flows: Vec<Value>,
}

#[async_trait]
pub trait StatusSource: Send + Sync {
    async fn status(&self, flow_limit: usize) -> GatewayStatus;
}

#[derive(Debug, Clone)]
pub enum CallError {
    /// The node answered with a JSON-RPC error.
    Rejected {
        message: String,
        data: Option<String>,
    },
    /// No usable answer.
    Failed(RpcFailure),
}

impl From<CallError> for ToolError {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Rejected { message, .. } => ToolError::new("rpc_error", message),
            CallError::Failed(e) => ToolError::new("transport_error", e.message),
        }
    }
}

pub async fn request(
    rpc: &dyn ChainRpc,
    network: &str,
    method: &str,
    params: Value,
) -> Result<Value, CallError> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut reply = rpc.call(network, body).await.map_err(|e| {
        CallError::Failed(RpcFailure {
            message: clean(&e.message),
            ..e
        })
    })?;
    if let Some(error) = reply.get("error").filter(|e| !e.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no message");
        let data = error
            .get("data")
            .and_then(Value::as_str)
            .filter(|d| is_hex(d) && d.len() <= 1024)
            .map(str::to_owned);
        return Err(CallError::Rejected {
            message: clean(message),
            data,
        });
    }
    match reply.get_mut("result") {
        Some(result) => Ok(result.take()),
        None => Err(CallError::Failed(RpcFailure {
            message: "malformed JSON-RPC reply".into(),
            maybe_sent: true,
        })),
    }
}

/// Node-supplied text ends up in front of a model, so keep it short and printable.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(300)
        .collect()
}

pub fn is_hex(text: &str) -> bool {
    text.strip_prefix("0x")
        .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn quantity(value: &Value) -> Result<U256, ToolError> {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("0x"))
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .and_then(|s| U256::from_str_radix(s, 16).ok())
        .ok_or_else(|| ToolError::new("rpc_error", "node returned a malformed quantity"))
}

pub fn quantity_u64(value: &Value) -> Result<u64, ToolError> {
    u64::try_from(quantity(value)?)
        .map_err(|_| ToolError::new("rpc_error", "node returned an out-of-range quantity"))
}

/// Copies hex-valued fields only. Anything else a node puts there is dropped.
pub fn hex_fields(source: &Value, names: &[&str]) -> serde_json::Map<String, Value> {
    names
        .iter()
        .map(|name| {
            let value = source
                .get(*name)
                .filter(|v| v.as_str().is_some_and(is_hex))
                .cloned()
                .unwrap_or(Value::Null);
            (name.to_string(), value)
        })
        .collect()
}

pub fn format_ether(wei: U256) -> String {
    alloy_primitives::utils::format_ether(wei)
}
