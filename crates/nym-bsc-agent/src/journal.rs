//! Signed payments on disk, so a restart cannot forget one that may have gone out.
//!
//! The file holds raw signed transactions: mode 0600, contents never logged.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, Metadata, OpenOptions, TryLockError};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use alloy_primitives::{Address, Bytes, B256, U256};
use serde::{Deserialize, Serialize};

use crate::error::ToolError;

const MAX_SETTLED: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pending,
    Paid,
    /// Mined and reverted.
    Failed,
    /// Another transaction took the nonce, so this one can never be mined.
    Replaced,
}

/// Instant stops while the machine sleeps and the wall clock can be set, so both count.
#[derive(Clone, Copy, Debug)]
pub struct Expiry {
    made: SystemTime,
    wall: SystemTime,
    steady: Instant,
}

impl Expiry {
    pub fn after(ttl: Duration) -> Option<Self> {
        let made = SystemTime::now();
        Some(Self {
            made,
            wall: made.checked_add(ttl)?,
            steady: Instant::now().checked_add(ttl)?,
        })
    }

    pub fn passed(&self) -> bool {
        self.passed_at(SystemTime::now(), Instant::now())
    }

    fn passed_at(&self, wall: SystemTime, steady: Instant) -> bool {
        steady >= self.steady || wall >= self.wall || wall < self.made
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Signed {
    pub nonce: u64,
    pub hash: B256,
    /// Dropped once the outcome is known.
    pub raw: Option<String>,
    pub outcome: Outcome,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Payment {
    pub network: String,
    pub chain_id: u64,
    pub vault: Address,
    pub to: Address,
    pub amount: U256,
    pub reference: String,
    pub memo: B256,
    pub data: Bytes,
    pub gas: u64,
    pub gas_price: u128,
    /// Only meaningful before signing. Unsigned payments are not written to disk.
    #[serde(skip)]
    pub expires: Option<Expiry>,
    pub signed: Option<Signed>,
    /// Cheaper versions with the same nonce. A node may still mine any of them.
    #[serde(default)]
    pub older: Vec<B256>,
    /// Unix time of the first look that found the nonce used by something else.
    #[serde(default)]
    pub gone_since: Option<u64>,
}

impl Payment {
    pub fn outcome(&self) -> Option<Outcome> {
        self.signed.as_ref().map(|s| s.outcome)
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// Saved on every prepare, so an id is never handed out twice.
    pub last_id: u64,
    /// Per chain, one above the highest nonce known to be used.
    pub next_nonce: BTreeMap<u64, u64>,
    pub payments: BTreeMap<u64, Payment>,
}

impl State {
    pub fn pending(&self, chain_id: u64) -> Option<u64> {
        self.payments
            .iter()
            .find(|(_, p)| p.chain_id == chain_id && p.outcome() == Some(Outcome::Pending))
            .map(|(id, _)| *id)
    }
}

pub struct Journal {
    path: PathBuf,
    pub state: State,
    _lock: File,
}

fn failed(what: &str, e: std::io::Error) -> ToolError {
    ToolError::new("state_error", format!("{what}: {}", e.kind()))
}

/// Whoever can write the state can erase the record of a payment.
fn private(what: &str, owner: u32, mode: u32, me: u32) -> Result<(), ToolError> {
    let problem = if owner != me {
        "belongs to another user"
    } else if mode & 0o077 != 0 {
        "is open to other users; remove their access with chmod go="
    } else {
        return Ok(());
    };
    Err(ToolError::new("state_error", format!("{what} {problem}")))
}

fn check_private(what: &str, meta: std::io::Result<Metadata>) -> Result<(), ToolError> {
    let meta = meta.map_err(|e| failed(&format!("cannot stat {what}"), e))?;
    let me = rustix::process::geteuid().as_raw();
    private(what, meta.uid(), meta.mode(), me)
}

impl Journal {
    /// One process per key. The lock goes away with the process.
    pub fn open(dir: &Path, agent: Address) -> Result<Self, ToolError> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| failed("cannot create the payment state directory", e))?;
        check_private("the payment state directory", std::fs::metadata(dir))?;
        let name = agent.to_string().to_lowercase();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join(format!("{name}.lock")))
            .map_err(|e| failed("cannot open the payment lock file", e))?;
        check_private("the payment lock file", lock.metadata())?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(ToolError::new(
                "wallet_in_use",
                "another gateway process is making payments with this agent key; close it first",
            )),
            Err(TryLockError::Error(e)) => return Err(failed("cannot lock the payment state", e)),
        }
        let path = dir.join(format!("{name}.json"));
        let state = match File::open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(failed("cannot open the payment state", e)),
            Ok(file) => {
                check_private("the payment state file", file.metadata())?;
                // The parser's message can quote the file, so it is not passed on.
                serde_json::from_reader(std::io::BufReader::new(file)).map_err(|_| {
                    ToolError::new(
                        "state_error",
                        "the payment state file is damaged; payments stay off until the operator repairs it",
                    )
                })?
            }
        };
        Ok(Self {
            path,
            state,
            _lock: lock,
        })
    }

    pub fn save(&mut self) -> Result<(), ToolError> {
        let settled: Vec<u64> = self
            .state
            .payments
            .iter()
            .filter(|(_, p)| !matches!(p.outcome(), None | Some(Outcome::Pending)))
            .map(|(id, _)| *id)
            .collect();
        for id in settled.iter().rev().skip(MAX_SETTLED) {
            self.state.payments.remove(id);
        }
        let on_disk = State {
            last_id: self.state.last_id,
            next_nonce: self.state.next_nonce.clone(),
            payments: self
                .state
                .payments
                .iter()
                .filter(|(_, p)| p.signed.is_some())
                .map(|(id, p)| (*id, p.clone()))
                .collect(),
        };
        self.write(&on_disk)
            .map_err(|e| failed("cannot save the payment state", e))
    }

    fn write(&self, state: &State) -> std::io::Result<()> {
        let tmp = self.path.with_extension("tmp");
        // A leftover from a crash could have another mode.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(state)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        match self.path.parent() {
            Some(dir) => File::open(dir)?.sync_all(),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_of_another_user_or_open_to_others_is_refused() {
        assert!(private("it", 1000, 0o40700, 1000).is_ok());
        assert!(private("it", 1000, 0o100600, 1000).is_ok());
        assert!(private("it", 0, 0o40700, 1000).is_err());
        for mode in [0o40750, 0o40705, 0o40720, 0o100644] {
            assert!(private("it", 1000, mode, 1000).is_err(), "{mode:o}");
        }
    }

    #[test]
    fn expiry_takes_whichever_clock_is_first() {
        let ttl = Duration::from_secs(300);
        let e = Expiry::after(ttl).unwrap();
        let (wall, steady) = (e.made, e.steady - ttl);
        let s = Duration::from_secs;
        assert!(!e.passed_at(wall + s(299), steady + s(299)));
        // Asleep: only the wall clock moved.
        assert!(e.passed_at(wall + s(300), steady + s(1)));
        // Set back a little, then a lot.
        assert!(e.passed_at(wall + s(10), steady + s(300)));
        assert!(e.passed_at(wall - s(3600), steady + s(1)));
    }
}
