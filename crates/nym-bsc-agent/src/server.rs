use std::sync::Arc;

use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use schemars::JsonSchema;

use crate::tools::*;

const INSTRUCTIONS: &str = "Reads BNB Chain state and makes payments from a limited vault. \
Requests leave through the transport shown by privacy_status. Payments are public onchain; \
the transport hides the sender's IP address, not the transaction.";

#[derive(Clone)]
pub struct McpGateway {
    gateway: Arc<Gateway>,
}

impl McpGateway {
    pub fn new(gateway: Gateway) -> Self {
        Self {
            gateway: Arc::new(gateway),
        }
    }

    /// Runs until the client closes stdin. Logs must go to stderr: stdout carries the protocol.
    pub async fn serve_stdio(self) -> Result<(), String> {
        let service = self
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| e.to_string())?;
        service.waiting().await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn tool<A: JsonSchema + 'static>(name: &'static str, description: &'static str) -> Tool {
    let mut hints = ToolAnnotations::new();
    hints.read_only_hint = Some(name != "send_payment");
    hints.destructive_hint = Some(name == "send_payment");
    hints.idempotent_hint = Some(name != "prepare_payment");
    hints.open_world_hint = Some(name != "privacy_status");
    Tool::new(name, description, schema_for_type::<A>()).with_annotations(hints)
}

pub fn tool_list() -> Vec<Tool> {
    vec![
        tool::<BalanceArgs>("get_balance", "Native coin balance of an address at the latest block."),
        tool::<BlockArgs>("get_block", "Block header summary by number, or the latest block."),
        tool::<CallArgs>("call_contract", "Read-only contract call (eth_call). Returns raw ABI-encoded hex."),
        tool::<LogsArgs>("get_logs", "Event logs of one contract over at most 5000 blocks. Returns at most 200 logs."),
        tool::<FeeArgs>("estimate_fee", "Gas and fee estimate for a transaction. Sends nothing."),
        tool::<ReceiptArgs>("get_transaction_receipt", "Receipt of a transaction, or status not_found while it is pending."),
        tool::<StatusArgs>("privacy_status", "Transport kind, tunnel readiness, masked exit IP and recent outbound flows."),
        tool::<PrepareArgs>("prepare_payment", "Checks a vault payment against its limits and returns a payment_id. Signs and sends nothing. The vault pays each reference once: always reuse the same reference for the same bill, and never invent a new one to retry."),
        tool::<SendArgs>("send_payment", "Signs and broadcasts a prepared vault payment. Moves funds. Call it again with the same payment_id to check the outcome; that cannot pay twice."),
    ]
}

impl ServerHandler for McpGateway {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "nym-bsc-proxy",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tool_list()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tool_list().into_iter().find(|t| t.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        // Spawned so that a client cancelling the call cannot drop a payment between
        // signing and recording it.
        let gateway = self.gateway.clone();
        let name = request.name.to_string();
        let outcome = tokio::spawn(async move { gateway.call(&name, arguments).await })
            .await
            .map_err(|_| ErrorData::internal_error("tool crashed", None))?;
        match outcome {
            None => Err(ErrorData::invalid_params("Unknown tool", None)),
            Some(Ok(value)) => Ok(CallToolResult::structured(value).into()),
            Some(Err(e)) => {
                tracing::info!(tool = %request.name, code = e.code, "tool call refused");
                Ok(CallToolResult::structured_error(e.to_json()).into())
            }
        }
    }
}
