// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd status --json [--form compose|binary] [--host-reason public_port_not_loopback]`: I5's JSON line,
//! which the host CLI `krishiv status --json` and the last line of `install.sh` print.
//!
//! `ready` is the ops listener's `/readyz` ([`crate::probe`]) and, on the compose form, the host's own check of the
//! publish lines, which `platformd` cannot see: the host CLI passes what it found as `--host-reason`. `reasons` is
//! there only with `ready: false`. `setup` is `done` once the install's organization row exists
//! ([`setup_done`]); `unknown` when the store cannot be read (the host CLI's own word when `platformd` does not
//! answer at all). No secret, no token, no path inside the container.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use krishiv_platform_store::onboarding::setup_done;
use krishiv_platform_store::{Store, StoreConfig};

use crate::init::{DEFAULT_CONSOLE_URL, InitError};
use crate::probe::{self, ProbeError};
use crate::serve::{
    APP_URL_FILE, HOUSEKEEPING_URL_FILE, POSITION_URL_FILE, ServeError, XORG_URL_FILE, database_url,
};

/// The default workspace's MCP address on the one-machine forms, `None` (`"mcp":null`) while `serve` mounts no MCP
/// router. This release has no MCP-audience token issuer (A5), so an address here would only lead an agent to
/// `401`s it cannot get past; agent sign-in over MCP comes with that issuer (`http://localhost:8470/w/default/mcp`
/// then).
pub const MCP: Option<&str> = None;

/// I5's `telemetry` (R3, E5: the onboarding path starts with telemetry `off`). This release has no telemetry
/// sender at all, so `off` is the only mode it can be in; the `local` and `on` modes come with their sender.
pub const TELEMETRY: &str = "off";

/// The one reason the host CLI may add: a publish line that is not a loopback address.
pub const PUBLIC_PORT_NOT_LOOPBACK: &str = "public_port_not_loopback";
/// `/readyz` answered, and not `200`.
pub const NOT_READY: &str = "not_ready";
/// Nothing usable answered at the ops address.
pub const PLATFORMD_UNREACHABLE: &str = "platformd_unreachable";

/// How long reading `setup` may take, connection included.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How the install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// `docker compose`.
    Compose,
    /// The binary.
    Binary,
}

impl Form {
    /// The form's name in the line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compose => "compose",
            Self::Binary => "binary",
        }
    }
}

/// I5's `setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    /// The setup page was not submitted yet.
    Pending,
    /// The organization's row exists.
    Done,
    /// The store could not be read.
    Unknown,
}

impl Setup {
    /// The value in the line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Unknown => "unknown",
        }
    }
}

/// The command line after `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    /// `--form`.
    pub form: Form,
    /// `--host-reason`, each at most once.
    pub host_reasons: Vec<&'static str>,
}

/// Parses the arguments after `status`: `--json` is required; `--form` defaults to `binary`, since the
/// single-binary form's `<dir>/krishiv` is a link to `platformd` and the person (and `install.sh`'s last line)
/// types only `krishiv status --json` (I5), while the compose host CLI always passes `--form compose`;
/// `--host-reason` may repeat but only with [`PUBLIC_PORT_NOT_LOOPBACK`].
///
/// # Errors
/// The usage problem, for standard error.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let (mut json, mut form, mut host_reasons) = (false, None, Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--form" => {
                form = Some(match rest.next().map(String::as_str) {
                    Some("compose") => Form::Compose,
                    Some("binary") => Form::Binary,
                    _ => return Err("--form takes compose or binary".to_owned()),
                });
            }
            "--host-reason" => match rest.next().map(String::as_str) {
                Some(PUBLIC_PORT_NOT_LOOPBACK) => {
                    if !host_reasons.contains(&PUBLIC_PORT_NOT_LOOPBACK) {
                        host_reasons.push(PUBLIC_PORT_NOT_LOOPBACK);
                    }
                }
                _ => return Err(format!("--host-reason takes {PUBLIC_PORT_NOT_LOOPBACK}")),
            },
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if !json {
        return Err("only --json is offered".to_owned());
    }
    let form = form.unwrap_or(Form::Binary);
    Ok(Args { form, host_reasons })
}

/// I5's line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLine {
    /// `platformd`'s version.
    pub version: &'static str,
    /// The form.
    pub form: Form,
    /// The reasons it is not ready; ready when empty.
    pub reasons: Vec<&'static str>,
    /// The setup state.
    pub setup: Setup,
    /// The address people open in the browser: `KRISHIV_CONSOLE_URL`, or the one-machine forms' address.
    pub console: String,
}

impl StatusLine {
    /// Whether the install is ready.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.reasons.is_empty()
    }

    /// The line, keys in I5's order, without a newline.
    #[must_use]
    pub fn to_json(&self) -> String {
        let text = |s: &str| serde_json::Value::from(s).to_string();
        let mut line = format!(
            "{{\"version\":{},\"form\":{},\"ready\":{}",
            text(self.version),
            text(self.form.as_str()),
            self.ready()
        );
        if !self.ready() {
            let reasons: Vec<String> = self.reasons.iter().map(|r| text(r)).collect();
            let _ = write!(line, ",\"reasons\":[{}]", reasons.join(","));
        }
        let _ = write!(
            line,
            ",\"setup\":{},\"console\":{},\"mcp\":{},\"telemetry\":{}}}",
            text(self.setup.as_str()),
            text(&self.console),
            MCP.map_or_else(|| "null".to_owned(), text),
            text(TELEMETRY)
        );
        line
    }
}

/// The readiness reasons of an answer of [`probe::ready`].
#[must_use]
pub fn ready_reasons(answer: &Result<bool, ProbeError>) -> Vec<&'static str> {
    match answer {
        Ok(true) => Vec::new(),
        Ok(false) => vec![NOT_READY],
        Err(_) => vec![PLATFORMD_UNREACHABLE],
    }
}

/// `setup` from the store, within [`SETUP_TIMEOUT`]; [`Setup::Unknown`] when it cannot be read. The cause goes to
/// `note` (standard error in `main`).
pub async fn setup(store: Result<Store, ServeError>, note: impl Fn(&str)) -> Setup {
    let store = match store {
        Ok(store) => store,
        Err(e) => {
            note(&e.to_string());
            return Setup::Unknown;
        }
    };
    match tokio::time::timeout(SETUP_TIMEOUT, setup_done(&store)).await {
        Ok(Ok(true)) => Setup::Done,
        Ok(Ok(false)) => Setup::Pending,
        Ok(Err(e)) => {
            note(&format!("the store: {e}"));
            Setup::Unknown
        }
        Err(_) => {
            note(&format!(
                "the store: no answer within {} s",
                SETUP_TIMEOUT.as_secs()
            ));
            Setup::Unknown
        }
    }
}

/// A store of one connection per role, for one read, from the same files `serve` reads.
///
/// # Errors
/// [`ServeError::Config`] naming the variable that is missing or malformed.
pub fn store(var: impl Fn(&str) -> Option<String>) -> Result<Store, ServeError> {
    Ok(Store::connect_lazy(&StoreConfig {
        app: database_url(&var, APP_URL_FILE)?,
        cross_org: database_url(&var, XORG_URL_FILE)?,
        position: database_url(&var, POSITION_URL_FILE)?,
        housekeeping: database_url(&var, HOUSEKEEPING_URL_FILE)?,
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: SETUP_TIMEOUT,
    }))
}

/// The whole line: `/readyz` at `ops` (or why there is no address), the host's reasons, `setup`, then `console`
/// ([`crate::config::console_url`]). A console address `serve` would refuse to start with goes to `note`, and the
/// line keeps the default, since its readers need an address there.
pub async fn line(
    args: &Args,
    ops: Result<SocketAddr, ProbeError>,
    store: Result<Store, ServeError>,
    console: Result<String, InitError>,
    note: impl Fn(&str),
) -> StatusLine {
    let console = console.unwrap_or_else(|e| {
        note(&e.to_string());
        DEFAULT_CONSOLE_URL.to_owned()
    });
    let answer = match ops {
        Ok(addr) => probe::ready(addr, probe::PROBE_TIMEOUT).await,
        Err(e) => Err(e),
    };
    if let Err(e) = &answer {
        note(&e.to_string());
    }
    let mut reasons = ready_reasons(&answer);
    reasons.extend(args.host_reasons.iter().copied());
    StatusLine {
        version: env!("CARGO_PKG_VERSION"),
        form: args.form,
        reasons,
        setup: setup(store, note).await,
        console,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `MCP` names an address exactly while `serve` mounts a workspace MCP route: the day the router is mounted
    /// and the constant is forgotten (or the reverse), this fails.
    #[test]
    fn the_mcp_address_is_named_exactly_while_serve_mounts_the_mcp() {
        let mounted = crate::serve::public_entries().iter().any(|e| {
            e.path.starts_with("/w/") && (e.path.ends_with("/mcp") || e.path.contains("/mcp/"))
        });
        assert_eq!(
            MCP.is_some(),
            mounted,
            "status::MCP and the mounted MCP routes disagree"
        );
    }

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn the_arguments_are_json_a_form_and_the_one_host_reason() {
        assert_eq!(
            args(&["--json", "--form", "compose"]),
            Ok(Args {
                form: Form::Compose,
                host_reasons: vec![]
            })
        );
        assert_eq!(
            args(&[
                "--form",
                "binary",
                "--json",
                "--host-reason",
                "public_port_not_loopback",
                "--host-reason",
                "public_port_not_loopback"
            ]),
            Ok(Args {
                form: Form::Binary,
                host_reasons: vec![PUBLIC_PORT_NOT_LOOPBACK]
            })
        );
        // The binary form's `krishiv status --json` (I5) carries no `--form`.
        assert_eq!(
            args(&["--json"]),
            Ok(Args {
                form: Form::Binary,
                host_reasons: vec![]
            })
        );
        for bad in [
            &["--form", "compose"][..],
            &[],
            &["--json", "--form"],
            &["--json", "--form", "k8s"],
            &["--json", "--form", "compose", "--host-reason", "x"],
            &["--json", "--form", "compose", "--host-reason"],
            &["--json", "--form", "compose", "--ready"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_line_has_i5s_keys_and_reasons_only_when_not_ready() {
        let mut line = StatusLine {
            version: "0.1.0",
            form: Form::Compose,
            reasons: vec![],
            setup: Setup::Pending,
            console: DEFAULT_CONSOLE_URL.to_owned(),
        };
        assert_eq!(
            line.to_json(),
            r#"{"version":"0.1.0","form":"compose","ready":true,"setup":"pending","console":"http://localhost:8470","mcp":null,"telemetry":"off"}"#
        );
        line.reasons = vec![NOT_READY, PUBLIC_PORT_NOT_LOOPBACK];
        line.setup = Setup::Unknown;
        line.form = Form::Binary;
        line.console = "https://console.example.com".to_owned();
        assert_eq!(
            line.to_json(),
            r#"{"version":"0.1.0","form":"binary","ready":false,"reasons":["not_ready","public_port_not_loopback"],"setup":"unknown","console":"https://console.example.com","mcp":null,"telemetry":"off"}"#
        );
        let parsed: serde_json::Value = serde_json::from_str(&line.to_json()).unwrap_or_default();
        assert_eq!(parsed["ready"], serde_json::json!(false));
    }

    #[test]
    fn readyz_gives_the_reasons() {
        assert!(ready_reasons(&Ok(true)).is_empty());
        assert_eq!(ready_reasons(&Ok(false)), [NOT_READY]);
        assert_eq!(
            ready_reasons(&Err(ProbeError::Config("x".to_owned()))),
            [PLATFORMD_UNREACHABLE]
        );
    }
}
