//! Runs the built binary with the simulated transport. No network.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};

const KEY: &str = "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";

fn write_config(dir: &Path, agent: &str) {
    let text = format!(
        r#"
transport_mode: simulated
allow_hosts: [read.invalid, send.invalid, api.ipify.org]
audit_db_path: "{0}/audit.db"
report_path: "{0}/report.json"
networks:
  bsc-testnet:
    chain_id: 97
    read_rpcs: ["https://read.invalid"]
    broadcast_rpcs: ["https://send.invalid"]
{agent}
"#,
        dir.display()
    );
    std::fs::write(dir.join("c.yaml"), text).unwrap();
}

fn run(dir: &Path, command: &str, stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nym-bsc-proxy"))
        .args(command.split(' '))
        .arg("--config")
        .arg(dir.join("c.yaml"))
        .env("TEST_AGENT_KEY", KEY)
        .env("RUST_LOG", "trace")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn check_fails_when_the_transport_is_not_the_mixnet() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), "");
    let out = run(dir.path(), "check", "");
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("FAIL transport is simulated"), "{text}");
}

#[test]
fn a_missing_config_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    for command in ["serve", "check", "mcp", "report", "payment show"] {
        assert_eq!(
            run(dir.path(), command, "").status.code(),
            Some(1),
            "{command}"
        );
    }
}

#[test]
fn mcp_keeps_stdout_clean_and_the_key_out_of_logs() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        "agent: {payments: {enabled: true, key_env: TEST_AGENT_KEY, vaults: {97: \"0x5FbDB2315678afecb367f032d93F642f64180aa3\"}}}",
    );
    let input = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18",
            "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "privacy_status", "arguments": {}}}),
    ]
    .map(|m| format!("{m}\n"))
    .concat();
    let out = run(dir.path(), "mcp", &input);
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let replies: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not JSON: {l}")))
        .collect();
    let status = replies.iter().find(|r| r["id"] == 2).expect("status reply");
    let status = &status["result"]["structuredContent"];
    assert_eq!(status["transport"], "simulated", "{stdout} {stderr}");
    assert_eq!(status["payments_enabled"], true);
    assert!(!stdout.contains(&KEY[2..20]) && !stderr.contains(&KEY[2..20]));
}

#[test]
fn report_says_when_numbers_are_simulated_and_fails_on_a_failed_check() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), "");
    let mut report = json!({"generated_at": "t", "environment": "e", "transport": "simulated", "flows": [],
        "source_ip": null, "latency": [], "bypass_checks": [
            {"name": "n", "method": "m", "expected": "e", "observed": "o", "passed": true}]});
    std::fs::write(dir.path().join("report.json"), report.to_string()).unwrap();
    let out = run(dir.path(), "report", "");
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("not mixnet measurements"));
    report["bypass_checks"][0]["passed"] = json!(false);
    std::fs::write(dir.path().join("report.json"), report.to_string()).unwrap();
    assert_eq!(run(dir.path(), "report", "").status.code(), Some(1));
}

#[test]
fn payment_commands_need_payments_on_and_a_known_payment() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), "");
    let out = run(dir.path(), "payment show", "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("payments are off"));

    let agent = format!(
        "agent: {{payments: {{enabled: true, key_env: TEST_AGENT_KEY, state_dir: \"{}/state\", vaults: {{97: \"0x5FbDB2315678afecb367f032d93F642f64180aa3\"}}}}}}",
        dir.path().display()
    );
    write_config(dir.path(), &agent);
    let out = run(dir.path(), "payment show", "");
    let shown: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["stuck"], json!([]));
    for command in ["payment replace pay-1", "payment release pay-1"] {
        let out = run(dir.path(), command, "");
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("unknown_payment"), "{stderr}");
        assert!(!stderr.contains(&KEY[2..20]));
    }
}
