//! One bill must not be paid twice. The simulated chain here has no memo guard when it mines,
//! so a second payment that the client lets through is counted.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use alloy_consensus::{Transaction, TxEnvelope};
use alloy_eips::eip2718::Decodable2718;
use alloy_primitives::{hex, keccak256};
use async_trait::async_trait;
use nym_bsc_agent::config::PaymentsConfig;
use nym_bsc_agent::payments::Wallet;
use nym_bsc_agent::*;
use serde_json::{json, Value};

// Public anvil dev key 1.
const KEY: &str = "59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const VAULT: &str = "0x5FbDB2315678afecb367f032d93F642f64180aa3";
const SHOP: &str = "0x3C44CdDdB6a900fa2b585dd299e03d12FA4293BC";

#[derive(Clone, Copy, Default, PartialEq)]
enum Broadcast {
    #[default]
    Accept,
    Timeout,
    /// Keeps the transaction and answers with an error.
    Lie,
    /// Refuses without keeping it.
    Refuse,
    NotReady,
}

#[derive(Clone, Copy, PartialEq)]
enum Receipt {
    NoHash,
    WrongHash,
    WrongHashReverted,
    Success,
}

#[derive(Default)]
struct St {
    count: u64,
    pool: BTreeMap<u64, TxEnvelope>,
    mined: Vec<TxEnvelope>,
    raw: Vec<String>,
    broadcast: Broadcast,
    fake_receipt: Option<Receipt>,
    nonce: Option<u64>,
    /// What the second host says, if not the same.
    second_nonce: Option<u64>,
    second_host_down: bool,
    reverts: bool,
    gas_price: Option<&'static str>,
    gas: Option<&'static str>,
    /// Receipt and memo reads come from a node that has not seen the last block.
    lagging: bool,
}

struct Chain(Mutex<St>, tempfile::TempDir);

fn chain() -> Arc<Chain> {
    Arc::new(Chain(Mutex::default(), tempfile::tempdir().unwrap()))
}

fn carries(tx: &TxEnvelope, memo: &str) -> bool {
    hex::encode(tx.input()).contains(memo)
}

impl Chain {
    fn set(&self, f: impl FnOnce(&mut St)) {
        f(&mut self.0.lock().unwrap());
    }

    fn mine(&self) {
        self.set(|s| {
            s.pool
                .retain(|_, tx| tx.gas_price() >= Some(50_000_000) && tx.gas_limit() >= 30_000);
            while let Some(tx) = s.pool.remove(&s.count) {
                s.mined.push(tx);
                s.count += 1;
            }
        });
    }

    fn paid(&self, reference: &str) -> usize {
        let memo = hex::encode(keccak256(reference));
        let s = self.0.lock().unwrap();
        s.mined.iter().filter(|t| carries(t, &memo)).count()
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.1.path().join("state")
    }

    fn state_file(&self) -> std::path::PathBuf {
        std::fs::read_dir(self.state_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "json"))
            .unwrap()
    }
}

fn decode(raw: &str) -> TxEnvelope {
    TxEnvelope::decode_2718(&mut hex::decode(raw).unwrap().as_slice()).unwrap()
}

fn word(n: u128) -> String {
    format!("0x{n:064x}")
}

#[async_trait]
impl ChainRpc for Chain {
    async fn call_hosts(&self, _network: &str, _body: Value, want: usize) -> HostReplies {
        assert_eq!(want, 2);
        let s = self.0.lock().unwrap();
        let first = s.nonce.unwrap_or(s.count);
        let mut counts = vec![first];
        if !s.second_host_down {
            counts.push(s.second_nonce.unwrap_or(first));
        }
        HostReplies {
            hosts: 2,
            results: counts.iter().map(|n| json!(format!("0x{n:x}"))).collect(),
            last_error: s.second_host_down.then(|| "timed out".into()),
        }
    }

    async fn call(&self, _network: &str, body: Value) -> Result<Value, RpcFailure> {
        let mut s = self.0.lock().unwrap();
        let error = |m: &str| Ok(json!({"id": 1, "error": {"code": -32000, "message": m}}));
        let result = match body["method"].as_str().unwrap() {
            "eth_chainId" => json!("0x61"),
            "eth_getBalance" => json!("0xde0b6b3a7640000"),
            "eth_gasPrice" => json!(s.gas_price.unwrap_or("0x5f5e100")),
            "eth_estimateGas" => json!(s.gas.unwrap_or("0x10000")),
            "eth_getTransactionCount" => json!(format!("0x{:x}", s.nonce.unwrap_or(s.count))),
            "eth_call" => {
                let data = body["params"][0]["data"].as_str().unwrap();
                let memo_used = hex::encode(&keccak256("isMemoUsed(bytes32)")[..4]);
                if data.len() == 10 {
                    json!(word(1000))
                } else if data[2..].starts_with(&memo_used) {
                    let used =
                        !s.reverts && !s.lagging && s.mined.iter().any(|t| carries(t, &data[10..]));
                    json!(word(used as u128))
                } else {
                    json!(word(1))
                }
            }
            "eth_getTransactionReceipt" => {
                let hash = &body["params"][0];
                let mined = s.mined.iter().any(|t| json!(t.tx_hash()) == *hash);
                let status = if s.reverts { "0x0" } else { "0x1" };
                match s.fake_receipt {
                    None if s.lagging => Value::Null,
                    Some(Receipt::NoHash) => json!({"status": "0x1"}),
                    Some(Receipt::WrongHash) => {
                        json!({"status": "0x1", "transactionHash": word(7)})
                    }
                    Some(Receipt::WrongHashReverted) => {
                        json!({"status": "0x0", "transactionHash": word(7)})
                    }
                    Some(Receipt::Success) => json!({"status": "0x1", "transactionHash": hash}),
                    None if mined => json!({"status": status, "transactionHash": hash}),
                    None => Value::Null,
                }
            }
            "eth_sendRawTransaction" => {
                if s.broadcast == Broadcast::NotReady {
                    return Err(RpcFailure {
                        message: "tunnel is not ready".into(),
                        maybe_sent: false,
                    });
                }
                let text = body["params"][0].as_str().unwrap().to_string();
                let tx = decode(&text);
                s.raw.push(text);
                if tx.nonce() < s.count {
                    return error("nonce too low");
                }
                if s.broadcast == Broadcast::Refuse {
                    return error("insufficient funds for gas");
                }
                s.pool.insert(tx.nonce(), tx);
                match s.broadcast {
                    Broadcast::Timeout => {
                        return Err(RpcFailure {
                            message: "timed out".into(),
                            maybe_sent: true,
                        })
                    }
                    Broadcast::Lie => return error("upstream timeout"),
                    _ => json!(word(1)),
                }
            }
            other => panic!("unexpected {other}"),
        };
        Ok(json!({"id": 1, "result": result}))
    }
}

struct Status;

#[async_trait]
impl StatusSource for Status {
    async fn status(&self, _limit: usize) -> GatewayStatus {
        GatewayStatus {
            transport: "simulated".into(),
            ready: true,
            exit_ip_masked: None,
            fail_closed: true,
            recent_flows: vec![],
        }
    }
}

fn config(c: &Chain) -> PaymentsConfig {
    PaymentsConfig {
        enabled: true,
        vaults: BTreeMap::from([(97, VAULT.parse().unwrap())]),
        state_dir: Some(c.state_dir()),
        ..Default::default()
    }
}

/// What the owner's command line works on. Needs every gateway closed.
fn wallet(c: &Arc<Chain>) -> Wallet {
    Wallet::new(config(c), KEY.parse().unwrap(), c.clone())
}

fn gateway(c: &Arc<Chain>) -> Gateway {
    gateway_with(c, config(c))
}

fn impatient(c: &Arc<Chain>) -> Gateway {
    let config = PaymentsConfig {
        replaced_after_s: 2,
        ..config(c)
    };
    gateway_with(c, config)
}

async fn a_while() {
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
}

fn gateway_with(c: &Arc<Chain>, config: PaymentsConfig) -> Gateway {
    let info = NetworkInfo {
        chain_id: 97,
        has_log_rpc: true,
    };
    let wallet = Wallet::new(config, KEY.parse().unwrap(), c.clone());
    Gateway::new(
        c.clone(),
        Arc::new(Status),
        BTreeMap::from([("t".to_string(), info)]),
        Some(wallet),
    )
}

async fn call(g: &Gateway, name: &str, args: Value) -> Result<Value, ToolError> {
    g.call(name, args.as_object().unwrap().clone())
        .await
        .unwrap()
}

async fn prepare(g: &Gateway, reference: &str) -> Result<Value, ToolError> {
    let args = json!({"network": "t", "to": SHOP, "amount_wei": "100", "reference": reference});
    Ok(call(g, "prepare_payment", args).await?["payment_id"].clone())
}

async fn send(g: &Gateway, id: &Value) -> Result<Value, ToolError> {
    call(g, "send_payment", json!({"payment_id": id})).await
}

async fn refused(g: &Gateway, reference: &str) -> &'static str {
    prepare(g, reference).await.unwrap_err().code
}

#[tokio::test]
async fn resending_a_settled_payment_does_not_release_another() {
    let c = chain();
    let g = gateway(&c);
    let one = prepare(&g, "bill-one").await.unwrap();
    let first = send(&g, &one).await.unwrap();
    c.mine();
    let two = prepare(&g, "bill-two").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Timeout);
    assert_eq!(send(&g, &two).await.unwrap()["status"], "unknown");
    c.set(|s| s.broadcast = Broadcast::Accept);

    let again = send(&g, &one).await.unwrap();
    assert_eq!(again["status"], "paid");
    assert_eq!(again["tx_hash"], first["tx_hash"]);
    assert_eq!(refused(&g, "bill-two").await, "payment_in_flight");
    assert_eq!(refused(&g, "bill-three").await, "payment_in_flight");
    c.mine();
    assert_eq!(refused(&g, "bill-two").await, "already_paid");
    assert_eq!(c.paid("bill-two"), 1);
}

#[tokio::test]
async fn an_error_reply_does_not_forget_the_payment() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Lie);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "unknown");
    c.set(|s| s.broadcast = Broadcast::Accept);
    assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
    c.mine();
    assert_eq!(refused(&g, "bill-one").await, "already_paid");
    assert_eq!(c.paid("bill-one"), 1);
}

#[tokio::test]
async fn a_refused_payment_is_retried_with_the_same_bytes() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Refuse);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "unknown");
    c.set(|s| s.broadcast = Broadcast::Accept);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "broadcast");
    let raw = c.0.lock().unwrap().raw.clone();
    assert_eq!(raw.len(), 2);
    assert_eq!(raw[0], raw[1]);
}

#[tokio::test]
async fn a_receipt_must_be_for_this_payment() {
    let c = chain();
    let g = gateway(&c);
    c.set(|s| s.nonce = Some(1));
    let id = prepare(&g, "bill-one").await.unwrap();
    send(&g, &id).await.unwrap();
    c.set(|s| s.nonce = None);
    // The last one has the right hash, but the vault has not seen the reference.
    for fake in [
        Receipt::NoHash,
        Receipt::WrongHash,
        Receipt::WrongHashReverted,
        Receipt::Success,
    ] {
        c.set(|s| s.fake_receipt = Some(fake));
        assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
        assert_eq!(send(&g, &id).await.unwrap()["status"], "broadcast");
    }
    let hash = json!({"network": "t", "tx_hash": word(9)});
    c.set(|s| s.fake_receipt = Some(Receipt::WrongHash));
    let e = call(&g, "get_transaction_receipt", hash).await.unwrap_err();
    assert_eq!(e.code, "rpc_error");
    assert_eq!(c.paid("bill-one"), 0);
}

#[tokio::test]
async fn a_reverted_payment_is_failed_and_can_be_repeated() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    send(&g, &id).await.unwrap();
    c.set(|s| s.reverts = true);
    c.mine();
    assert_eq!(send(&g, &id).await.unwrap()["status"], "failed");
    assert!(prepare(&g, "bill-one").await.is_ok());
}

#[tokio::test]
async fn a_restart_remembers_the_payment() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Timeout);
    send(&g, &id).await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Accept);
    drop(g);

    let file = c.state_file();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(KEY));
    let g = gateway(&c);
    assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
    send(&g, &id).await.unwrap();
    let raw = c.0.lock().unwrap().raw.clone();
    assert_eq!(raw[0], raw[1]);
    c.mine();
    assert_eq!(send(&g, &id).await.unwrap()["status"], "paid");
    drop(g);

    let g = gateway(&c);
    assert_eq!(refused(&g, "bill-one").await, "already_paid");
    assert_ne!(prepare(&g, "bill-two").await.unwrap(), id);
    assert_eq!(c.paid("bill-one"), 1);
}

#[tokio::test]
async fn a_damaged_state_file_stops_payments() {
    let c = chain();
    let g = gateway(&c);
    prepare(&g, "bill-one").await.unwrap();
    drop(g);
    let file = c.state_file();
    std::fs::write(&file, "{\"last_id\": \"0xsecret").unwrap();
    let e = prepare(&gateway(&c), "bill-one").await.unwrap_err();
    assert_eq!(e.code, "state_error");
    assert!(!e.message.contains("secret"));
}

#[tokio::test]
async fn a_second_process_with_the_same_key_cannot_pay() {
    let c = chain();
    let (a, b) = (gateway(&c), gateway(&c));
    prepare(&a, "bill-one").await.unwrap();
    assert_eq!(refused(&b, "bill-one").await, "wallet_in_use");
    drop(a);
    assert!(prepare(&b, "bill-one").await.is_ok());
}

#[tokio::test]
async fn a_stale_nonce_does_not_lock_the_wallet() {
    let c = chain();
    // Someone used the key before this gateway started, and the first node lags behind.
    c.set(|s| {
        s.count = 3;
        s.nonce = Some(1);
    });
    let g = impatient(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    assert_eq!(send(&g, &id).await.unwrap()["status"], "unknown");
    c.set(|s| s.nonce = None);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "unknown");
    a_while().await;
    assert_eq!(send(&g, &id).await.unwrap()["status"], "replaced");
    let retry = prepare(&g, "bill-one").await.unwrap();
    assert_eq!(send(&g, &retry).await.unwrap()["status"], "broadcast");
    c.mine();
    assert_eq!(send(&g, &retry).await.unwrap()["status"], "paid");
    assert_eq!(c.paid("bill-one"), 1);

    // Now the gateway knows its nonce, so neither a low nor a high answer moves it.
    c.set(|s| s.nonce = Some(0));
    let two = prepare(&g, "bill-two").await.unwrap();
    assert_eq!(send(&g, &two).await.unwrap()["status"], "broadcast");
    c.set(|s| s.nonce = None);
    c.mine();
    let three = prepare(&g, "bill-three").await.unwrap();
    c.set(|s| s.nonce = Some(90));
    assert_eq!(send(&g, &three).await.unwrap_err().code, "nonce_ahead");
}

#[tokio::test]
async fn a_payment_that_never_left_is_not_remembered_as_sent() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::NotReady);
    assert_eq!(send(&g, &id).await.unwrap_err().code, "not_sent");
    c.set(|s| s.broadcast = Broadcast::Accept);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "broadcast");
}

#[tokio::test]
async fn reference_is_required_and_plain() {
    let g = gateway(&chain());
    for bad in ["", " bill", "bill ", "bill\n1", &"x".repeat(129)] {
        assert_eq!(refused(&g, bad).await, "invalid_argument", "{bad:?}");
    }
    let args = json!({"network": "t", "to": SHOP, "amount_wei": "100"});
    let e = call(&g, "prepare_payment", args).await.unwrap_err();
    assert_eq!(e.code, "invalid_argument");
}

#[tokio::test]
async fn a_low_gas_answer_cannot_make_a_payment_unminable() {
    let c = chain();
    let g = gateway(&c);
    c.set(|s| {
        s.gas_price = Some("0x1");
        s.gas = Some("0x1");
    });
    let id = prepare(&g, "bill-one").await.unwrap();
    send(&g, &id).await.unwrap();
    c.mine();
    assert_eq!(send(&g, &id).await.unwrap()["status"], "paid");
}

#[tokio::test]
async fn the_first_nonce_needs_two_hosts_that_agree() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.nonce = Some(90));
    c.set(|s| s.second_nonce = Some(0));
    assert_eq!(send(&g, &id).await.unwrap_err().code, "nonce_unconfirmed");
    c.set(|s| {
        s.nonce = None;
        s.second_nonce = None;
        s.second_host_down = true;
    });
    assert_eq!(send(&g, &id).await.unwrap_err().code, "nonce_unconfirmed");
    assert!(c.0.lock().unwrap().raw.is_empty());
    c.set(|s| s.second_host_down = false);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "broadcast");
    // Later payments use the recorded nonce and do not need the second host.
    c.mine();
    c.set(|s| s.second_host_down = true);
    let two = prepare(&g, "bill-two").await.unwrap();
    assert_eq!(send(&g, &two).await.unwrap()["status"], "broadcast");
}

#[tokio::test]
async fn a_lagging_node_does_not_turn_a_paid_bill_into_replaced() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    send(&g, &id).await.unwrap();
    c.mine();
    c.set(|s| s.lagging = true);
    for _ in 0..3 {
        assert_eq!(send(&g, &id).await.unwrap()["status"], "unknown");
        assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
    }
    c.set(|s| s.lagging = false);
    assert_eq!(send(&g, &id).await.unwrap()["status"], "paid");
}

#[tokio::test]
async fn looks_must_agree_without_a_break() {
    let c = chain();
    let g = impatient(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    send(&g, &id).await.unwrap();
    c.set(|s| s.nonce = Some(1));
    send(&g, &id).await.unwrap();
    c.set(|s| s.nonce = None);
    send(&g, &id).await.unwrap();
    a_while().await;
    c.set(|s| s.nonce = Some(1));
    assert_eq!(send(&g, &id).await.unwrap()["status"], "broadcast");
    assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
}

#[tokio::test]
async fn a_wrong_replaced_is_corrected_to_paid() {
    for by_send in [true, false] {
        let c = chain();
        let g = impatient(&c);
        let id = prepare(&g, "bill-one").await.unwrap();
        send(&g, &id).await.unwrap();
        c.mine();
        c.set(|s| s.lagging = true);
        send(&g, &id).await.unwrap();
        a_while().await;
        assert_eq!(send(&g, &id).await.unwrap()["status"], "replaced");
        c.set(|s| s.lagging = false);
        if !by_send {
            assert_eq!(refused(&g, "bill-one").await, "already_paid");
            c.set(|s| s.lagging = true);
        }
        assert_eq!(send(&g, &id).await.unwrap()["status"], "paid");
        assert_eq!(c.paid("bill-one"), 1);
    }
}

#[tokio::test]
async fn the_owner_can_reprice_a_stuck_payment_and_it_pays_once() {
    // Which version gets mined is up to the validators.
    for old_one_wins in [true, false] {
        let c = chain();
        let g = gateway(&c);
        let id = prepare(&g, "bill-one").await.unwrap();
        let first = send(&g, &id).await.unwrap();
        drop(g);

        let w = wallet(&c);
        let id_text = id.as_str().unwrap();
        let shown = w.stuck().await.unwrap();
        assert_eq!(shown["stuck"][0]["payment_id"], id);
        assert_eq!(w.release(id_text).await.unwrap_err().code, "not_released");
        let low = w.replace(id_text, Some(100_000_001)).await.unwrap_err();
        assert_eq!(low.code, "invalid_argument");
        let high = w.replace(id_text, Some(10_000_000_001)).await.unwrap_err();
        assert_eq!(high.code, "gas_too_high");
        assert_eq!(c.0.lock().unwrap().raw.len(), 1);
        if old_one_wins {
            c.set(|s| s.broadcast = Broadcast::Refuse);
        }
        let second = w.replace(id_text, None).await.unwrap();
        assert_ne!(first["tx_hash"], second["tx_hash"]);
        drop(w);

        let sent: Vec<TxEnvelope> = c.0.lock().unwrap().raw.iter().map(|r| decode(r)).collect();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].nonce(), sent[1].nonce());
        assert_eq!(sent[0].to(), sent[1].to());
        assert_eq!(sent[0].input(), sent[1].input());
        assert_eq!(sent[1].gas_price(), Some(110_000_000));

        // A restart still knows both versions.
        let g = gateway(&c);
        assert_eq!(refused(&g, "bill-one").await, "payment_in_flight");
        c.mine();
        let done = send(&g, &id).await.unwrap();
        assert_eq!(done["status"], "paid");
        let winner = if old_one_wins { &first } else { &second };
        assert_eq!(done["tx_hash"], winner["tx_hash"]);
        assert_eq!(refused(&g, "bill-one").await, "already_paid");
        assert_eq!(c.paid("bill-one"), 1);
    }
}

#[tokio::test]
async fn a_new_price_that_never_left_is_forgotten() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    let first = send(&g, &id).await.unwrap();
    drop(g);
    let w = wallet(&c);
    c.set(|s| s.broadcast = Broadcast::NotReady);
    let e = w.replace(id.as_str().unwrap(), None).await.unwrap_err();
    assert_eq!(e.code, "not_sent");
    assert_eq!(
        w.stuck().await.unwrap()["stuck"][0]["tx_hash"],
        first["tx_hash"]
    );
}

#[tokio::test]
async fn release_needs_the_nonce_to_be_used_by_something_else() {
    let c = chain();
    let g = gateway(&c);
    let id = prepare(&g, "bill-one").await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Refuse);
    send(&g, &id).await.unwrap();
    c.set(|s| s.broadcast = Broadcast::Accept);
    drop(g);

    let id = id.as_str().unwrap();
    let w = Wallet::new(
        PaymentsConfig {
            replaced_after_s: 2,
            ..config(&c)
        },
        KEY.parse().unwrap(),
        c.clone(),
    );
    assert_eq!(w.release(id).await.unwrap_err().code, "not_released");
    // The owner sends something else from the agent key.
    c.set(|s| s.count = 1);
    assert_eq!(
        w.replace(id, None).await.unwrap_err().code,
        "cannot_replace"
    );
    assert_eq!(w.release(id).await.unwrap()["status"], "waiting");
    a_while().await;
    assert_eq!(w.release(id).await.unwrap()["status"], "replaced");
    drop(w);

    let g = gateway(&c);
    let retry = prepare(&g, "bill-one").await.unwrap();
    send(&g, &retry).await.unwrap();
    c.mine();
    assert_eq!(send(&g, &retry).await.unwrap()["status"], "paid");
    assert_eq!(c.paid("bill-one"), 1);
}

#[tokio::test]
async fn state_that_others_can_open_is_refused() {
    let c = chain();
    let g = gateway(&c);
    prepare(&g, "bill-one").await.unwrap();
    drop(g);
    let open = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    let lock = c.state_file().with_extension("lock");
    for (path, bad, good) in [
        (c.state_dir(), 0o755, 0o700),
        (c.state_file(), 0o640, 0o600),
        (lock, 0o666, 0o600),
    ] {
        open(&path, bad);
        assert_eq!(refused(&gateway(&c), "bill-one").await, "state_error");
        open(&path, good);
    }
    assert!(prepare(&gateway(&c), "bill-one").await.is_ok());
}
