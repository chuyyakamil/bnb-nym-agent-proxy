//! MCP gateway and policy-limited wallet for AI agents on BNB Chain.

pub mod app;
pub mod config;
pub mod error;
pub mod journal;
pub mod key;
pub mod payments;
pub mod rpc;
pub mod server;
pub mod tools;

pub use config::AgentConfig;
pub use error::ToolError;
pub use rpc::{ChainRpc, GatewayStatus, HostReplies, RpcFailure, StatusSource};
pub use server::McpGateway;
pub use tools::{Gateway, NetworkInfo};
