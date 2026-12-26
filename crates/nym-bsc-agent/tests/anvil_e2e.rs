//! Vault payment through the MCP tools against a local anvil chain.
//!
//! `LoopbackTransport` below opens a plain TCP connection to anvil on 127.0.0.1. It exists only
//! in this test file: no mixnet is involved and nothing here says anything about privacy.
//! Needs `anvil` on PATH. Run with `cargo test -p nym-bsc-agent --test anvil_e2e -- --ignored`.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use alloy_primitives::{Address, U256};
use alloy_sol_types::{sol, SolCall, SolValue};
use async_trait::async_trait;
use nym_bsc_agent::app;
use nym_bsc_agent::payments::{PaymentRequest, Wallet};
use nym_bsc_agent::McpGateway;
use nym_bsc_core::config::Config;
use nym_bsc_core::transport::*;
use rmcp::model::CallToolRequestParams;
use rmcp::ServiceExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

sol! {
    function setRecipient(address recipient, bool allowed) external;
    function pause(bool paused) external;
    function pay(address to, uint256 amount, bytes32 memo) external;
}

// Accounts 0 and 1 of anvil's public dev mnemonic. Worthless anywhere else.
const OWNER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";
const AGENT: &str = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8";
const AGENT_KEY: &str = "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const SHOP: &str = "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC";
const PORT: u16 = 18611;

struct LoopbackTransport;

#[async_trait]
impl Transport for LoopbackTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Simulated
    }

    async fn send(&self, req: OutboundRequest) -> Result<OutboundResponse, TransportError> {
        let body = post(&req.body)
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        Ok(OutboundResponse {
            status: http::StatusCode::OK,
            headers: http::HeaderMap::new(),
            body: body.into(),
        })
    }
}

async fn post(body: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await?;
    let head = format!(
        "POST / HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await?;
    s.write_all(body).await?;
    let mut reply = Vec::new();
    s.read_to_end(&mut reply).await?;
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(std::io::ErrorKind::InvalidData)?;
    Ok(reply.split_off(split + 4))
}

async fn owner_rpc(method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let reply: Value =
        serde_json::from_slice(&post(body.to_string().as_bytes()).await.unwrap()).unwrap();
    assert!(reply["error"].is_null(), "{method}: {reply}");
    reply["result"].clone()
}

/// Anvil can return a hash before the receipt exists.
async fn mined(hash: &Value) -> Value {
    for _ in 0..50 {
        let receipt = owner_rpc("eth_getTransactionReceipt", json!([hash])).await;
        if !receipt.is_null() {
            return receipt;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no receipt for {hash}");
}

/// Sent from anvil's unlocked owner account.
async fn owner_tx(mut tx: Value) -> Value {
    tx["from"] = json!(OWNER);
    let hash = owner_rpc("eth_sendTransaction", json!([tx])).await;
    let receipt = mined(&hash).await;
    assert_eq!(receipt["status"], "0x1", "{receipt}");
    receipt
}

struct Anvil(Child);

impl Drop for Anvil {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_anvil() -> Anvil {
    let child = Command::new("anvil")
        .args([
            "--chain-id",
            "31337",
            "--host",
            "127.0.0.1",
            "--port",
            &PORT.to_string(),
        ])
        .stdout(Stdio::null())
        .spawn()
        .expect("anvil on PATH");
    let guard = Anvil(child);
    for _ in 0..50 {
        if post(br#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}"#)
            .await
            .is_ok()
        {
            return guard;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("anvil did not start");
}

async fn deploy_vault() -> Address {
    let artifact: Value = serde_json::from_str(include_str!(
        "../../../contracts/artifacts/AgentSpendVault.json"
    ))
    .unwrap();
    let args = (
        OWNER.parse::<Address>().unwrap(),
        AGENT.parse::<Address>().unwrap(),
        U256::from(1_000u64),
        U256::from(1_500u64),
    )
        .abi_encode();
    let code = format!(
        "{}{}",
        artifact["bytecode"]["object"].as_str().unwrap(),
        alloy_primitives::hex::encode(args)
    );
    let receipt = owner_tx(json!({"data": code})).await;
    let vault: Address = receipt["contractAddress"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    owner_tx(json!({"to": vault, "value": "0xf4240"})).await;
    let allow = setRecipientCall {
        recipient: SHOP.parse().unwrap(),
        allowed: true,
    };
    owner_tx(
        json!({"to": vault, "data": alloy_primitives::hex::encode_prefixed(allow.abi_encode())}),
    )
    .await;
    vault
}

async fn reprice_a_waiting_payment(wallet: &Wallet) {
    owner_rpc("evm_setAutomine", json!([false])).await;
    let bill = PaymentRequest {
        network: "anvil".into(),
        chain_id: 31337,
        to: SHOP.parse().unwrap(),
        amount: U256::from(10u64),
        reference: "invoice 10".into(),
    };
    let id = wallet.prepare(bill).await.unwrap()["payment_id"].clone();
    let id = id.as_str().unwrap();
    let first = wallet.send(id).await.unwrap();
    assert_eq!(first["status"], "broadcast", "{first}");
    assert_eq!(wallet.release(id).await.unwrap_err().code, "not_released");
    let second = wallet.replace(id, None).await.unwrap();
    assert_eq!(second["status"], "broadcast", "{second}");
    owner_rpc("evm_mine", json!([])).await;
    assert_eq!(mined(&second["tx_hash"]).await["status"], "0x1");
    let old = owner_rpc("eth_getTransactionReceipt", json!([first["tx_hash"]])).await;
    assert!(old.is_null(), "{old}");
    let done = wallet.send(id).await.unwrap();
    assert_eq!(done["status"], "paid", "{done}");
    println!("repriced payment: {done}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs anvil"]
async fn agent_pays_through_the_vault_and_hits_its_limits() {
    let _anvil = start_anvil().await;
    let vault = deploy_vault().await;

    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("agent.key");
    std::fs::write(&key, AGENT_KEY).unwrap();
    std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let text = format!(
        r#"
transport_mode: simulated
allow_hosts: [read.invalid, send.invalid, api.ipify.org]
audit_db_path: "{0}/audit.db"
swizzle: {{broadcast_delay_min_ms: 1, broadcast_delay_max_ms: 5, broadcast_delay_poisson_mean_ms: 2}}
networks:
  anvil:
    chain_id: 31337
    read_rpcs: ["https://read.invalid"]
    log_rpcs: ["https://read.invalid"]
    broadcast_rpcs: ["https://send.invalid"]
agent:
  payments:
    enabled: true
    key_file: "{0}/agent.key"
    state_dir: "{0}/state"
    vaults: {{31337: "{vault}"}}
"#,
        dir.path().display()
    );
    let config = Config::from_yaml(&text).unwrap();
    let app = app::App::with_transport(config, Arc::new(LoopbackTransport)).unwrap();
    let audit = app.audit.clone();

    let (a, b) = tokio::io::duplex(1 << 16);
    let server = McpGateway::new(app.gateway().unwrap());
    tokio::spawn(async move { server.serve(a).await.unwrap().waiting().await });
    let client = ().serve(b).await.unwrap();
    let call = |name: &'static str, args: Value| {
        let mut params = CallToolRequestParams::new(name);
        params.arguments = args.as_object().cloned();
        let peer = client.peer().clone();
        async move {
            let r = peer.call_tool(params).await.unwrap();
            (r.is_error == Some(true), r.structured_content.unwrap())
        }
    };
    let bill = |amount: &str, to: &str, reference: &str| json!({"network": "anvil", "to": to, "amount_wei": amount, "reference": reference});
    let pay = |amount: &str, to: &str| bill(amount, to, "invoice 8");
    let shop = json!({"network": "anvil", "address": SHOP});
    let balance = |v: &Value| v["balance_wei"].as_str().unwrap().parse::<u128>().unwrap();
    let before = balance(&call("get_balance", shop.clone()).await.1);

    let (err, prepared) = call("prepare_payment", bill("1000", SHOP, "invoice 7")).await;
    assert!(!err, "{prepared}");
    let (_, copy) = call("prepare_payment", bill("1000", SHOP, "invoice 7")).await;
    let (err, sent) = call(
        "send_payment",
        json!({"payment_id": prepared["payment_id"]}),
    )
    .await;
    assert!(!err && sent["status"] == "broadcast", "{sent}");
    mined(&sent["tx_hash"]).await;
    let (_, receipt) = call(
        "get_transaction_receipt",
        json!({"network": "anvil", "tx_hash": sent["tx_hash"]}),
    )
    .await;
    println!("payment receipt: {receipt}");
    assert_eq!(receipt["status"], "success");
    assert_eq!(receipt["log_count"], 1);
    assert_eq!(
        balance(&call("get_balance", shop.clone()).await.1) - before,
        1000
    );

    let (_, again) = call(
        "send_payment",
        json!({"payment_id": prepared["payment_id"]}),
    )
    .await;
    assert_eq!(again["status"], "paid", "{again}");
    assert_eq!(again["tx_hash"], sent["tx_hash"]);
    for (tool, args) in [
        ("prepare_payment", bill("10", SHOP, "invoice 7")),
        ("send_payment", json!({"payment_id": copy["payment_id"]})),
    ] {
        let (err, r) = call(tool, args).await;
        println!("refused by {tool}: {r}");
        assert!(err && r["error"]["code"] == "already_paid", "{r}");
    }

    for (amount, to, code, text) in [
        ("501", SHOP, "over_daily_limit", "500 wei left today"),
        ("100", OWNER, "recipient_not_allowed", "recipient list"),
    ] {
        let (err, r) = call("prepare_payment", pay(amount, to)).await;
        println!("refused: {r}");
        assert!(err);
        assert_eq!(r["error"]["code"], code);
        assert!(
            r["error"]["message"].as_str().unwrap().contains(text),
            "{r}"
        );
    }

    // Next UTC day, so the per-payment limit is the one that bites.
    owner_rpc("evm_increaseTime", json!([86_400])).await;
    owner_rpc("evm_mine", json!([])).await;
    let (err, r) = call("prepare_payment", pay("1001", SHOP)).await;
    println!("refused: {r}");
    assert!(
        err && r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("per-payment limit of 1000 wei"),
        "{r}"
    );

    // Limit tightened between prepare and send: the chain itself refuses.
    let (_, late) = call("prepare_payment", pay("10", SHOP)).await;
    let stop = pauseCall { paused: true };
    owner_tx(
        json!({"to": vault, "data": alloy_primitives::hex::encode_prefixed(stop.abi_encode())}),
    )
    .await;
    let (_, sent) = call("send_payment", json!({"payment_id": late["payment_id"]})).await;
    mined(&sent["tx_hash"]).await;
    let (_, receipt) = call(
        "get_transaction_receipt",
        json!({"network": "anvil", "tx_hash": sent["tx_hash"]}),
    )
    .await;
    assert_eq!(receipt["status"], "reverted", "{sent} {receipt}");
    let (_, outcome) = call("send_payment", json!({"payment_id": late["payment_id"]})).await;
    assert_eq!(outcome["status"], "failed", "{outcome}");
    let resume = pauseCall { paused: false };
    owner_tx(
        json!({"to": vault, "data": alloy_primitives::hex::encode_prefixed(resume.abi_encode())}),
    )
    .await;

    // The same bill straight from the agent account, past every check in the gateway.
    let (_, waiting) = call("prepare_payment", pay("10", SHOP)).await;
    let mut results = Vec::new();
    for reference in ["invoice 7", "invoice 9"] {
        let direct = payCall {
            to: SHOP.parse().unwrap(),
            amount: U256::from(10u64),
            memo: alloy_primitives::keccak256(reference),
        };
        let data = alloy_primitives::hex::encode_prefixed(direct.abi_encode());
        let tx = json!([{"from": AGENT, "to": vault, "data": data, "gas": "0x30d40"}]);
        let hash = owner_rpc("eth_sendTransaction", tx).await;
        let receipt = mined(&hash).await;
        println!("direct pay for {reference}: status {}", receipt["status"]);
        results.push(receipt["status"].clone());
    }
    assert_eq!(results, ["0x0", "0x1"], "only the new reference is payable");
    assert_eq!(balance(&call("get_balance", shop).await.1) - before, 1010);

    // Those two used nonces the gateway did not sign for.
    let (_, r) = call("send_payment", json!({"payment_id": waiting["payment_id"]})).await;
    assert_eq!(r["error"]["code"], "nonce_ahead", "{r}");

    // A new state directory, as after the owner has removed the old records.
    let text = text
        .replace("/state\"", "/state2\"")
        .replace("audit.db", "audit2.db");
    let app = app::App::with_transport(
        Config::from_yaml(&text).unwrap(),
        Arc::new(LoopbackTransport),
    )
    .unwrap();
    reprice_a_waiting_payment(&app.wallet().unwrap().unwrap()).await;

    // The key never appears in the audit log or in what the client saw.
    let flows = serde_json::to_string(&audit.recent(200).unwrap()).unwrap();
    assert!(flows.contains("rpc_broadcast"));
    assert!(!flows.contains(&AGENT_KEY[2..]));
}
