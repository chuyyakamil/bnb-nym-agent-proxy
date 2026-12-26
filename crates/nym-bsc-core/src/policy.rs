use std::collections::HashSet;

use anyhow::{ensure, Result};
use url::{Host, Url};

/// Exact-host allowlist. An empty policy denies everything.
#[derive(Clone, Debug, Default)]
pub struct RoutePolicy {
    hosts: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("destination {0} is not on the allowlist")]
    HostNotAllowed(String),
    #[error("scheme {0} is refused, only https is allowed")]
    Scheme(String),
    #[error("{0}: only port 443 is allowed")]
    Port(String),
    #[error("ip address destinations are refused")]
    IpLiteral,
    #[error("credentials in a url are refused")]
    Credentials,
    #[error("url has no host")]
    NoHost,
}

impl PolicyError {
    pub fn host(&self) -> &str {
        match self {
            Self::HostNotAllowed(h) | Self::Port(h) => h,
            _ => "invalid",
        }
    }
}

impl RoutePolicy {
    pub fn new<S: AsRef<str>>(hosts: impl IntoIterator<Item = S>) -> Result<Self> {
        let mut set = HashSet::new();
        for raw in hosts {
            let raw = raw.as_ref();
            // Parsing gives the same lowercase, punycode form that `check` sees.
            let parsed = Url::parse(&format!("https://{raw}/"))?;
            ensure!(
                matches!(parsed.host(), Some(Host::Domain(_)))
                    && parsed.port().is_none()
                    && parsed.username().is_empty()
                    && parsed.path() == "/"
                    && !raw.contains(['*', '/', '@', ':']),
                "allow_hosts entry {raw:?} is not a plain host name"
            );
            set.insert(parsed.host_str().unwrap_or_default().to_string());
        }
        Ok(Self { hosts: set })
    }

    pub fn check(&self, url: &Url) -> Result<(), PolicyError> {
        if url.scheme() != "https" {
            return Err(PolicyError::Scheme(url.scheme().to_string()));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(PolicyError::Credentials);
        }
        let host = match url.host() {
            Some(Host::Domain(h)) => h,
            Some(_) => return Err(PolicyError::IpLiteral),
            None => return Err(PolicyError::NoHost),
        };
        if !self.hosts.contains(host) {
            return Err(PolicyError::HostNotAllowed(host.to_string()));
        }
        // `port` is None when the url uses the scheme default.
        if url.port().is_some() {
            return Err(PolicyError::Port(host.to_string()));
        }
        Ok(())
    }

    pub fn hosts(&self) -> Vec<String> {
        let mut v: Vec<_> = self.hosts.iter().cloned().collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(url: &str) -> Result<(), PolicyError> {
        RoutePolicy::new(["rpc.example.org"])
            .unwrap()
            .check(&Url::parse(url).unwrap())
    }

    #[test]
    fn exact_https_host_only() {
        assert!(check("https://rpc.example.org/x").is_ok());
        assert!(check("https://RPC.example.org:443/").is_ok());
        for bad in [
            "http://rpc.example.org/",
            "https://example.org/",
            "https://a.rpc.example.org/",
            "https://rpc.example.org.evil.test/",
            "https://rpc.example.org./",
            "https://rpc.example.org:8443/",
            "https://user@rpc.example.org/",
            "https://rpc.example.org@evil.test/",
            "https://1.1.1.1/",
            "https://[::1]/",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn empty_policy_denies() {
        let url = Url::parse("https://rpc.example.org/").unwrap();
        assert!(RoutePolicy::default().check(&url).is_err());
    }

    #[test]
    fn rejects_patterns_in_allowlist() {
        for bad in [
            "*.example.org",
            "example.org/x",
            "1.1.1.1",
            "a@b.org",
            "a.org:1",
        ] {
            assert!(RoutePolicy::new([bad]).is_err(), "{bad}");
        }
    }
}
