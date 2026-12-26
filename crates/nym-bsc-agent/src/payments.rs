use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alloy_consensus::{SignableTransaction, TxEnvelope, TxLegacy};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{hex, keccak256, Address, Bytes, TxKind, B256, U256};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use alloy_sol_types::{sol, SolCall, SolInterface};
use serde_json::{json, Value};
use tokio::sync::{Mutex, MutexGuard};

use crate::config::{is_test_chain, PaymentsConfig};
use crate::error::ToolError;
use crate::journal::{Expiry, Journal, Outcome, Payment, Signed};
use crate::rpc::{clean, format_ether, quantity, quantity_u64, request, CallError, ChainRpc};

sol! {
    function pay(address to, uint256 amount, bytes32 memo) external;
    function isRecipient(address account) external view returns (bool);
    function isMemoUsed(bytes32 memo) external view returns (bool);
    function remainingToday() external view returns (uint256);

    #[derive(Debug)]
    interface VaultErrors {
        error NotAgent();
        error IsPaused();
        error RecipientNotAllowed(address to);
        error PerTxLimitExceeded(uint256 amount, uint256 limit);
        error DailyLimitExceeded(uint256 amount, uint256 remaining);
        error InsufficientBalance(uint256 amount, uint256 balance);
        error TransferFailed();
        error InvalidMemo();
        error MemoUsed(bytes32 memo);
    }
}

fn revert_error(message: String, data: Option<String>) -> ToolError {
    use VaultErrors::VaultErrorsErrors as E;
    let decoded = data
        .and_then(|d| hex::decode(d).ok())
        .and_then(|d| E::abi_decode(&d).ok());
    let text = match decoded {
        Some(E::MemoUsed(_)) => return already_paid(),
        Some(E::InvalidMemo(_)) => "the vault refused the payment reference".into(),
        Some(E::NotAgent(_)) => "the configured key is not this vault's agent".into(),
        Some(E::IsPaused(_)) => "the vault is paused by its owner".into(),
        Some(E::RecipientNotAllowed(e)) => format!("recipient {} is not allowed", e.to),
        Some(E::PerTxLimitExceeded(e)) => {
            format!(
                "amount {} wei is over the per-payment limit of {} wei",
                e.amount, e.limit
            )
        }
        Some(E::DailyLimitExceeded(e)) => {
            format!(
                "amount {} wei is over the {} wei left today",
                e.amount, e.remaining
            )
        }
        Some(E::InsufficientBalance(e)) => {
            format!(
                "the vault holds {} wei, payment needs {} wei",
                e.balance, e.amount
            )
        }
        Some(E::TransferFailed(_)) => "the recipient rejected the transfer".into(),
        None => message,
    };
    ToolError::new("vault_rejected", text)
}

fn already_paid() -> ToolError {
    ToolError::new(
        "already_paid",
        "this reference has already been paid from this vault; do not pay the bill again",
    )
}

const MAX_PREPARED: usize = 32;

pub struct Wallet {
    config: PaymentsConfig,
    signer: PrivateKeySigner,
    rpc: Arc<dyn ChainRpc>,
    /// Opened by the first payment call and kept. Held across network calls so two sends
    /// cannot pick the same nonce.
    journal: Mutex<Option<Journal>>,
}

pub struct PaymentRequest {
    pub network: String,
    pub chain_id: u64,
    pub to: Address,
    pub amount: U256,
    /// Names the bill. Its hash is the vault's one-time payment memo.
    pub reference: String,
}

/// What a node says about a signed payment.
enum Look {
    Open,
    /// The nonce is used, but nothing shows that this payment used it. A node that is behind
    /// on receipts says the same about a payment that went through.
    Gone,
    /// With the version that was mined, if a receipt names it.
    Done(Outcome, Option<B256>),
}

impl Wallet {
    pub fn new(config: PaymentsConfig, signer: PrivateKeySigner, rpc: Arc<dyn ChainRpc>) -> Self {
        Self {
            config,
            signer,
            rpc,
            journal: Mutex::new(None),
        }
    }

    async fn lock(&self) -> Result<MutexGuard<'_, Option<Journal>>, ToolError> {
        let mut slot = self.journal.lock().await;
        if slot.is_none() {
            let dir = match (&self.config.state_dir, std::env::var_os("HOME")) {
                (Some(dir), _) => dir.clone(),
                (None, Some(home)) => PathBuf::from(home).join(".local/state/nym-bsc-proxy"),
                (None, None) => {
                    return Err(ToolError::new(
                        "state_error",
                        "set agent.payments.state_dir: HOME is not set",
                    ))
                }
            };
            *slot = Some(Journal::open(&dir, self.signer.address())?);
        }
        Ok(slot)
    }

    fn vault_for(&self, chain_id: u64) -> Result<Address, ToolError> {
        if !self.config.enabled {
            return Err(payments_disabled());
        }
        if !is_test_chain(chain_id) && !self.config.allow_mainnet {
            return Err(ToolError::new(
                "mainnet_disabled",
                format!("payments on chain {chain_id} are not enabled"),
            ));
        }
        self.config.vaults.get(&chain_id).copied().ok_or_else(|| {
            ToolError::new(
                "chain_not_allowed",
                format!("chain {chain_id} is not on the payment allowlist"),
            )
        })
    }

    async fn view<C: SolCall>(
        &self,
        network: &str,
        to: Address,
        call: C,
    ) -> Result<C::Return, ToolError> {
        let params = json!([{"to": to, "data": Bytes::from(call.abi_encode())}, "latest"]);
        let reply = request(&*self.rpc, network, "eth_call", params).await?;
        reply
            .as_str()
            .and_then(|s| hex::decode(s).ok())
            .and_then(|b| C::abi_decode_returns(&b).ok())
            .ok_or_else(|| {
                ToolError::new(
                    "vault_error",
                    "no AgentSpendVault answers at the configured address",
                )
            })
    }

    async fn check_chain(&self, network: &str, chain_id: u64) -> Result<(), ToolError> {
        let live = quantity_u64(&request(&*self.rpc, network, "eth_chainId", json!([])).await?)?;
        if live != chain_id {
            return Err(ToolError::new(
                "chain_mismatch",
                format!("node reports chain {live}, config says {chain_id}"),
            ));
        }
        Ok(())
    }

    async fn nonce(&self, network: &str) -> Result<u64, ToolError> {
        // "latest" and not "pending": at most one transaction per chain can be waiting.
        let params = json!([self.signer.address(), "latest"]);
        quantity_u64(&request(&*self.rpc, network, "eth_getTransactionCount", params).await?)
    }

    /// The first nonce decides whether a payment can ever be mined, so one host is not enough
    /// when the config has two.
    async fn first_nonce(&self, network: &str) -> Result<u64, ToolError> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "eth_getTransactionCount",
            "params": [self.signer.address(), "latest"]});
        let replies = self.rpc.call_hosts(network, body, 2).await;
        let counts = replies
            .results
            .iter()
            .map(quantity_u64)
            .collect::<Result<Vec<_>, _>>()?;
        let unsure = |why: String| {
            ToolError::new(
                "nonce_unconfirmed",
                format!("{why}; nothing was signed, try again later"),
            )
        };
        let Some(first) = counts
            .first()
            .filter(|_| counts.len() >= replies.hosts.min(2))
        else {
            return Err(unsure(format!(
                "{} of 2 hosts gave the agent's nonce ({})",
                counts.len(),
                clean(&replies.last_error.unwrap_or_default())
            )));
        };
        if counts.iter().any(|c| c != first) {
            return Err(unsure(format!(
                "the hosts disagree on the agent's nonce: {counts:?}"
            )));
        }
        Ok(*first)
    }

    async fn look_up(&self, payment: &Payment, signed: &Signed) -> Result<Look, ToolError> {
        let network = payment.network.as_str();
        // Read before the receipts: the other order could miss a payment mined in between.
        let nonce_used = self.nonce(network).await? > signed.nonce;
        let mut mined = None;
        for hash in std::iter::once(&signed.hash).chain(&payment.older) {
            let params = json!([hash]);
            let receipt = request(&*self.rpc, network, "eth_getTransactionReceipt", params).await?;
            if receipt_matches(&receipt, *hash) {
                mined = receipt["status"].as_str().map(|s| (s == "0x1", *hash));
                break;
            }
        }
        let memo = payment.memo;
        let memo_used = self
            .view(network, payment.vault, isMemoUsedCall { memo })
            .await?;
        Ok(match (mined, memo_used) {
            (Some((true, hash)), true) => Look::Done(Outcome::Paid, Some(hash)),
            // The hosts disagree.
            (Some((true, _)), false) => Look::Open,
            (Some((false, hash)), _) => Look::Done(Outcome::Failed, Some(hash)),
            (None, _) if !nonce_used => Look::Open,
            (None, true) => Look::Done(Outcome::Paid, None),
            (None, false) => Look::Gone,
        })
    }

    /// Records the outcome of the waiting payment on this chain, if a node knows it.
    async fn settle(&self, journal: &mut Journal, chain_id: u64) -> Result<(), ToolError> {
        let Some(id) = journal.state.pending(chain_id) else {
            return Ok(());
        };
        let Some(mut payment) = journal.state.payments.get(&id).cloned() else {
            return Ok(());
        };
        let Some(mut signed) = payment.signed.clone() else {
            return Ok(());
        };
        let (outcome, mined) = match self.look_up(&payment, &signed).await? {
            Look::Done(outcome, mined) => (outcome, mined),
            Look::Open => {
                if payment.gone_since.is_some() {
                    payment.gone_since = None;
                    journal.state.payments.insert(id, payment);
                    journal.save()?;
                }
                return Ok(());
            }
            Look::Gone => match payment.gone_since.map(|t| unix_now().checked_sub(t)) {
                Some(Some(waited)) if waited >= self.config.replaced_after_s => {
                    (Outcome::Replaced, None)
                }
                Some(Some(_)) => return Ok(()),
                // The first look, or the clock went back.
                _ => {
                    payment.gone_since = Some(unix_now());
                    journal.state.payments.insert(id, payment);
                    return journal.save();
                }
            },
        };
        if let Some(hash) = mined.filter(|h| *h != signed.hash) {
            payment.older.retain(|h| *h != hash);
            payment.older.push(signed.hash);
            signed.hash = hash;
        }
        signed.outcome = outcome;
        signed.raw = None;
        if outcome == Outcome::Replaced {
            // Our count was wrong, so the next payment starts from the hosts' count.
            journal.state.next_nonce.remove(&chain_id);
        } else {
            let next = journal.state.next_nonce.entry(chain_id).or_default();
            *next = (*next).max(signed.nonce + 1);
        }
        payment.gone_since = None;
        payment.signed = Some(signed);
        journal.state.payments.insert(id, payment);
        journal.save()
    }

    /// Everything that must hold before a new payment may be prepared or signed.
    async fn check_unpaid(
        &self,
        journal: &mut Journal,
        network: &str,
        chain_id: u64,
        vault: Address,
        memo: B256,
    ) -> Result<(), ToolError> {
        self.settle(journal, chain_id).await?;
        if let Some(id) = journal.state.pending(chain_id) {
            return Err(ToolError::new(
                "payment_in_flight",
                format!(
                    "payment pay-{id} is not confirmed yet; call send_payment with pay-{id} to check it and rebroadcast the same transaction"
                ),
            ));
        }
        let paid_here = journal.state.payments.values().any(|p| {
            p.chain_id == chain_id && p.memo == memo && p.outcome() == Some(Outcome::Paid)
        });
        if paid_here {
            return Err(already_paid());
        }
        if self.view(network, vault, isMemoUsedCall { memo }).await? {
            correct_replaced(journal, chain_id, vault, memo)?;
            return Err(already_paid());
        }
        Ok(())
    }

    pub async fn prepare(&self, req: PaymentRequest) -> Result<Value, ToolError> {
        let vault = self.vault_for(req.chain_id)?;
        if req.amount.is_zero() {
            return Err(ToolError::invalid("amount_wei must be greater than zero"));
        }
        let memo = keccak256(&req.reference);
        let mut slot = self.lock().await?;
        let journal = slot.as_mut().ok_or_else(no_journal)?;
        let network = req.network.as_str();
        self.check_chain(network, req.chain_id).await?;
        self.check_unpaid(journal, network, req.chain_id, vault, memo)
            .await?;

        if !self
            .view(network, vault, isRecipientCall { account: req.to })
            .await?
        {
            return Err(ToolError::new(
                "recipient_not_allowed",
                format!("{} is not on the vault's recipient list", req.to),
            ));
        }
        let remaining = self.view(network, vault, remainingTodayCall {}).await?;
        if req.amount > remaining {
            return Err(ToolError::new(
                "over_daily_limit",
                format!(
                    "amount {} wei exceeds the {remaining} wei left today",
                    req.amount
                ),
            ));
        }

        let from = self.signer.address();
        let data = Bytes::from(
            payCall {
                to: req.to,
                amount: req.amount,
                memo,
            }
            .abi_encode(),
        );
        let estimate = request(
            &*self.rpc,
            network,
            "eth_estimateGas",
            json!([{"from": from, "to": vault, "data": data}]),
        )
        .await
        .map_err(|e| match e {
            CallError::Rejected { message, data } => revert_error(message, data),
            other => other.into(),
        })?;
        let gas = (quantity_u64(&estimate)?.saturating_mul(6) / 5).max(self.config.min_gas);
        if gas > self.config.max_gas {
            return Err(ToolError::new(
                "gas_too_high",
                format!("payment needs {gas} gas, cap is {}", self.config.max_gas),
            ));
        }
        let price = self
            .gas_price(network)
            .await?
            .max(self.config.min_gas_price(req.chain_id).into());
        let max_fee = self.check_fee(network, price, gas).await?;

        let state = &mut journal.state;
        state
            .payments
            .retain(|_, p| p.signed.is_some() || p.expires.is_some_and(|e| !e.passed()));
        let unsigned: Vec<u64> = state
            .payments
            .iter()
            .filter(|(_, p)| p.signed.is_none())
            .map(|(id, _)| *id)
            .collect();
        for id in unsigned.iter().rev().skip(MAX_PREPARED - 1) {
            state.payments.remove(id);
        }
        state.last_id += 1;
        let id = state.last_id;
        journal.save()?;
        let ttl = self.config.prepared_ttl_s;
        let summary = json!({
            "payment_id": format!("pay-{id}"),
            "network": req.network,
            "chain_id": req.chain_id,
            "vault": vault,
            "agent": from,
            "to": req.to,
            "amount_wei": req.amount.to_string(),
            "amount_bnb": format_ether(req.amount),
            "reference": req.reference,
            "memo": memo,
            "gas_limit": gas,
            "gas_price_wei": price.to_string(),
            "max_fee_wei": max_fee.to_string(),
            "remaining_today_wei": remaining.to_string(),
            "expires_in_s": ttl,
            "note": "Nothing has been signed or sent. The payment will be public onchain."
        });
        journal.state.payments.insert(
            id,
            Payment {
                network: req.network,
                chain_id: req.chain_id,
                vault,
                to: req.to,
                amount: req.amount,
                reference: req.reference,
                memo,
                data,
                gas,
                gas_price: price,
                expires: Expiry::after(Duration::from_secs(ttl)),
                signed: None,
                older: Vec::new(),
                gone_since: None,
            },
        );
        Ok(summary)
    }

    async fn gas_price(&self, network: &str) -> Result<u128, ToolError> {
        let price = quantity(&request(&*self.rpc, network, "eth_gasPrice", json!([])).await?)?;
        // Anything this large is over the cap too.
        Ok(u128::try_from(price).unwrap_or(u128::MAX))
    }

    /// Returns the highest fee this can cost.
    async fn check_fee(&self, network: &str, price: u128, gas: u64) -> Result<U256, ToolError> {
        let cap = self.config.max_gas_price();
        if price > cap {
            return Err(ToolError::new(
                "gas_too_high",
                format!("gas price {price} wei is over the {cap} wei cap"),
            ));
        }
        let max_fee = U256::from(price) * U256::from(gas);
        let from = self.signer.address();
        let params = json!([from, "latest"]);
        let balance = quantity(&request(&*self.rpc, network, "eth_getBalance", params).await?)?;
        if balance < max_fee {
            return Err(ToolError::new(
                "insufficient_gas_funds",
                format!("agent {from} holds {balance} wei, the fee can reach {max_fee} wei"),
            ));
        }
        Ok(max_fee)
    }

    /// Calling this again with the same id rebroadcasts the same signed bytes or returns the
    /// recorded outcome.
    pub async fn send(&self, payment_id: &str) -> Result<Value, ToolError> {
        let id = parse_id(payment_id)?;
        let mut slot = self.lock().await?;
        let journal = slot.as_mut().ok_or_else(no_journal)?;
        let mut payment = journal.state.payments.get(&id).ok_or_else(unknown)?.clone();
        let (network, chain_id) = (payment.network.clone(), payment.chain_id);
        let resend = payment.signed.is_some();
        if !resend && payment.expires.is_none_or(|e| e.passed()) {
            journal.state.payments.remove(&id);
            return Err(ToolError::new(
                "payment_expired",
                "the prepared payment expired; prepare it again",
            ));
        }
        if payment.outcome() == Some(Outcome::Pending) {
            self.check_chain(&network, chain_id).await?;
            self.settle(journal, chain_id).await?;
            payment = journal.state.payments.get(&id).ok_or_else(unknown)?.clone();
        }
        if payment.outcome() == Some(Outcome::Replaced) {
            let (vault, memo) = (payment.vault, payment.memo);
            // If no host answers, the recorded outcome stands.
            if let Ok(true) = self.view(&network, vault, isMemoUsedCall { memo }).await {
                correct_replaced(journal, chain_id, vault, memo)?;
                payment = journal.state.payments.get(&id).ok_or_else(unknown)?.clone();
            }
        }
        if let Some(outcome) = payment.outcome().filter(|o| *o != Outcome::Pending) {
            return Ok(settled_result(id, &payment, outcome));
        }

        self.vault_for(chain_id)?;
        let mut undo = None;
        if !resend {
            self.check_chain(&network, chain_id).await?;
            self.check_unpaid(journal, &network, chain_id, payment.vault, payment.memo)
                .await?;
            let nonce = match journal.state.next_nonce.get(&chain_id).copied() {
                Some(next) => {
                    let live = self.nonce(&network).await?;
                    if live > next {
                        return Err(ToolError::new(
                            "nonce_ahead",
                            format!(
                                "node reports nonce {live}, this gateway expects {next}; either the node is wrong or the agent key was used elsewhere"
                            ),
                        ));
                    }
                    next
                }
                None => self.first_nonce(&network).await?,
            };
            let unsigned = payment.clone();
            payment.signed = Some(self.sign(&payment, nonce)?);
            record(journal, id, &payment, &unsigned)?;
            undo = Some(unsigned);
        }
        self.broadcast(journal, id, &payment, undo).await
    }

    /// `undo` is put back if no byte can have left.
    async fn broadcast(
        &self,
        journal: &mut Journal,
        id: u64,
        payment: &Payment,
        undo: Option<Payment>,
    ) -> Result<Value, ToolError> {
        let raw = payment.signed.as_ref().and_then(|s| s.raw.as_deref());
        let raw = json!([raw.ok_or_else(unknown)?]);
        let detail = match request(&*self.rpc, &payment.network, "eth_sendRawTransaction", raw)
            .await
        {
            Ok(_) => None,
            Err(CallError::Failed(e)) if !e.maybe_sent && undo.is_some() => {
                journal.state.payments.extend(undo.map(|p| (id, p)));
                journal.save()?;
                return Err(ToolError::new(
                    "not_sent",
                    format!("{}; the payment did not leave, try again later", e.message),
                ));
            }
            // A node can forward a transaction and still answer with an error.
            Err(CallError::Rejected { message, .. }) => {
                let lower = message.to_ascii_lowercase();
                let known = lower.contains("already known") || lower.contains("known transaction");
                (!known).then_some(message)
            }
            Err(CallError::Failed(e)) => Some(e.message),
        };
        let mut result = describe(id, payment);
        result["status"] = json!(if detail.is_none() {
            "broadcast"
        } else {
            "unknown"
        });
        result["next"] = json!(match detail {
            None => "Accepted by a node, not yet confirmed. Call send_payment with the same payment_id to check the outcome.",
            Some(_) if payment.gone_since.is_some() => "Another transaction may have used this nonce. Do not pay this bill another way. Call send_payment with the same payment_id in a few minutes to confirm it.",
            Some(_) => "The transaction may have gone out. Do not pay this bill another way. Call send_payment with the same payment_id later: it checks the outcome and rebroadcasts the same transaction.",
        });
        if let Some(detail) = detail {
            result["detail"] = json!(detail);
        }
        Ok(result)
    }

    /// For the owner: every payment without an outcome, and what can be done about it.
    pub async fn stuck(&self) -> Result<Value, ToolError> {
        let slot = self.lock().await?;
        let journal = slot.as_ref().ok_or_else(no_journal)?;
        let mut out = Vec::new();
        for (id, p) in &journal.state.payments {
            let Some(s) = p.signed.as_ref().filter(|s| s.outcome == Outcome::Pending) else {
                continue;
            };
            let mut item = describe(*id, p);
            item["nonce"] = json!(s.nonce);
            item["gas_price_wei"] = json!(p.gas_price.to_string());
            item["gas_limit"] = json!(p.gas);
            match self.nonce(&p.network).await {
                Ok(live) => {
                    item["chain_nonce"] = json!(live);
                    item["next"] = json!(advice(live, s.nonce));
                }
                Err(e) => item["error"] = json!(e.to_string()),
            }
            out.push(item);
        }
        Ok(json!({"agent": self.signer.address(), "stuck": out}))
    }

    /// For the owner: signs the same call again with the same nonce and a higher price. Only
    /// one transaction per nonce can be mined, so the bill is still paid at most once.
    pub async fn replace(&self, payment_id: &str, price: Option<u128>) -> Result<Value, ToolError> {
        let id = parse_id(payment_id)?;
        let mut slot = self.lock().await?;
        let journal = slot.as_mut().ok_or_else(no_journal)?;
        let old = match self.refresh(journal, id).await? {
            Ok(settled) => return Ok(settled),
            Err(pending) => pending,
        };
        self.vault_for(old.chain_id)?;
        let signed = old.signed.as_ref().ok_or_else(unknown)?;
        let live = self.nonce(&old.network).await?;
        if live != signed.nonce {
            return Err(ToolError::new(
                "cannot_replace",
                format!(
                    "the payment has nonce {}, the chain is at {live}. {}",
                    signed.nonce,
                    advice(live, signed.nonce)
                ),
            ));
        }
        // Nodes ignore a replacement that adds less than 10%.
        let least = (old.gas_price + old.gas_price.div_ceil(10))
            .max(self.config.min_gas_price(old.chain_id).into());
        let price = match price {
            Some(p) if p < least => {
                return Err(ToolError::invalid(format!(
                    "the new gas price must be at least {least} wei"
                )))
            }
            Some(p) => p,
            None => self.gas_price(&old.network).await?.max(least),
        };
        let mut new = old.clone();
        new.gas = old.gas.max(self.config.min_gas);
        self.check_fee(&old.network, price, new.gas).await?;
        new.gas_price = price;
        new.older.push(signed.hash);
        new.gone_since = None;
        new.signed = Some(self.sign(&new, signed.nonce)?);
        record(journal, id, &new, &old)?;
        self.broadcast(journal, id, &new, Some(old)).await
    }

    /// For the owner: gives up on a payment once the chain has shown, in two looks
    /// `replaced_after_s` apart, that something else used its nonce. Status `waiting` asks for
    /// the second look.
    pub async fn release(&self, payment_id: &str) -> Result<Value, ToolError> {
        let id = parse_id(payment_id)?;
        let mut slot = self.lock().await?;
        let journal = slot.as_mut().ok_or_else(no_journal)?;
        let payment = match self.refresh(journal, id).await? {
            Ok(settled) => return Ok(settled),
            Err(pending) => pending,
        };
        let Some(since) = payment.gone_since else {
            return Err(ToolError::new(
                "not_released",
                "the chain does not show that another transaction used this nonce, so this payment can still happen",
            ));
        };
        let waited = unix_now().saturating_sub(since);
        let mut result = describe(id, &payment);
        result["status"] = json!("waiting");
        result["wait_s"] = json!(self.config.replaced_after_s.saturating_sub(waited));
        Ok(result)
    }

    /// Looks at the chain again. Ok holds the result of a settled payment, Err one that is
    /// still pending.
    async fn refresh(
        &self,
        journal: &mut Journal,
        id: u64,
    ) -> Result<Result<Value, Payment>, ToolError> {
        let payment = journal.state.payments.get(&id).ok_or_else(unknown)?;
        if payment.signed.is_none() {
            return Err(unknown());
        }
        let (network, chain_id) = (payment.network.clone(), payment.chain_id);
        if payment.outcome() == Some(Outcome::Pending) {
            self.check_chain(&network, chain_id).await?;
            self.settle(journal, chain_id).await?;
        }
        let payment = journal.state.payments.get(&id).ok_or_else(unknown)?.clone();
        Ok(match payment.outcome() {
            Some(o) if o != Outcome::Pending => Ok(settled_result(id, &payment, o)),
            _ => Err(payment),
        })
    }

    fn sign(&self, payment: &Payment, nonce: u64) -> Result<Signed, ToolError> {
        let tx = TxLegacy {
            chain_id: Some(payment.chain_id),
            nonce,
            gas_price: payment.gas_price,
            gas_limit: payment.gas,
            to: TxKind::Call(payment.vault),
            value: U256::ZERO,
            input: payment.data.clone(),
        };
        let signature = self
            .signer
            .sign_hash_sync(&tx.signature_hash())
            .map_err(|_| ToolError::new("signing_failed", "could not sign the transaction"))?;
        let envelope = TxEnvelope::Legacy(tx.into_signed(signature));
        Ok(Signed {
            nonce,
            hash: *envelope.tx_hash(),
            raw: Some(hex::encode_prefixed(envelope.encoded_2718())),
            outcome: Outcome::Pending,
        })
    }
}

/// A node could answer with some other transaction's receipt.
pub fn receipt_matches(receipt: &Value, hash: B256) -> bool {
    receipt["transactionHash"]
        .as_str()
        .and_then(|h| h.parse::<B256>().ok())
        == Some(hash)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn parse_id(payment_id: &str) -> Result<u64, ToolError> {
    payment_id
        .strip_prefix("pay-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ToolError::invalid("payment_id must come from prepare_payment"))
}

fn advice(live: u64, nonce: u64) -> &'static str {
    match live.cmp(&nonce) {
        std::cmp::Ordering::Equal => {
            "It can be mined next. If it does not move, `payment replace` raises its gas price."
        }
        std::cmp::Ordering::Greater => {
            "Its nonce is used. `payment release` records what happened to it."
        }
        std::cmp::Ordering::Less => {
            "It cannot be mined until the agent key has used the nonces before it, and a higher price does not change that. To drop it, have the vault owner set a new agent key."
        }
    }
}

/// Must succeed before any byte of `new` leaves.
fn record(journal: &mut Journal, id: u64, new: &Payment, old: &Payment) -> Result<(), ToolError> {
    journal.state.payments.insert(id, new.clone());
    journal.save().inspect_err(|_| {
        journal.state.payments.insert(id, old.clone());
    })
}

/// The vault has paid this memo. If no other record can explain that, the newest one marked
/// as replaced was wrong.
fn correct_replaced(
    journal: &mut Journal,
    chain_id: u64,
    vault: Address,
    memo: B256,
) -> Result<(), ToolError> {
    let same = |p: &Payment| p.chain_id == chain_id && p.vault == vault && p.memo == memo;
    let payments = &mut journal.state.payments;
    let explained = payments
        .values()
        .any(|p| same(p) && matches!(p.outcome(), Some(Outcome::Paid | Outcome::Pending)));
    if explained {
        return Ok(());
    }
    let wrong = payments
        .values_mut()
        .rev()
        .filter(|p| same(p))
        .filter_map(|p| p.signed.as_mut())
        .find(|s| s.outcome == Outcome::Replaced);
    let Some(signed) = wrong else {
        return Ok(());
    };
    signed.outcome = Outcome::Paid;
    let used = signed.nonce + 1;
    if let Some(next) = journal.state.next_nonce.get_mut(&chain_id) {
        *next = (*next).max(used);
    }
    journal.save()
}

fn describe(id: u64, payment: &Payment) -> Value {
    let mut result = json!({
        "payment_id": format!("pay-{id}"),
        "tx_hash": payment.signed.as_ref().map(|s| s.hash),
        "network": payment.network,
        "chain_id": payment.chain_id,
        "to": payment.to,
        "amount_wei": payment.amount.to_string(),
        "reference": payment.reference,
    });
    if !payment.older.is_empty() {
        result["other_tx_hashes"] = json!(payment.older);
    }
    result
}

fn settled_result(id: u64, payment: &Payment, outcome: Outcome) -> Value {
    let mut result = describe(id, payment);
    result["status"] = json!(outcome);
    result["next"] = json!(match outcome {
        Outcome::Paid => "Confirmed. This bill is paid.",
        Outcome::Failed =>
            "The transaction reverted and moved no funds. To try again, call prepare_payment with the same reference.",
        _ => "Another transaction used this nonce, so this payment can no longer happen. To try again, call prepare_payment with the same reference.",
    });
    result
}

fn unknown() -> ToolError {
    ToolError::new(
        "unknown_payment",
        "no such prepared payment; prepare it again with the same reference",
    )
}

fn no_journal() -> ToolError {
    ToolError::new("state_error", "the payment state is not open")
}

pub fn payments_disabled() -> ToolError {
    ToolError::new(
        "payments_disabled",
        "payments are off; the operator must enable them in the config file",
    )
}
