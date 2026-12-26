use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use nym_bsc_agent::app::{ask_host, kind_name, App};
use nym_bsc_agent::McpGateway;
use nym_bsc_core::config::Config;
use nym_bsc_core::transport::{wait_ready, Transport, TransportKind};
use serde_json::{json, Value};
use url::Url;

/// Local BNB Chain RPC proxy and MCP gateway over the Nym mixnet.
#[derive(Parser)]
#[command(name = "nym-bsc-proxy", version)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the HTTP proxy on the loopback address from the config.
    Serve(ConfigArg),
    /// Check the tunnel and every upstream's chain id. Exits 1 on any problem.
    Check(ConfigArg),
    /// Speak MCP on stdin and stdout.
    Mcp(ConfigArg),
    /// For the owner: show, reprice or release a payment that does not confirm. Stop the MCP
    /// client first; it holds the lock on the agent key.
    Payment {
        #[command(subcommand)]
        action: PaymentCmd,
    },
    /// Print the routing report. Exits 1 if it is missing or a bypass check failed.
    Report {
        #[command(flatten)]
        config: ConfigArg,
        /// Print the raw JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PaymentCmd {
    /// List payments without an outcome.
    Show(ConfigArg),
    /// Send the same call with the same nonce at a higher gas price. Pays at most once.
    Replace {
        /// For example pay-3.
        id: String,
        /// Default: 10% more, or the node's price if that is higher.
        #[arg(long)]
        gas_price_wei: Option<u128>,
        #[command(flatten)]
        config: ConfigArg,
    },
    /// Give up on a payment once the chain shows that another transaction used its nonce.
    Release {
        /// For example pay-3.
        id: String,
        #[command(flatten)]
        config: ConfigArg,
    },
}

#[derive(clap::Args)]
struct ConfigArg {
    #[arg(long, default_value = "nym-bsc.yaml")]
    config: PathBuf,
}

impl ConfigArg {
    fn load(&self) -> Result<Config> {
        Config::load(&self.config)
    }
}

fn app(config: Config) -> Result<App> {
    App::new(config).map_err(|e| anyhow!(e))
}

#[tokio::main]
async fn main() -> ExitCode {
    // stdout belongs to the MCP protocol.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,nym_bsc_core=info,nym_bsc_agent=info".into()),
        )
        .init();
    match run(Cli::parse().command).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Cmd) -> Result<bool> {
    match command {
        Cmd::Serve(c) => serve(app(c.load()?)?).await.map(|()| true),
        Cmd::Check(c) => {
            let app = app(c.load()?)?;
            let ok = check(&app).await;
            app.guard().shutdown().await;
            Ok(ok)
        }
        Cmd::Mcp(c) => {
            let app = app(c.load()?)?;
            let gateway = app.gateway().map_err(|e| anyhow!(e))?;
            app.spawn_exit_ip_lookup();
            let result = McpGateway::new(gateway).serve_stdio().await;
            app.guard().shutdown().await;
            result.map(|()| true).map_err(|e| anyhow!(e))
        }
        Cmd::Payment { action } => {
            let config = match &action {
                PaymentCmd::Show(c) => c,
                PaymentCmd::Replace { config, .. } | PaymentCmd::Release { config, .. } => config,
            };
            let app = app(config.load()?)?;
            let result = payment(&app, &action).await;
            app.guard().shutdown().await;
            println!("{}", serde_json::to_string_pretty(&result?)?);
            Ok(true)
        }
        Cmd::Report { config, json } => report(&config.load()?.report_path, json),
    }
}

async fn payment(app: &App, action: &PaymentCmd) -> Result<Value> {
    let wallet = app
        .wallet()
        .map_err(|e| anyhow!(e))?
        .context("payments are off in this config")?;
    let limit = Duration::from_millis(app.config.tunnel_connect_timeout_ms);
    wait_ready(app.guard(), limit).await?;
    Ok(match action {
        PaymentCmd::Show(_) => wallet.stuck().await?,
        PaymentCmd::Replace {
            id, gas_price_wei, ..
        } => wallet.replace(id, *gas_price_wei).await?,
        PaymentCmd::Release { id, .. } => {
            let mut result = wallet.release(id).await?;
            if let Some(wait) = result["wait_s"].as_u64() {
                eprintln!("the nonce is used; looking again in {wait} s");
                tokio::time::sleep(Duration::from_secs(wait + 1)).await;
                wait_ready(app.guard(), limit).await?;
                result = wallet.release(id).await?;
            }
            result
        }
    })
}

async fn check(app: &App) -> bool {
    let mut ok = true;
    let mut line = |pass: bool, text: String| {
        ok &= pass;
        println!("{} {text}", if pass { "ok  " } else { "FAIL" });
    };
    line(
        app.guard().kind() == TransportKind::Nym,
        format!("transport is {}", kind_name(app.guard().kind())),
    );
    match app.gateway() {
        Ok(_) => line(true, "agent settings".into()),
        Err(e) => line(false, format!("agent settings: {e}")),
    }
    let limit = Duration::from_millis(app.config.tunnel_connect_timeout_ms);
    if let Err(e) = wait_ready(app.guard(), limit).await {
        line(false, format!("tunnel: {e}"));
        return false;
    }
    line(true, "tunnel is ready".into());
    match app.proxy.exit_ip().await {
        Ok(_) => line(
            true,
            format!(
                "exit address {}",
                app.guard().exit_ip_masked().unwrap_or_default()
            ),
        ),
        Err(e) => line(false, format!("exit address: {e}")),
    }
    let mut upstreams: BTreeMap<(&str, &Url), u64> = BTreeMap::new();
    for (name, net) in &app.config.networks {
        for url in net
            .read_rpcs
            .iter()
            .chain(&net.log_rpcs)
            .chain(&net.broadcast_rpcs)
        {
            upstreams.insert((name, url), net.chain_id);
        }
    }
    for ((name, url), want) in upstreams {
        let host = url.host_str().unwrap_or("?");
        match chain_id(app, url).await {
            Ok(got) if got == want => line(true, format!("{name} {host} chain id {got}")),
            Ok(got) => line(
                false,
                format!("{name} {host} chain id {got}, config says {want}"),
            ),
            Err(e) => line(false, format!("{name} {host}: {e:#}")),
        }
    }
    ok
}

/// Mixnet sessions drop now and then, so a host gets three tries, each on a ready tunnel.
async fn chain_id(app: &App, url: &Url) -> Result<u64> {
    let limit = Duration::from_millis(app.config.tunnel_connect_timeout_ms);
    let mut last = anyhow!("not tried");
    for _ in 0..3 {
        wait_ready(app.guard(), limit).await?;
        match chain_id_once(app, url).await {
            Ok(id) => return Ok(id),
            Err(e) => last = e,
        }
    }
    Err(last.context("3 tries failed"))
}

async fn chain_id_once(app: &App, url: &Url) -> Result<u64> {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "eth_chainId", "params": []});
    let result = ask_host(app.guard(), url, &body)
        .await
        .map_err(|e| anyhow!(e))?;
    result
        .as_str()
        .and_then(|s| u64::from_str_radix(s.strip_prefix("0x")?, 16).ok())
        .context("no chain id in the reply")
}

fn report(path: &Path, raw: bool) -> Result<bool> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let report: Value = serde_json::from_str(&text).context("parse report")?;
    let checks = report["bypass_checks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let passed = !checks.is_empty() && checks.iter().all(|c| c["passed"] == true);
    if raw {
        println!("{text}");
        return Ok(passed);
    }
    let s = |v: &Value| v.as_str().unwrap_or("-").to_string();
    println!(
        "Generated {} with transport {}",
        s(&report["generated_at"]),
        s(&report["transport"])
    );
    if report["transport"] != "nym" {
        println!("These are not mixnet measurements.");
    }
    println!("\nFlows");
    for f in report["flows"].as_array().into_iter().flatten() {
        print!(
            "  {} {} {}",
            s(&f["route"]),
            s(&f["flow"]),
            s(&f["destination"])
        );
        match f["exception_reason"].as_str() {
            Some(reason) => println!(" ({reason})"),
            None => println!(),
        }
    }
    let ip = &report["source_ip"];
    println!(
        "\nSource address at {}: clearnet {}, mixnet {}",
        s(&ip["echo_service"]),
        s(&ip["clearnet_masked"]),
        s(&ip["mixnet"])
    );
    println!("\nBypass checks");
    for c in &checks {
        let mark = if c["passed"] == true { "ok  " } else { "FAIL" };
        println!("  {mark} {}: {}", s(&c["name"]), s(&c["observed"]));
    }
    println!("\nLatency in ms, p50/p95");
    for l in report["latency"].as_array().into_iter().flatten() {
        println!(
            "  {}: clearnet {}/{}, mixnet {}/{}, {} samples, {} failures",
            s(&l["flow"]),
            l["clearnet_ms"]["p50"],
            l["clearnet_ms"]["p95"],
            l["mixnet_ms"]["p50"],
            l["mixnet_ms"]["p95"],
            l["samples"],
            l["failures"]
        );
    }
    Ok(passed)
}

async fn serve(app: App) -> Result<()> {
    app.spawn_exit_ip_lookup();
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    nym_bsc_core::server::serve(app.proxy, stop).await
}
