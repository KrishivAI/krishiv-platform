// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's own configuration (router.md section 8: `krishiv.router.*`): a TOML file whose `[router]`
//! table holds the keys below without the prefix. Unknown keys are refused, so a misspelt key is an error at
//! start, never a default taken in silence. *The registry of TA1.19 (`krishiv-platform-config`) does not exist
//! yet; the keys move there unchanged when it does.*
//!
//! ```toml
//! [router]
//! listen = ["0.0.0.0:443"]                       # krishiv.router.listen
//! trusted_balancers = ["10.0.0.5"]              # krishiv.router.trusted_balancers (PROXY v2 read from these)
//! platformd_socket = "/run/krishiv/internal.sock"  # krishiv.router.platformd_socket
//! snapshot_file = "/var/lib/krishiv/router-table.json"  # krishiv.router.snapshot_file
//! health_listen = "127.0.0.1:9441"              # krishiv.router.health_listen (/livez, /readyz)
//! hello_timeout_ms = 5000                        # krishiv.router.hello_timeout_ms
//! connect_timeout_ms = 5000                      # krishiv.router.connect_timeout_ms
//! router_id = "router-1"                         # krishiv.router.router_id (absent: no wake on connect)
//! hold_timeout_ms = 100000                       # krishiv.router.hold_timeout_ms
//! ```

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::conn::ConnConfig;
use crate::hold::Waker;
use crate::proxy;
use crate::refusals::Refusals;
use crate::source::Hellos;
use crate::stream::StreamConfig;

/// Why the configuration is not used: the router does not start.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file cannot be read.
    #[error("router config {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not valid TOML of the keys below, or names an unknown key.
    #[error("router config: {0}")]
    Parse(#[from] toml::de::Error),
    /// A value is out of its range.
    #[error("router config: {0}")]
    Invalid(&'static str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    router: RouterConfig,
}

/// The `[router]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    /// Where clients connect (TCP); at least one.
    pub listen: Vec<SocketAddr>,
    /// Load balancers whose PROXY v2 header is read.
    #[serde(default)]
    pub trusted_balancers: Vec<IpAddr>,
    /// `platformd`'s program-internal Unix socket.
    pub platformd_socket: PathBuf,
    /// The snapshot file (section 4.3).
    pub snapshot_file: PathBuf,
    /// Where `/livez` and `/readyz` are served.
    pub health_listen: SocketAddr,
    /// The bound on the PROXY header and the hello, in milliseconds (default 5000).
    #[serde(default = "five_seconds")]
    pub hello_timeout_ms: u64,
    /// The bound on connecting to a member, in milliseconds (default 5000).
    #[serde(default = "five_seconds")]
    pub connect_timeout_ms: u64,
    /// This copy's name in the wake call and its audit record. Without it nothing is woken: a connection to a
    /// stopped compute closes (`wake_pending`); one to a `starting` compute is still held until it runs.
    #[serde(default)]
    pub router_id: Option<String>,
    /// The longest a connection is held while its compute starts, in milliseconds (default 100000).
    #[serde(default = "hold_timeout")]
    pub hold_timeout_ms: u64,
}

const fn five_seconds() -> u64 {
    5_000
}

const fn hold_timeout() -> u64 {
    100_000
}

/// The longest hold: 150 s, the limit for a cluster (section 5.2).
const MAX_HOLD_MS: u64 = 150_000;

/// The longest `router_id`, `platformd`'s own bound.
const MAX_ROUTER_ID: usize = 128;

/// The longest either timeout may be: a minute.
const MAX_TIMEOUT_MS: u64 = 60_000;

impl RouterConfig {
    /// Parses the text of a config file.
    ///
    /// # Errors
    /// Not TOML, an unknown or missing key, no listen address, or a timeout outside 1 ms to 60 s (the
    /// hold: 150 s), or a `router_id` that is empty, longer than 128 bytes or has a control character.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let config = toml::from_str::<File>(text)?.router;
        if config.listen.is_empty() {
            return Err(ConfigError::Invalid("listen needs at least one address"));
        }
        for ms in [config.hello_timeout_ms, config.connect_timeout_ms] {
            if ms == 0 || ms > MAX_TIMEOUT_MS {
                return Err(ConfigError::Invalid(
                    "hello_timeout_ms and connect_timeout_ms are 1 to 60000",
                ));
            }
        }
        if config.hold_timeout_ms == 0 || config.hold_timeout_ms > MAX_HOLD_MS {
            return Err(ConfigError::Invalid("hold_timeout_ms is 1 to 150000"));
        }
        // What `platformd` takes: with another one it would refuse every wake and every refusal this copy reports.
        if config.router_id.as_deref().is_some_and(|id| {
            !(1..=MAX_ROUTER_ID).contains(&id.len()) || id.chars().any(char::is_control)
        }) {
            return Err(ConfigError::Invalid(
                "router_id is 1 to 128 bytes with no control character",
            ));
        }
        Ok(config)
    }

    /// Reads and parses a config file.
    ///
    /// # Errors
    /// As [`RouterConfig::parse`], or the file cannot be read.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text)
    }

    /// The bounds of one connection, with a fresh [`Waker`] and fresh [`Refusals`]: called once per router.
    #[must_use]
    pub fn conn(&self) -> ConnConfig {
        let mut waker = self.router_id.clone().map_or_else(Waker::hold_only, |id| {
            Waker::new(self.platformd_socket.clone(), id)
        });
        waker.hold_timeout = Duration::from_millis(self.hold_timeout_ms);
        ConnConfig {
            hello_timeout: Duration::from_millis(self.hello_timeout_ms),
            connect_timeout: Duration::from_millis(self.connect_timeout_ms),
            trusted_balancers: self.trusted_balancers.clone(),
            path: proxy::Path::Public,
            wake: Some(Arc::new(waker)),
            hellos: Hellos::default(),
            refusals: Some(Arc::new(Refusals::new(
                self.platformd_socket.clone(),
                self.router_id.clone(),
            ))),
        }
    }

    /// The stream's settings.
    #[must_use]
    pub fn stream(&self) -> StreamConfig {
        StreamConfig::new(self.platformd_socket.clone(), self.snapshot_file.clone())
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the router's config: the documented example, defaults, and every refusal.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use super::*;

    const MINIMAL: &str = r#"
    [router]
    listen = ["127.0.0.1:8443"]
    platformd_socket = "/run/k/internal.sock"
    snapshot_file = "/var/lib/k/table.json"
    health_listen = "127.0.0.1:9441"
    "#;

    #[test]
    fn the_documented_example_parses() {
        let doc = include_str!("config.rs");
        let example: String = doc
            .lines()
            .skip_while(|l| !l.starts_with("//! ```toml"))
            .skip(1)
            .take_while(|l| !l.starts_with("//! ```"))
            .map(|l| l.trim_start_matches("//!").trim_start())
            .map(|l| format!("{l}\n"))
            .collect();
        let config = RouterConfig::parse(&example).unwrap();
        assert_eq!(config.listen, vec!["0.0.0.0:443".parse().unwrap()]);
        assert_eq!(
            config.trusted_balancers,
            vec!["10.0.0.5".parse::<IpAddr>().unwrap()]
        );
        let conn = config.conn();
        assert_eq!(conn.trusted_balancers, config.trusted_balancers);
        assert_eq!(conn.path, proxy::Path::Public);
        let waker = conn.wake.unwrap();
        assert_eq!(waker.hold_timeout, crate::hold::HOLD_TIMEOUT);
    }

    #[test]
    fn defaults() {
        let config = RouterConfig::parse(MINIMAL).unwrap();
        assert!(config.trusted_balancers.is_empty());
        assert_eq!(config.conn().hello_timeout, Duration::from_secs(5));
        assert_eq!(config.conn().connect_timeout, Duration::from_secs(5));
        let stream = config.stream();
        assert_eq!(stream.socket, PathBuf::from("/run/k/internal.sock"));
        assert_eq!(stream.snapshot_file, PathBuf::from("/var/lib/k/table.json"));
        // No `router_id`: a waker that holds a `starting` compute and wakes nothing.
        let waker = config.conn().wake.unwrap();
        assert!(!waker.wakes_on_connect());
        assert_eq!(waker.hold_timeout, crate::hold::HOLD_TIMEOUT);
    }

    #[test]
    fn refusals() {
        let unknown = format!("{MINIMAL}hold_timeout_secs = 3\n");
        assert!(matches!(
            RouterConfig::parse(&unknown),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            RouterConfig::parse("[router]\nlisten = []\n"),
            Err(ConfigError::Parse(_))
        ));
        let empty = MINIMAL.replace(r#"["127.0.0.1:8443"]"#, "[]");
        assert!(matches!(
            RouterConfig::parse(&empty),
            Err(ConfigError::Invalid(_))
        ));
        for ms in ["0", "60001"] {
            let text = format!("{MINIMAL}hello_timeout_ms = {ms}\n");
            assert!(matches!(
                RouterConfig::parse(&text),
                Err(ConfigError::Invalid(_))
            ));
        }
        for line in [
            "hold_timeout_ms = 0",
            "hold_timeout_ms = 150001",
            r#"router_id = """#,
        ] {
            let text = format!("{MINIMAL}{line}\n");
            assert!(
                matches!(RouterConfig::parse(&text), Err(ConfigError::Invalid(_))),
                "{line}"
            );
        }
        // `platformd` refuses the reports of a copy with such an id.
        for id in ["r".repeat(MAX_ROUTER_ID + 1), r"a\tb".to_owned()] {
            let text = format!("{MINIMAL}router_id = \"{id}\"\n");
            assert!(
                matches!(RouterConfig::parse(&text), Err(ConfigError::Invalid(_))),
                "{id}"
            );
        }
        let longest = format!("{MINIMAL}router_id = \"{}\"\n", "r".repeat(MAX_ROUTER_ID));
        assert!(RouterConfig::parse(&longest).is_ok());
        assert!(matches!(
            RouterConfig::parse("[other]\n"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn load_reads_a_file() {
        let dir = crate::tests::test_dir("config");
        let path = dir.join("router.toml");
        std::fs::write(&path, MINIMAL).unwrap();
        assert_eq!(
            RouterConfig::load(&path).unwrap(),
            RouterConfig::parse(MINIMAL).unwrap()
        );
        std::fs::remove_file(&path).unwrap();
        let err = RouterConfig::load(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Read { .. }), "{err}");
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn the_configured_hold_reaches_the_waker() {
        let text = format!("{MINIMAL}router_id = \"r\"\nhold_timeout_ms = 7\n");
        let waker = RouterConfig::parse(&text).unwrap().conn().wake.unwrap();
        assert_eq!(waker.hold_timeout, Duration::from_millis(7));
        assert!(waker.wakes_on_connect());
    }
}
