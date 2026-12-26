use std::collections::BTreeMap;
use std::sync::Arc;

use alloy_primitives::{Address, Bytes, B256, U256};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::error::ToolError;
use crate::payments::{payments_disabled, receipt_matches, PaymentRequest, Wallet};
use crate::rpc::{
    format_ether, hex_fields, is_hex, quantity, quantity_u64, request, ChainRpc, StatusSource,
};

const MAX_LOG_RANGE: u64 = 5_000;
const MAX_LOGS: usize = 200;
const MAX_CALLDATA: usize = 16 * 1024;
const MAX_RETURN_HEX: usize = 64 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BalanceArgs {
    /// Network name from the gateway config, for example "bsc-testnet".
    pub network: String,
    /// 0x-prefixed account address.
    pub address: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlockArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// Block number. Leave out for the latest block.
    pub number: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// Contract address.
    pub to: String,
    /// ABI-encoded calldata as 0x-prefixed hex.
    pub data: String,
    /// Optional caller address for the simulation.
    pub from: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogsArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// Contract that emitted the logs.
    pub address: String,
    /// First block, inclusive.
    pub from_block: u64,
    /// Last block, inclusive. At most 5000 blocks per call.
    pub to_block: u64,
    /// Optional event signature hash (topic 0).
    pub topic0: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeeArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// Destination address.
    pub to: String,
    /// Sender address. Needed when the call checks its caller.
    pub from: Option<String>,
    /// Optional calldata as 0x-prefixed hex.
    pub data: Option<String>,
    /// Optional value in wei, as a decimal string.
    pub value_wei: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReceiptArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// 0x-prefixed transaction hash.
    pub tx_hash: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusArgs {
    /// How many recent flows to list, 0 to 50. Default 10.
    pub flows: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrepareArgs {
    /// Network name from the gateway config.
    pub network: String,
    /// Recipient. Must already be on the vault's recipient list.
    pub to: String,
    /// Amount in wei, as a decimal string.
    pub amount_wei: String,
    /// The bill's own invoice or order id, copied exactly. Always use the same reference for the
    /// same bill, also when retrying: the vault pays each reference once.
    pub reference: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendArgs {
    /// The payment_id returned by prepare_payment.
    pub payment_id: String,
}

#[derive(Clone, Copy, Debug)]
pub struct NetworkInfo {
    pub chain_id: u64,
    /// Whether the config names a host that serves eth_getLogs.
    pub has_log_rpc: bool,
}

pub struct Gateway {
    rpc: Arc<dyn ChainRpc>,
    status: Arc<dyn StatusSource>,
    networks: BTreeMap<String, NetworkInfo>,
    wallet: Option<Wallet>,
}

fn args<T: DeserializeOwned>(arguments: Map<String, Value>) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(arguments))
        .map_err(|e| ToolError::invalid(crate::rpc::clean(&e.to_string())))
}

fn address(field: &str, text: &str) -> Result<Address, ToolError> {
    let bad = || ToolError::invalid(format!("{field} must be a 0x-prefixed 20-byte address"));
    if text.len() != 42 || !is_hex(text) {
        return Err(bad());
    }
    let parsed: Address = text.parse().map_err(|_| bad())?;
    let digits = &text[2..];
    let mixed = digits.bytes().any(|b| b.is_ascii_lowercase())
        && digits.bytes().any(|b| b.is_ascii_uppercase());
    if mixed && parsed.to_checksum(None) != text {
        return Err(ToolError::invalid(format!(
            "{field} has a wrong EIP-55 checksum"
        )));
    }
    Ok(parsed)
}

fn hash(field: &str, text: &str) -> Result<B256, ToolError> {
    if text.len() != 66 || !is_hex(text) {
        return Err(ToolError::invalid(format!(
            "{field} must be a 0x-prefixed 32-byte hash"
        )));
    }
    text.parse()
        .map_err(|_| ToolError::invalid(format!("{field} must be a 0x-prefixed 32-byte hash")))
}

fn calldata(text: &str) -> Result<Bytes, ToolError> {
    if !is_hex(text) || text.len() % 2 != 0 || text.len() > 2 + 2 * MAX_CALLDATA {
        return Err(ToolError::invalid(
            "data must be 0x-prefixed hex of at most 16384 bytes",
        ));
    }
    text.parse()
        .map_err(|_| ToolError::invalid("data is not valid hex"))
}

fn wei(field: &str, text: &str) -> Result<U256, ToolError> {
    if text.is_empty() || text.len() > 78 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ToolError::invalid(format!(
            "{field} must be a decimal string of wei"
        )));
    }
    U256::from_str_radix(text, 10).map_err(|_| ToolError::invalid(format!("{field} is too large")))
}

fn reference(text: String) -> Result<String, ToolError> {
    let printable = text.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    if text.is_empty() || text.len() > 128 || !printable || text.trim() != text {
        return Err(ToolError::invalid(
            "reference must be 1 to 128 printable ASCII characters with no space at either end",
        ));
    }
    Ok(text)
}

impl Gateway {
    pub fn new(
        rpc: Arc<dyn ChainRpc>,
        status: Arc<dyn StatusSource>,
        networks: BTreeMap<String, NetworkInfo>,
        wallet: Option<Wallet>,
    ) -> Self {
        Self {
            rpc,
            status,
            networks,
            wallet,
        }
    }

    fn chain_id(&self, network: &str) -> Result<u64, ToolError> {
        Ok(self.info(network)?.chain_id)
    }

    fn info(&self, network: &str) -> Result<NetworkInfo, ToolError> {
        self.networks.get(network).copied().ok_or_else(|| {
            let known: Vec<&str> = self.networks.keys().map(String::as_str).collect();
            ToolError::invalid(format!(
                "unknown network; configured networks: {}",
                known.join(", ")
            ))
        })
    }

    async fn rpc(&self, network: &str, method: &str, params: Value) -> Result<Value, ToolError> {
        Ok(request(&*self.rpc, network, method, params).await?)
    }

    /// `None` means there is no tool of that name.
    pub async fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Option<Result<Value, ToolError>> {
        Some(match name {
            "get_balance" => self.get_balance(arguments).await,
            "get_block" => self.get_block(arguments).await,
            "call_contract" => self.call_contract(arguments).await,
            "get_logs" => self.get_logs(arguments).await,
            "estimate_fee" => self.estimate_fee(arguments).await,
            "get_transaction_receipt" => self.receipt(arguments).await,
            "privacy_status" => self.privacy_status(arguments).await,
            "prepare_payment" => self.prepare(arguments).await,
            "send_payment" => self.send(arguments).await,
            _ => return None,
        })
    }

    async fn get_balance(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: BalanceArgs = args(arguments)?;
        let chain_id = self.chain_id(&a.network)?;
        let who = address("address", &a.address)?;
        let balance = quantity(
            &self
                .rpc(&a.network, "eth_getBalance", json!([who, "latest"]))
                .await?,
        )?;
        Ok(json!({
            "network": a.network,
            "chain_id": chain_id,
            "address": who,
            "balance_wei": balance.to_string(),
            "balance": format_ether(balance),
        }))
    }

    async fn get_block(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: BlockArgs = args(arguments)?;
        self.chain_id(&a.network)?;
        let tag = a
            .number
            .map_or("latest".to_string(), |n| format!("0x{n:x}"));
        let block = self
            .rpc(&a.network, "eth_getBlockByNumber", json!([tag, false]))
            .await?;
        if block.is_null() {
            return Err(ToolError::new("not_found", "the node has no such block"));
        }
        let mut out = hex_fields(&block, &["hash", "parentHash", "miner", "baseFeePerGas"]);
        for (from, to) in [
            ("number", "number"),
            ("timestamp", "timestamp"),
            ("gasUsed", "gas_used"),
            ("gasLimit", "gas_limit"),
        ] {
            out.insert(to.into(), json!(quantity_u64(&block[from])?));
        }
        let count = block["transactions"].as_array().map_or(0, Vec::len);
        out.insert("transaction_count".into(), json!(count));
        out.insert("network".into(), json!(a.network));
        Ok(Value::Object(out))
    }

    async fn call_contract(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: CallArgs = args(arguments)?;
        self.chain_id(&a.network)?;
        let mut tx = json!({"to": address("to", &a.to)?, "data": calldata(&a.data)?});
        if let Some(from) = &a.from {
            tx["from"] = json!(address("from", from)?);
        }
        let result = self
            .rpc(&a.network, "eth_call", json!([tx, "latest"]))
            .await?;
        match result.as_str() {
            Some(data) if is_hex(data) && data.len() <= MAX_RETURN_HEX => {
                Ok(json!({"network": a.network, "result": data}))
            }
            Some(data) if is_hex(data) => Err(ToolError::new(
                "result_too_large",
                "the call returned over 32 KiB",
            )),
            _ => Err(ToolError::new(
                "rpc_error",
                "node returned a malformed call result",
            )),
        }
    }

    async fn get_logs(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: LogsArgs = args(arguments)?;
        if !self.info(&a.network)?.has_log_rpc {
            return Err(ToolError::new(
                "no_log_host",
                format!(
                    "{} has no log_rpcs in the config, so logs cannot be read",
                    a.network
                ),
            ));
        }
        if a.to_block < a.from_block || a.to_block - a.from_block >= MAX_LOG_RANGE {
            return Err(ToolError::invalid(
                "the block range must cover 1 to 5000 blocks",
            ));
        }
        let mut filter = json!({
            "address": address("address", &a.address)?,
            "fromBlock": format!("0x{:x}", a.from_block),
            "toBlock": format!("0x{:x}", a.to_block),
        });
        if let Some(topic) = &a.topic0 {
            filter["topics"] = json!([hash("topic0", topic)?]);
        }
        let reply = self.rpc(&a.network, "eth_getLogs", json!([filter])).await?;
        let all = reply
            .as_array()
            .ok_or_else(|| ToolError::new("rpc_error", "node returned a malformed log list"))?;
        let logs: Vec<Value> = all.iter().take(MAX_LOGS).map(clean_log).collect();
        Ok(json!({
            "network": a.network,
            "total": all.len(),
            "truncated": all.len() > logs.len(),
            "logs": logs,
        }))
    }

    async fn estimate_fee(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: FeeArgs = args(arguments)?;
        self.chain_id(&a.network)?;
        let mut tx = json!({"to": address("to", &a.to)?});
        if let Some(from) = &a.from {
            tx["from"] = json!(address("from", from)?);
        }
        if let Some(data) = &a.data {
            tx["data"] = json!(calldata(data)?);
        }
        if let Some(value) = &a.value_wei {
            tx["value"] = json!(wei("value_wei", value)?);
        }
        let gas = quantity_u64(&self.rpc(&a.network, "eth_estimateGas", json!([tx])).await?)?;
        let price = quantity(&self.rpc(&a.network, "eth_gasPrice", json!([])).await?)?;
        let fee = price.checked_mul(U256::from(gas)).ok_or_else(|| {
            ToolError::new("rpc_error", "node returned an out-of-range gas price")
        })?;
        Ok(json!({
            "network": a.network,
            "gas": gas,
            "gas_price_wei": price.to_string(),
            "fee_wei": fee.to_string(),
            "fee": format_ether(fee),
        }))
    }

    async fn receipt(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: ReceiptArgs = args(arguments)?;
        self.chain_id(&a.network)?;
        let tx = hash("tx_hash", &a.tx_hash)?;
        let receipt = self
            .rpc(&a.network, "eth_getTransactionReceipt", json!([tx]))
            .await?;
        if receipt.is_null() {
            return Ok(json!({"network": a.network, "tx_hash": tx, "status": "not_found"}));
        }
        if !receipt_matches(&receipt, tx) {
            return Err(ToolError::new(
                "rpc_error",
                "node returned a receipt for another transaction",
            ));
        }
        let status = match receipt["status"].as_str() {
            Some("0x1") => "success",
            Some("0x0") => "reverted",
            _ => {
                return Err(ToolError::new(
                    "rpc_error",
                    "node returned a receipt without a status",
                ))
            }
        };
        let logs = receipt["logs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut out = hex_fields(&receipt, &["blockHash", "from", "to", "contractAddress"]);
        out.insert("network".into(), json!(a.network));
        out.insert("tx_hash".into(), json!(tx));
        out.insert("status".into(), json!(status));
        out.insert(
            "block_number".into(),
            json!(quantity_u64(&receipt["blockNumber"])?),
        );
        out.insert("gas_used".into(), json!(quantity_u64(&receipt["gasUsed"])?));
        out.insert("log_count".into(), json!(logs.len()));
        out.insert(
            "logs".into(),
            logs.iter().take(MAX_LOGS).map(clean_log).collect(),
        );
        Ok(Value::Object(out))
    }

    async fn privacy_status(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: StatusArgs = args(arguments)?;
        let status = self.status.status(a.flows.unwrap_or(10).min(50)).await;
        let mut out = serde_json::to_value(status)
            .map_err(|_| ToolError::new("internal", "could not read the gateway status"))?;
        out["payments_enabled"] = json!(self.wallet.is_some());
        Ok(out)
    }

    async fn prepare(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: PrepareArgs = args(arguments)?;
        let wallet = self.wallet.as_ref().ok_or_else(payments_disabled)?;
        wallet
            .prepare(PaymentRequest {
                chain_id: self.chain_id(&a.network)?,
                network: a.network,
                to: address("to", &a.to)?,
                amount: wei("amount_wei", &a.amount_wei)?,
                reference: reference(a.reference)?,
            })
            .await
    }

    async fn send(&self, arguments: Map<String, Value>) -> Result<Value, ToolError> {
        let a: SendArgs = args(arguments)?;
        let wallet = self.wallet.as_ref().ok_or_else(payments_disabled)?;
        wallet.send(&a.payment_id).await
    }
}

fn clean_log(log: &Value) -> Value {
    let mut out = hex_fields(
        log,
        &[
            "address",
            "data",
            "blockNumber",
            "transactionHash",
            "logIndex",
        ],
    );
    let topics: Vec<&Value> = log["topics"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter(|v| v.as_str().is_some_and(is_hex))
                .collect()
        })
        .unwrap_or_default();
    out.insert("topics".into(), json!(topics));
    if out["data"].as_str().is_some_and(|d| d.len() > 4096) {
        out.insert("data".into(), Value::Null);
        out.insert("data_omitted".into(), json!("over 2 KiB"));
    }
    Value::Object(out)
}
