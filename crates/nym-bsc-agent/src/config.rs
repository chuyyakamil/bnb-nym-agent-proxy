use std::collections::BTreeMap;
use std::path::PathBuf;

use alloy_primitives::Address;
use serde::Deserialize;

/// Chains whose coins have no market value. Anything else counts as mainnet.
const TEST_CHAIN_IDS: &[u64] = &[97, 5611, 1105, 1337, 31337];

pub fn is_test_chain(chain_id: u64) -> bool {
    TEST_CHAIN_IDS.contains(&chain_id)
}

/// The `agent:` section of the proxy config.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub payments: PaymentsConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PaymentsConfig {
    pub enabled: bool,
    pub allow_mainnet: bool,
    /// Chain id to vault address. A chain missing here cannot be paid on.
    pub vaults: BTreeMap<u64, Address>,
    pub key_file: Option<PathBuf>,
    pub key_env: Option<String>,
    /// Where signed payments are recorded. Default `~/.local/state/nym-bsc-proxy`. Processes
    /// that share a key must share this directory, or its lock cannot see them.
    pub state_dir: Option<PathBuf>,
    pub max_gas_price_gwei: u64,
    pub max_gas: u64,
    /// Per chain id, over the built-in defaults. A lower answer from a node is raised to this.
    pub min_gas_price_wei: BTreeMap<u64, u64>,
    pub min_gas: u64,
    pub prepared_ttl_s: u64,
    /// How far apart two looks must be before a payment counts as replaced.
    pub replaced_after_s: u64,
}

impl Default for PaymentsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_mainnet: false,
            vaults: BTreeMap::new(),
            key_file: None,
            key_env: None,
            state_dir: None,
            max_gas_price_gwei: 10,
            max_gas: 200_000,
            min_gas_price_wei: BTreeMap::new(),
            // pay() used 109,470 gas for a new recipient on anvil.
            min_gas: 100_000,
            prepared_ttl_s: 300,
            replaced_after_s: 120,
        }
    }
}

/// The parser quotes what it rejects, and that can be a key pasted into the wrong field.
fn redact(text: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric();
    text.split_inclusive(|c| !word(c))
        .map(|part| {
            let run = part.trim_end_matches(|c| !word(c));
            if run.len() < 40 {
                part.to_string()
            } else {
                format!("[redacted]{}", &part[run.len()..])
            }
        })
        .collect()
}

impl AgentConfig {
    pub fn from_yaml(section: Option<&serde_yaml::Value>) -> Result<Self, String> {
        let config: Self = match section {
            None | Some(serde_yaml::Value::Null) => Self::default(),
            Some(value) => serde_yaml::from_value(value.clone())
                .map_err(|e| format!("agent section: {}", redact(&e.to_string())))?,
        };
        config.payments.validate()?;
        Ok(config)
    }
}

impl PaymentsConfig {
    /// Defaults are the prices the public nodes asked for on 2026-12-26.
    pub fn min_gas_price(&self, chain_id: u64) -> u64 {
        let default = match chain_id {
            56 => 50_000_000,
            97 => 100_000_000,
            _ => 1_000_000,
        };
        *self.min_gas_price_wei.get(&chain_id).unwrap_or(&default)
    }

    pub fn max_gas_price(&self) -> u128 {
        u128::from(self.max_gas_price_gwei) * 1_000_000_000
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.vaults.is_empty() {
            return Err("agent.payments is enabled but no vaults are listed".into());
        }
        if self.key_file.is_some() == self.key_env.is_some() {
            return Err("agent.payments needs exactly one of key_file and key_env".into());
        }
        if self
            .key_env
            .as_deref()
            .is_some_and(|name| !is_env_name(name))
        {
            return Err(
                "agent.payments.key_env must be the name of an environment variable, not a key"
                    .into(),
            );
        }
        if self.min_gas > self.max_gas {
            return Err("agent.payments.min_gas is over max_gas".into());
        }
        if self.replaced_after_s < 30 {
            return Err("agent.payments.replaced_after_s must be at least 30".into());
        }
        for (chain_id, vault) in &self.vaults {
            if u128::from(self.min_gas_price(*chain_id)) > self.max_gas_price() {
                return Err(format!(
                    "the lowest gas price for chain {chain_id} is over max_gas_price_gwei"
                ));
            }
            if vault.is_zero() {
                return Err(format!("vault for chain {chain_id} is the zero address"));
            }
            if !is_test_chain(*chain_id) && !self.allow_mainnet {
                return Err(format!(
                    "chain {chain_id} is not a known test chain; set agent.payments.allow_mainnet to use it"
                ));
            }
        }
        Ok(())
    }
}

/// A bare hex key can look like a name, so a name of that length is refused too.
pub fn is_env_name(name: &str) -> bool {
    let hex_key = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
    !hex_key
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> Result<AgentConfig, String> {
        AgentConfig::from_yaml(Some(&serde_yaml::from_str(yaml).unwrap()))
    }

    const VAULT: &str = "\"0x5FbDB2315678afecb367f032d93F642f64180aa3\"";

    #[test]
    fn payments_are_off_by_default() {
        assert!(!AgentConfig::from_yaml(None).unwrap().payments.enabled);
        assert!(!parse("{}").unwrap().payments.enabled);
    }

    #[test]
    fn mainnet_needs_its_own_switch() {
        for chain in [56, 204, 1, 424242] {
            let base =
                format!("payments: {{enabled: true, key_env: K, vaults: {{{chain}: {VAULT}}}");
            assert!(parse(&format!("{base}}}"))
                .unwrap_err()
                .contains("allow_mainnet"));
            assert!(parse(&format!("{base}, allow_mainnet: true}}")).is_ok());
        }
        assert!(parse(&format!(
            "payments: {{enabled: true, key_env: K, vaults: {{97: {VAULT}}}}}"
        ))
        .is_ok());
    }

    #[test]
    fn rejects_incomplete_or_misspelled_settings() {
        assert!(parse("payments: {enabled: true, key_env: K}").is_err());
        assert!(parse(&format!(
            "payments: {{enabled: true, vaults: {{97: {VAULT}}}}}"
        ))
        .is_err());
        assert!(parse("payments: {enable: true}").is_err());
    }

    #[test]
    fn floors_must_fit_under_the_caps() {
        let with = |extra: &str| {
            parse(&format!(
                "payments: {{enabled: true, key_env: K, vaults: {{97: {VAULT}}}, {extra}}}"
            ))
        };
        let ok = with("min_gas_price_wei: {97: 5}").unwrap().payments;
        assert_eq!(ok.min_gas_price(97), 5);
        assert_eq!(ok.min_gas_price(56), 50_000_000);
        assert!(with("min_gas_price_wei: {97: 10000000001}").is_err());
        assert!(with("min_gas: 200001").is_err());
        assert!(with("replaced_after_s: 0").is_err());
    }

    #[test]
    fn a_key_in_the_wrong_field_is_not_echoed() {
        let key = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        for text in [
            format!("payments: {{enabled: true, vaults: {{97: {VAULT}}}, key_env: \"{key}\"}}"),
            format!("payments: {{enabled: true, vaults: {{97: {VAULT}}}, key_env: \"0x{key}\"}}"),
            format!("payments: {{0x{key}: 1}}"),
            format!("payments: {{vaults: {{97: \"0x{key}\"}}}}"),
            format!("payments: \"0x{key}\""),
        ] {
            let e = parse(&text).unwrap_err();
            assert!(!e.contains(&key[..16]), "{e}");
        }
    }
}
