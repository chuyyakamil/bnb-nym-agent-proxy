use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::policy::RoutePolicy;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    Nym,
    Simulated,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "defaults::listen")]
    pub listen_addr: SocketAddr,
    pub transport_mode: TransportMode,
    #[serde(default = "defaults::yes")]
    pub fail_closed: bool,
    #[serde(default)]
    pub ipr_address: Option<String>,
    #[serde(default = "defaults::dns")]
    pub mixnet_dns_servers: Vec<SocketAddr>,
    #[serde(default = "defaults::request_timeout")]
    pub request_timeout_ms: u64,
    /// Limit for one call with all its retries. No attempt starts that could overrun it.
    #[serde(default = "defaults::deadline")]
    pub total_deadline_ms: u64,
    #[serde(default = "defaults::attempts")]
    pub max_attempts: u32,
    #[serde(default = "defaults::connect_timeout")]
    pub tunnel_connect_timeout_ms: u64,
    /// Idle interval between DNS probes sent through the tunnel. 0 turns them off.
    #[serde(default = "defaults::health")]
    pub health_check_interval_s: u64,
    #[serde(default = "defaults::concurrency")]
    pub max_concurrent_requests: usize,
    #[serde(default = "defaults::audit_path")]
    pub audit_db_path: PathBuf,
    #[serde(default = "defaults::report_path")]
    pub report_path: PathBuf,
    /// Built dashboard, served at `/`.
    #[serde(default = "defaults::console_dir")]
    pub console_dir: PathBuf,
    #[serde(default = "defaults::ip_echo")]
    pub ip_echo_url: Url,
    /// Browser origins, besides the proxy's own, that may call the local API.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    #[serde(default)]
    pub swizzle: Swizzle,
    pub allow_hosts: Vec<String>,
    pub networks: BTreeMap<String, Network>,
    /// Parsed by nym-bsc-agent.
    #[serde(default)]
    pub agent: Option<serde_yaml::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub chain_id: u64,
    #[serde(default)]
    pub label: String,
    pub read_rpcs: Vec<Url>,
    pub broadcast_rpcs: Vec<Url>,
    /// Upstreams for eth_getLogs. Falls back to `read_rpcs`.
    #[serde(default)]
    pub log_rpcs: Vec<Url>,
    /// Must be set for a network that has a single public RPC operator.
    #[serde(default)]
    pub allow_shared_upstream: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Swizzle {
    pub broadcast_delay_min_ms: u64,
    pub broadcast_delay_max_ms: u64,
    pub broadcast_delay_poisson_mean_ms: u64,
    pub log_range_grid_spacing: u64,
    pub log_range_start_jitter: u64,
    pub log_range_concurrency: usize,
    pub log_chunk_min_blocks: u64,
    pub log_chunk_max_blocks: u64,
    pub log_chunk_max_overlap: u64,
    pub log_max_blocks: u64,
}

impl Default for Swizzle {
    fn default() -> Self {
        Self {
            broadcast_delay_min_ms: 400,
            broadcast_delay_max_ms: 2400,
            broadcast_delay_poisson_mean_ms: 1100,
            log_range_grid_spacing: 256,
            log_range_start_jitter: 128,
            log_range_concurrency: 3,
            log_chunk_min_blocks: 400,
            log_chunk_max_blocks: 1000,
            log_chunk_max_overlap: 16,
            log_max_blocks: 20_000,
        }
    }
}

impl Network {
    pub fn log_pool(&self) -> &[Url] {
        if self.log_rpcs.is_empty() {
            &self.read_rpcs
        } else {
            &self.log_rpcs
        }
    }

    /// Hosts used by more than one of the read, log and broadcast pools.
    pub fn shared_hosts(&self) -> Vec<String> {
        let mut seen = BTreeMap::<&str, usize>::new();
        for pool in [&self.read_rpcs, &self.log_rpcs, &self.broadcast_rpcs] {
            let hosts: BTreeSet<_> = pool.iter().filter_map(Url::host_str).collect();
            for host in hosts {
                *seen.entry(host).or_default() += 1;
            }
        }
        seen.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(h, _)| h.to_string())
            .collect()
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        Self::from_yaml(&text)
    }

    pub fn from_yaml(text: &str) -> Result<Self> {
        let config: Self = serde_yaml::from_str(text).context("parse config")?;
        config.validate()?;
        for warning in config.warnings() {
            tracing::warn!("{warning}");
        }
        Ok(config)
    }

    /// Problems that do not stop the proxy: networks where one operator sees more than
    /// one kind of traffic.
    pub fn warnings(&self) -> Vec<String> {
        self.networks
            .iter()
            .flat_map(|(name, net)| {
                net.shared_hosts().into_iter().map(move |host| {
                    format!("network {name}: {host} is in more than one of the read, log and broadcast pools")
                })
            })
            .collect()
    }

    pub fn policy(&self) -> Result<RoutePolicy> {
        RoutePolicy::new(&self.allow_hosts)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.listen_addr.ip().is_loopback(),
            "listen_addr must be a loopback address"
        );
        ensure!(
            self.fail_closed,
            "fail_closed: false is not supported, there is no direct path to fall back to"
        );
        ensure!(
            self.request_timeout_ms > 0,
            "request_timeout_ms must be > 0"
        );
        ensure!(
            self.total_deadline_ms >= self.request_timeout_ms && self.max_attempts > 0,
            "total_deadline_ms must cover request_timeout_ms and max_attempts must be > 0"
        );
        ensure!(
            self.max_concurrent_requests > 0,
            "max_concurrent_requests must be > 0"
        );
        ensure!(
            !self.mixnet_dns_servers.is_empty(),
            "mixnet_dns_servers is empty"
        );
        let s = &self.swizzle;
        ensure!(
            s.broadcast_delay_min_ms < s.broadcast_delay_max_ms
                && s.broadcast_delay_poisson_mean_ms > 0,
            "swizzle broadcast delay bounds are inverted or the mean is zero"
        );
        ensure!(
            s.log_range_grid_spacing > 0 && s.log_range_concurrency > 0 && s.log_max_blocks > 0,
            "swizzle log settings must be > 0"
        );
        ensure!(
            s.log_chunk_min_blocks <= s.log_chunk_max_blocks
                && s.log_chunk_max_overlap >= 1
                && s.log_chunk_max_overlap < s.log_chunk_min_blocks,
            "swizzle log chunk bounds are inverted or the overlap is not below the chunk size"
        );

        let policy = self.policy()?;
        policy.check(&self.ip_echo_url).context("ip_echo_url")?;
        ensure!(!self.networks.is_empty(), "networks is empty");
        for (name, net) in &self.networks {
            ensure!(!net.read_rpcs.is_empty(), "{name}: read_rpcs is empty");
            ensure!(
                !net.broadcast_rpcs.is_empty(),
                "{name}: broadcast_rpcs is empty"
            );
            for url in net
                .read_rpcs
                .iter()
                .chain(&net.broadcast_rpcs)
                .chain(&net.log_rpcs)
            {
                policy
                    .check(url)
                    .with_context(|| format!("network {name}"))?;
            }
            if !net.allow_shared_upstream {
                for b in &net.broadcast_rpcs {
                    let mut readers = net.read_rpcs.iter().chain(&net.log_rpcs);
                    if readers.any(|r| r.host_str() == b.host_str()) {
                        bail!(
                            "{name}: {} serves both reads and broadcasts; use another host or set allow_shared_upstream",
                            b.host_str().unwrap_or_default()
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

mod defaults {
    use super::*;

    pub fn listen() -> SocketAddr {
        ([127, 0, 0, 1], 8545).into()
    }
    pub fn yes() -> bool {
        true
    }
    pub fn dns() -> Vec<SocketAddr> {
        vec![([1, 1, 1, 1], 53).into(), ([9, 9, 9, 9], 53).into()]
    }
    pub fn request_timeout() -> u64 {
        25_000
    }
    pub fn deadline() -> u64 {
        90_000
    }
    pub fn attempts() -> u32 {
        4
    }
    pub fn connect_timeout() -> u64 {
        120_000
    }
    pub fn health() -> u64 {
        60
    }
    pub fn concurrency() -> usize {
        6
    }
    pub fn audit_path() -> PathBuf {
        "./data/nym-bsc-audit.db".into()
    }
    pub fn console_dir() -> PathBuf {
        "./dashboard/dist/console".into()
    }
    pub fn report_path() -> PathBuf {
        "./reports/routing-report.json".into()
    }
    pub fn ip_echo() -> Url {
        Url::parse("https://api.ipify.org/").expect("static url")
    }
}
