//! Scans the source of this workspace for direct sockets and name lookups outside the
//! transports. It does not look into dependencies; only a packet capture covers those.
//! clippy.toml bans the same items by resolved path.

use std::path::{Path, PathBuf};

const BANNED: &[&str] = &[
    "TcpStream",
    "TcpSocket",
    "UdpSocket",
    "lookup_host",
    "ToSocketAddrs",
    "to_socket_addrs",
    "getaddrinfo",
    "hickory_resolver",
    "reqwest",
    "ureq",
    "tokio::net::*",
    "std::net::*",
];

/// The only file that may use direct sockets, and it needs a non-default feature.
const BASELINE: &str = "transport/clearnet.rs";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn violations(source: &str) -> Vec<String> {
    source
        .lines()
        .take_while(|l| l.trim() != "#[cfg(test)]")
        .filter(|l| !l.trim_start().starts_with("//"))
        .filter(|l| BANNED.iter().any(|b| l.contains(b)))
        .map(|l| l.trim().to_string())
        .collect()
}

#[test]
fn no_direct_sockets_in_default_build() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "../nym-bsc-agent/src", "../nym-bsc-cli/src"] {
        rust_files(&core.join(dir), &mut files);
    }
    assert!(files.len() > 8, "source scan found too few files");
    let mut found = Vec::new();
    for file in files.iter().filter(|f| !f.ends_with(BASELINE)) {
        for line in violations(&std::fs::read_to_string(file).unwrap()) {
            found.push(format!("{}: {line}", file.display()));
        }
    }
    assert!(
        found.is_empty(),
        "direct network use:\n{}",
        found.join("\n")
    );
}

#[test]
fn scan_catches_a_planted_leak() {
    assert_eq!(
        violations("let s = tokio::net::TcpStream::connect(a);").len(),
        1
    );
    assert_eq!(
        violations("for a in tokio::net::lookup_host(h).await? {}").len(),
        1
    );
    assert!(violations("// a TcpStream in a comment").is_empty());
}

#[test]
fn baseline_is_gated() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR"));
    let seam = std::fs::read_to_string(core.join("src/transport.rs")).unwrap();
    assert!(seam.contains("#[cfg(feature = \"clearnet-baseline\")]\npub mod clearnet;"));
    let manifest = std::fs::read_to_string(core.join("Cargo.toml")).unwrap();
    assert!(!manifest.contains("default = ["));
}
