use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use alloy_primitives::B256;
use alloy_signer_local::PrivateKeySigner;
use zeroize::Zeroizing;

use crate::config::{is_env_name, PaymentsConfig};

/// Errors name the setting and the problem. The setting's value stays out: people paste the key there.
pub fn load(config: &PaymentsConfig) -> Result<PrivateKeySigner, String> {
    match (&config.key_file, &config.key_env) {
        (Some(path), None) => from_file(path),
        (None, Some(var)) => {
            if !is_env_name(var) {
                return Err("key_env is not the name of an environment variable".into());
            }
            let text = std::env::var(var)
                .map(Zeroizing::new)
                .map_err(|_| "the variable named by key_env is unset or not text")?;
            parse(&text)
                .ok_or_else(|| "the variable named by key_env is not a 32-byte hex key".into())
        }
        _ => Err("exactly one of key_file and key_env must be set".into()),
    }
}

fn from_file(path: &Path) -> Result<PrivateKeySigner, String> {
    // O_NONBLOCK so a fifo at this path cannot hang startup.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0o4000)
        .open(path)
        .map_err(|e| format!("cannot open key_file: {}", e.kind()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat key_file: {}", e.kind()))?;
    if !meta.is_file() {
        return Err("key_file is not a regular file".into());
    }
    if meta.mode() & 0o177 != 0 {
        return Err(format!(
            "key_file has mode {:o}, expected 600",
            meta.mode() & 0o777
        ));
    }
    let mut text = Zeroizing::new(String::new());
    file.by_ref()
        .take(256)
        .read_to_string(&mut text)
        .map_err(|_| "key_file is not readable text")?;
    parse(&text).ok_or_else(|| "key_file does not hold a 32-byte hex key".into())
}

fn parse(text: &str) -> Option<PrivateKeySigner> {
    let bytes = Zeroizing::new(text.trim().parse::<B256>().ok()?.0);
    PrivateKeySigner::from_slice(bytes.as_ref()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    // Public anvil dev key 0.
    const KEY: &str = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    fn write(text: &str, mode: u32) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        (dir, path)
    }

    #[test]
    fn loads_a_private_file() {
        let (_d, path) = write(&format!("{KEY}\n"), 0o600);
        assert_eq!(
            from_file(&path).unwrap().address().to_string(),
            "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
        );
    }

    #[test]
    fn refuses_open_permissions() {
        for mode in [0o644, 0o640, 0o604, 0o700] {
            let (_d, path) = write(KEY, mode);
            assert!(from_file(&path).unwrap_err().contains("expected 600"));
        }
    }

    #[test]
    fn errors_do_not_echo_the_key() {
        let broken = &KEY[..KEY.len() - 1];
        let (_d, path) = write(broken, 0o600);
        let err = from_file(&path).unwrap_err();
        assert!(!err.contains(&broken[2..12]), "{err}");
        for bare in [KEY, &KEY[2..]] {
            let env = PaymentsConfig {
                key_env: Some(bare.into()),
                ..Default::default()
            };
            let file = PaymentsConfig {
                key_file: Some(bare.into()),
                ..Default::default()
            };
            for config in [env, file] {
                let err = load(&config).unwrap_err();
                assert!(!err.contains(&KEY[2..12]), "{err}");
            }
        }
        let signer = parse(KEY).unwrap();
        assert!(!format!("{signer:?}").contains(&KEY[2..12]));
    }
}
