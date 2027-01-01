// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program's configuration: a TOML file with one table, which says what this process is. Unknown keys are refused,
//! so a misspelt key is an error at start, never a default taken in silence.
//!
//! `[dataplane]` is the notebook relay:
//!
//! ```toml
//! [dataplane]
//! listen = "127.0.0.1:9460"                       # plain TCP, behind the TLS terminator
//! ops_listen = "127.0.0.1:9461"                   # /livez, /readyz, /metrics
//! platformd_socket = "/run/krishiv/internal.sock" # where the ticket keys are loaded from
//! console_origin = "https://console.example.com"  # the only origin whose pages may save
//! max_connections = 1024                          # further clients wait
//! header_timeout_ms = 10000                       # a request's head, and an idle connection
//! request_deadline_ms = 120000                    # a request, its whole upload included
//! answer_timeout_ms = 120000                      # until the client has taken the answer
//! stop_timeout_ms = 25000                         # what is running at a stop
//! ```
//!
//! `[external]` is the role that reaches customers' databases. It is a process of its own, with a user id of its own, so a
//! file with both tables is refused:
//!
//! ```toml
//! [external]
//! ops_listen = "127.0.0.1:9462"                   # /livez, /readyz, /metrics: its only listener
//! platformd_socket = "/run/krishiv/internal.sock" # where the tasks come from
//! egress_deny = []                                # ranges it never connects to, like "10.20.0.0/16"
//! allow_host = false                              # true: also to this machine's addresses and its gateways
//! max_tests = 4                                   # at once; further ones wait
//! stop_timeout_ms = 25000                         # what is running at a stop
//! ```
//!
//! Every listener speaks plain HTTP, so its address must be a loopback one (`127.0.0.0/8`, `::1`): any other is
//! refused at start, a wildcard address too.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::HeaderValue;
use krishiv_platform_outbound::Cidr;
use serde::{Deserialize, Deserializer};

/// Why the configuration is not used: the program does not start.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file cannot be read.
    #[error("dataplane config {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not valid TOML of the keys below, or names an unknown key.
    #[error("dataplane config: {0}")]
    Parse(#[from] toml::de::Error),
    /// A value is out of its range.
    #[error("dataplane config: {0}")]
    Invalid(&'static str),
    /// A listener's address is not a loopback one: a ticket or a notebook would cross a network in clear text.
    #[error(
        "dataplane config: {key}: `{address}` is not a loopback address (127.0.0.0/8, ::1), and this listener speaks \
         plain HTTP"
    )]
    NotLoopback {
        /// The key.
        key: &'static str,
        /// Its value.
        address: SocketAddr,
    },
    /// A listener's address is an IPv4 address written as an IPv6 one.
    #[error(
        "dataplane config: {key}: `{address}` is an IPv4-mapped address; give the IPv4 address itself"
    )]
    MappedAddress {
        /// The key.
        key: &'static str,
        /// Its value.
        address: SocketAddr,
    },
}

/// Refuses a listener's address that is not loopback, as `platformd` does for its plain listeners.
fn check_loopback(key: &'static str, address: SocketAddr) -> Result<(), ConfigError> {
    match address.ip() {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => {
            Err(ConfigError::MappedAddress { key, address })
        }
        ip if ip.is_loopback() => Ok(()),
        _ => Err(ConfigError::NotLoopback { key, address }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    dataplane: Option<DataplaneConfig>,
    external: Option<ExternalConfig>,
}

/// What a config file makes of this process: one of the two, never both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Config {
    /// The notebook relay.
    Dataplane(DataplaneConfig),
    /// The role that reaches customers' databases.
    External(ExternalConfig),
}

impl Config {
    /// Parses the text of a config file.
    ///
    /// # Errors
    /// Not TOML, not exactly one of the two tables, an unknown or missing key, a listener that is not on loopback, a
    /// number out of its range, or a console origin that no browser sends.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let file = toml::from_str::<File>(text)?;
        match (file.dataplane, file.external) {
            (Some(config), None) => config.checked().map(Self::Dataplane),
            (None, Some(config)) => config.checked().map(Self::External),
            _ => Err(ConfigError::Invalid(
                "the file has either a [dataplane] or an [external] table, and not both",
            )),
        }
    }

    /// Reads and parses a config file.
    ///
    /// # Errors
    /// As [`Config::parse`], or the file cannot be read.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text)
    }
}

/// The `[external]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalConfig {
    /// Where `/livez`, `/readyz` and `/metrics` are served: a loopback address.
    pub ops_listen: SocketAddr,
    /// `platformd`'s program-internal Unix socket.
    pub platformd_socket: PathBuf,
    /// Ranges that no connection is made to, on top of the fixed ones and of the addresses `platformd` names.
    #[serde(default, deserialize_with = "ranges")]
    pub egress_deny: Vec<Cidr>,
    /// Whether a database may be at an address of this machine or at a gateway of its routes (default no). It lifts
    /// no other rule.
    #[serde(default)]
    pub allow_host: bool,
    /// The tests that run at once (default 4).
    #[serde(default = "max_tests")]
    pub max_tests: usize,
    /// How long a stop waits for the tests that are running, in milliseconds (default 25000).
    #[serde(default = "stop_timeout")]
    pub stop_timeout_ms: u64,
}

fn ranges<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<Cidr>, D::Error> {
    Vec::<String>::deserialize(from)?
        .iter()
        .map(|text| text.parse().map_err(serde::de::Error::custom))
        .collect()
}

const fn max_tests() -> usize {
    4
}

/// The most tests at once that may be configured.
const MAX_TESTS: usize = 64;

impl ExternalConfig {
    fn checked(self) -> Result<Self, ConfigError> {
        check_loopback("ops_listen", self.ops_listen)?;
        if !(1..=MAX_TESTS).contains(&self.max_tests) {
            return Err(ConfigError::Invalid("max_tests is 1 to 64"));
        }
        if !(1..=MAX_SHORT_MS).contains(&self.stop_timeout_ms) {
            return Err(ConfigError::Invalid("stop_timeout_ms is 1 to 60000"));
        }
        Ok(self)
    }

    pub(crate) const fn stop_timeout(&self) -> Duration {
        Duration::from_millis(self.stop_timeout_ms)
    }
}

/// The `[dataplane]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataplaneConfig {
    /// Where the TLS terminator connects: a loopback address.
    pub listen: SocketAddr,
    /// Where `/livez`, `/readyz` and `/metrics` are served: a loopback address.
    pub ops_listen: SocketAddr,
    /// `platformd`'s program-internal Unix socket.
    pub platformd_socket: PathBuf,
    /// The console's origin, as a browser writes it.
    pub console_origin: String,
    /// The connections open at once (default 1024). Further ones wait in the listener's queue.
    #[serde(default = "max_connections")]
    pub max_connections: usize,
    /// The bound on a request's head, and on the time between two requests of a connection, in milliseconds (default
    /// 10000).
    #[serde(default = "header_timeout")]
    pub header_timeout_ms: u64,
    /// The bound on a request until its answer starts, its whole upload included, in milliseconds. The default of
    /// 120000 lets the largest notebook (64 MiB) arrive at 4.5 Mbit/s. An upload holds memory until it ends, so a
    /// longer time lets slow uploads keep others waiting for longer.
    #[serde(default = "two_minutes")]
    pub request_deadline_ms: u64,
    /// The bound on sending an answer, in milliseconds (default 120000).
    #[serde(default = "two_minutes")]
    pub answer_timeout_ms: u64,
    /// How long a stop waits for the requests that are running, in milliseconds (default 25000).
    #[serde(default = "stop_timeout")]
    pub stop_timeout_ms: u64,
}

const fn max_connections() -> usize {
    1_024
}

const fn header_timeout() -> u64 {
    10_000
}

const fn two_minutes() -> u64 {
    120_000
}

const fn stop_timeout() -> u64 {
    25_000
}

/// The most connections that may be configured.
const MAX_CONNECTIONS: usize = 65_536;

/// The longest header and stop timeouts: a minute.
const MAX_SHORT_MS: u64 = 60_000;

/// The longest request deadline and answer timeout: ten minutes.
const MAX_LONG_MS: u64 = 600_000;

impl DataplaneConfig {
    fn checked(self) -> Result<Self, ConfigError> {
        check_loopback("listen", self.listen)?;
        check_loopback("ops_listen", self.ops_listen)?;
        if !(1..=MAX_CONNECTIONS).contains(&self.max_connections) {
            return Err(ConfigError::Invalid("max_connections is 1 to 65536"));
        }
        for ms in [self.header_timeout_ms, self.stop_timeout_ms] {
            if !(1..=MAX_SHORT_MS).contains(&ms) {
                return Err(ConfigError::Invalid(
                    "header_timeout_ms and stop_timeout_ms are 1 to 60000",
                ));
            }
        }
        for ms in [self.request_deadline_ms, self.answer_timeout_ms] {
            if !(1..=MAX_LONG_MS).contains(&ms) {
                return Err(ConfigError::Invalid(
                    "request_deadline_ms and answer_timeout_ms are 1 to 600000",
                ));
            }
        }
        self.origin()?;
        Ok(self)
    }

    /// The console's origin as a header value. It is compared byte by byte with what a browser sends, so a form that no
    /// browser sends is refused here and not found out by every save failing.
    pub(crate) fn origin(&self) -> Result<HeaderValue, ConfigError> {
        const WRONG: ConfigError = ConfigError::Invalid(
            "console_origin is like https://console.example.com: lower case, no path, no default port",
        );
        let (host, default_port) = if let Some(host) = self.console_origin.strip_prefix("https://")
        {
            (host, ":443")
        } else if let Some(host) = self.console_origin.strip_prefix("http://") {
            (host, ":80")
        } else {
            return Err(WRONG);
        };
        let fits = host.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        });
        if host.is_empty() || host.starts_with(':') || host.ends_with(default_port) || !fits {
            return Err(WRONG);
        }
        HeaderValue::from_str(&self.console_origin).map_err(|_| WRONG)
    }

    pub(crate) const fn header_timeout(&self) -> Duration {
        Duration::from_millis(self.header_timeout_ms)
    }

    pub(crate) const fn request_deadline(&self) -> Duration {
        Duration::from_millis(self.request_deadline_ms)
    }

    pub(crate) const fn answer_timeout(&self) -> Duration {
        Duration::from_millis(self.answer_timeout_ms)
    }

    pub(crate) const fn stop_timeout(&self) -> Duration {
        Duration::from_millis(self.stop_timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    const LEAST: &str = "[dataplane]\nlisten = \"127.0.0.1:1\"\nops_listen = \"127.0.0.1:2\"\n\
        platformd_socket = \"/s\"\nconsole_origin = \"https://c.example.com\"\n";

    const EXTERNAL: &str = "[external]\nops_listen = \"127.0.0.1:2\"\nplatformd_socket = \"/s\"\n";

    fn relay(text: &str) -> Result<DataplaneConfig, ConfigError> {
        match Config::parse(text)? {
            Config::Dataplane(config) => Ok(config),
            Config::External(_) => Err(ConfigError::Invalid("the other role")),
        }
    }

    fn external(text: &str) -> Result<ExternalConfig, ConfigError> {
        match Config::parse(text)? {
            Config::External(config) => Ok(config),
            Config::Dataplane(_) => Err(ConfigError::Invalid("the other role")),
        }
    }

    /// The documented example of a table.
    fn example(table: &str) -> String {
        include_str!("config.rs")
            .lines()
            .skip_while(|l| *l != format!("//! [{table}]"))
            .take_while(|l| *l != "//! ```")
            .map(|l| format!("{}\n", l.trim_start_matches("//! ")))
            .collect()
    }

    #[test]
    fn a_file_makes_one_role() {
        assert!(relay(LEAST).is_ok());
        assert!(external(EXTERNAL).is_ok());
        for text in ["".to_owned(), format!("{LEAST}{EXTERNAL}")] {
            let e = Config::parse(&text).expect_err("not one table");
            assert!(e.to_string().contains("either"), "{e}");
        }
    }

    #[test]
    fn the_documented_external_example_is_the_defaults() {
        let documented = external(&example("external")).expect("the example");
        let least = external(EXTERNAL).expect("the least");
        let same = ExternalConfig {
            ops_listen: documented.ops_listen,
            platformd_socket: documented.platformd_socket.clone(),
            ..least
        };
        assert_eq!(documented, same);
        assert!(!same.allow_host, "this machine is refused unless asked for");
    }

    #[test]
    fn the_external_table_refuses_what_it_cannot_use() {
        for line in [
            "listen = \"127.0.0.1:1\"",
            "allow_loopback = true",
            "egress_deny = [\"10.0.0.1\"]",
            "egress_deny = [\"10.0.0.0/33\"]",
            "max_tests = 0",
            "max_tests = 65",
            "stop_timeout_ms = 0",
            "stop_timeout_ms = 60001",
        ] {
            assert!(external(&format!("{EXTERNAL}{line}\n")).is_err(), "{line}");
        }
        let open = EXTERNAL.replace("127.0.0.1:2", "0.0.0.0:2");
        assert!(matches!(
            external(&open),
            Err(ConfigError::NotLoopback { .. })
        ));
        let denies = external(&format!(
            "{EXTERNAL}egress_deny = [\"10.20.0.0/16\", \"fd00::/8\"]\n"
        ))
        .expect("ranges");
        assert_eq!(denies.egress_deny.len(), 2);
    }

    #[test]
    fn the_documented_example_is_the_defaults() {
        let documented = relay(&example("dataplane")).expect("the example");
        let least = relay(LEAST).expect("the least");
        let same = DataplaneConfig {
            listen: documented.listen,
            ops_listen: documented.ops_listen,
            platformd_socket: documented.platformd_socket.clone(),
            console_origin: documented.console_origin.clone(),
            ..least
        };
        assert_eq!(documented, same);
    }

    #[test]
    fn unknown_keys_and_values_out_of_range_are_refused() {
        for line in [
            "max_connection = 5",
            "max_connections = 0",
            "max_connections = 65537",
            "header_timeout_ms = 0",
            "header_timeout_ms = 60001",
            "request_deadline_ms = 0",
            "request_deadline_ms = 600001",
            "answer_timeout_ms = 0",
            "stop_timeout_ms = 60001",
        ] {
            assert!(relay(&format!("{LEAST}{line}\n")).is_err(), "{line}");
        }
    }

    #[test]
    fn a_plain_listener_is_on_loopback_only() {
        for (key, least) in [("listen", "127.0.0.1:1"), ("ops_listen", "127.0.0.1:2")] {
            let with = |address: &str| relay(&LEAST.replace(least, address));
            for address in ["127.0.0.1:0", "127.8.9.10:9460", "[::1]:9460"] {
                assert!(with(address).is_ok(), "{key} {address}");
            }
            for address in [
                "0.0.0.0:9460",
                "[::]:9460",
                "10.0.0.5:9460",
                "[fd00::5]:9460",
            ] {
                let e = with(address).expect_err(address);
                assert!(
                    matches!(&e, ConfigError::NotLoopback { key: k, .. } if *k == key),
                    "{key} {address}: {e}"
                );
                assert!(e.to_string().contains(address), "{e}");
            }
            for address in ["[::ffff:127.0.0.1]:9460", "[::ffff:10.0.0.5]:9460"] {
                let e = with(address).expect_err(address);
                assert!(
                    matches!(&e, ConfigError::MappedAddress { key: k, .. } if *k == key),
                    "{key} {address}: {e}"
                );
            }
        }
    }

    #[test]
    fn the_origin_is_what_a_browser_sends() {
        let with = |origin: &str| relay(&LEAST.replace("https://c.example.com", origin)).is_ok();
        for origin in [
            "https://c.example.com:8443",
            "http://localhost:3000",
            "http://[::1]:3000",
        ] {
            assert!(with(origin), "{origin}");
        }
        for origin in [
            "",
            "*",
            "null",
            "c.example.com",
            "https://",
            "https://:8443",
            "https://C.example.com",
            "https://c.example.com/",
            "https://c.example.com:443",
            "http://c.example.com:80",
            "https://a@c.example.com",
        ] {
            assert!(!with(origin), "{origin}");
        }
    }

    /// The file that the installer writes is one that this program starts with, and it refuses this machine.
    #[test]
    fn the_installers_file_is_a_configuration() {
        const INSTALLER: &str = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/install/install.sh"
        ));
        let (_, rest) = INSTALLER
            .split_once("<<'KRISHIV_EXTERNAL_TOML_EOF'\n")
            .expect("the installer writes external.toml");
        let (file, _) = rest
            .split_once("\nKRISHIV_EXTERNAL_TOML_EOF\n")
            .expect("the end of external.toml");
        let config = external(file).expect("a configuration");
        assert_eq!(
            config.platformd_socket,
            Path::new("/run/krishiv/programs/platformd.sock")
        );
        assert!(config.egress_deny.is_empty());
        assert!(!config.allow_host);
    }

    #[test]
    fn a_missing_file_is_named() {
        let e = Config::load(Path::new("/nonexistent/dataplane.toml")).expect_err("none");
        assert!(e.to_string().contains("/nonexistent/dataplane.toml"), "{e}");
    }
}
