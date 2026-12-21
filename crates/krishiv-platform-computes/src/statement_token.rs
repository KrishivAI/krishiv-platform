// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Shapes of the statement path on the compute: the page's statement token and the workspace's list of origins
//! a compute answers cross-origin. Nothing serves them yet: the route `POST /computes/{compute}/statement-tokens`,
//! the signer's mint and the step of the compute pass that sends the list to a member come with the engine's
//! statement surface. Until then every compute's `statements` capability is unavailable, and the console keeps
//! `platformd`'s statement routes.
//!
//! **The token.** A browser page holds it in memory for one compute and sends it to that compute's statement
//! routes. Its audience is the compute's own, [`compute_audience`], never the workspace's: one workspace runs
//! computes of several engine versions, and an engine that ignored a compute claim would take a token minted for
//! another compute. An engine that does not know this audience refuses the token everywhere. The token lives
//! [`TOKEN_LIFETIME`], is not renewable (the page mints again) and cannot be revoked before its end; each mint is
//! recorded as [`AUDIT_ISSUE`].
//!
//! **Who may mint**, [`may_mint`]: a console session and a `write` token; a `read` or `run` token is refused with
//! `KRISHIV_TOKEN_SCOPE` until the engine opens read-only sessions; a statement or kernel token never mints.
//!
//! **The order of the route's checks**, so that no answer tells more than what came before it: the credential's
//! kind and scope (`403`); an id not in a compute id's form (`404`, nothing counted); the rate limits (`429`);
//! a token limited to other workspaces (`404`); the body (`400`); visibility with `RUN` (`404`, the same for
//! both); the members' capability (`409` [`STATEMENTS_UNAVAILABLE`]).

use std::collections::BTreeSet;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use krishiv_platform_api::CapScope;

use krishiv_platform_types::{ComputeId, WorkspaceId};
use serde::Serialize;
use utoipa::ToSchema;

/// The class of the `409` a mint gets while a member that takes sessions does not enforce the compute audience
/// or has no statement surface.
pub const STATEMENTS_UNAVAILABLE: &str = "KRISHIV_STATEMENTS_UNAVAILABLE";
/// The audit action of each mint (actor, workspace, compute, `jti`, `expires_at`, credential kind).
pub const AUDIT_ISSUE: &str = "statement_token.issue";
/// How long a statement token is good for. The page mints again about 2 minutes before the end.
pub const TOKEN_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// Mints a minute for one principal and one compute (several tabs, reloads); counted by the id as asked,
/// whether or not such a compute exists.
pub const MINTS_PER_COMPUTE_MINUTE: u32 = 10;
/// Mints a minute for one principal over every compute (a page that opens many computes at once).
pub const MINTS_PER_PRINCIPAL_MINUTE: u32 = 120;
/// At most this many entries in a workspace's `statements.allowed_origins`.
pub const MAX_ALLOWED_ORIGINS: usize = 20;

/// The audience of a statement token for `compute` of `workspace`: `krishiv:cmp:<workspace>/<compute>`.
#[must_use]
pub fn compute_audience(workspace: WorkspaceId, compute: ComputeId) -> String {
    format!("krishiv:cmp:{workspace}/{compute}")
}

/// Whether `audience` is the statement audience of `compute` of `workspace`: compared whole, never by prefix.
#[must_use]
pub fn is_compute_audience(audience: &str, workspace: WorkspaceId, compute: ComputeId) -> bool {
    audience == compute_audience(workspace, compute)
}

/// The answer of a mint. Its `Debug` redacts the token.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatementToken {
    /// The signed token, for `Authorization: Bearer` on the compute's statement routes. Held in memory only.
    pub token: String,
    /// When it ends (RFC 3339).
    pub expires_at: String,
    /// The compute (`cmp_...`).
    pub compute: String,
    /// Where the statement routes answer: the compute's `endpoints.statements`.
    pub endpoint: String,
}

impl fmt::Debug for StatementToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatementToken")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("compute", &self.compute)
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

/// Why a mint's body is refused (`400 invalid_request`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the body of a statement token request is absent or {{}}")]
pub struct BodyRefused;

/// Reads a mint's body: absent, empty or `{}`. Anything else is refused, never ignored, until the
/// statement-bound token defines its fields.
///
/// # Errors
///
/// [`BodyRefused`] for any other body.
pub fn read_body(body: &[u8]) -> Result<(), BodyRefused> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(fields)) if fields.is_empty() => Ok(()),
        _ => Err(BodyRefused),
    }
}

/// The caller's credential, as the mint reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    /// The console's cookie (`kses_`).
    ConsoleSession,
    /// A CLI token (`kcli_`).
    Cli(CapScope),
    /// A personal token (`kpat_`).
    Personal(CapScope),
    /// A service principal's token (`ksat_`); the principal still needs `RUN`.
    Service(CapScope),
    /// A statement token: it never mints another.
    Statement,
    /// A notebook kernel's token.
    Kernel,
}

/// Whether `credential` may mint a statement token. The minted token carries no scope cap in every case
/// allowed today; a capped token is refused until the engine opens read-only sessions.
#[must_use]
pub fn may_mint(credential: Credential) -> bool {
    match credential {
        Credential::ConsoleSession => true,
        Credential::Cli(scope) | Credential::Personal(scope) | Credential::Service(scope) => {
            scope == CapScope::Write
        }
        Credential::Statement | Credential::Kernel => false,
    }
}

/// A workspace's `statements.allowed_origins`: the web origins, besides the console's own, whose pages a compute
/// answers cross-origin on its statement routes. Changed by workspace admins (`MANAGE`), audited as
/// `workspace.setting.update` with the old and the new list. The console's origin is always answered and never
/// stored.
///
/// The engine never sends `Access-Control-Allow-Credentials: true`. It answers a preflight on a statement route
/// from a listed origin without a token (a browser sends none on a preflight), and the answer itself only to a
/// request with an `Authorization` header, whatever the token's state, so that a page reads the `401` of an
/// ended token and mints again. Any other origin, and any preflight on a Spark Connect, Flight SQL or admin path,
/// gets no cross-origin headers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AllowedOrigins(BTreeSet<String>);

/// Why a list of origins is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OriginRefused {
    /// More than [`MAX_ALLOWED_ORIGINS`] entries.
    #[error("at most {MAX_ALLOWED_ORIGINS} origins")]
    TooMany,
    /// Not exactly `scheme://host[:port]` in lower case: a path, a wildcard, `null`, credentials, a query.
    #[error("entry {0} is not an origin of the form scheme://host[:port]")]
    NotAnOrigin(usize),
    /// `http` for a host that is not the loopback, or another scheme.
    #[error("entry {0} is not https (http only for localhost, 127.0.0.1 and [::1])")]
    NotHttps(usize),
    /// The scheme's default port written out: a browser never sends it, so the entry would never match.
    #[error("entry {0} names its scheme's default port")]
    DefaultPort(usize),
    /// The same origin twice.
    #[error("entry {0} repeats an earlier one")]
    Repeated(usize),
}

impl AllowedOrigins {
    /// Reads a list as an admin writes it.
    ///
    /// # Errors
    ///
    /// [`OriginRefused`] for the first entry that breaks a rule, or for too many.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self, OriginRefused> {
        if entries.len() > MAX_ALLOWED_ORIGINS {
            return Err(OriginRefused::TooMany);
        }
        let mut set = BTreeSet::new();
        for (i, entry) in entries.iter().enumerate() {
            let entry = entry.as_ref();
            check_origin(entry, i)?;
            if !set.insert(entry.to_owned()) {
                return Err(OriginRefused::Repeated(i));
            }
        }
        Ok(Self(set))
    }

    /// Whether a compute answers a page of `origin` cross-origin, given the console's own origin.
    #[must_use]
    pub fn answers(&self, console: &str, origin: &str) -> bool {
        origin == console || self.0.contains(origin)
    }

    /// The stored entries, sorted.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
}

fn check_origin(entry: &str, i: usize) -> Result<(), OriginRefused> {
    let not = OriginRefused::NotAnOrigin(i);
    let (scheme, rest) = entry.split_once("://").ok_or(not.clone())?;
    let (host, port) = split_port(rest).ok_or(not.clone())?;
    let ipv6 = host.starts_with('[');
    if !(if ipv6 {
        ipv6_host(host)
    } else {
        dns_host(host)
    }) {
        return Err(not);
    }
    let default = match scheme {
        "https" => 443,
        "http" if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => 80,
        "http" => return Err(OriginRefused::NotHttps(i)),
        s if !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()) => {
            return Err(OriginRefused::NotHttps(i));
        }
        _ => return Err(not),
    };
    match port {
        Some(p) if p == default => Err(OriginRefused::DefaultPort(i)),
        _ => Ok(()),
    }
}

/// `host[:port]` with a port of 1 to 65535 written without a leading zero; `None` when malformed.
fn split_port(rest: &str) -> Option<(&str, Option<u16>)> {
    let colon = match rest.rfind(':') {
        Some(at) if !rest[at..].contains(']') => Some(at),
        _ => None,
    };
    let Some(at) = colon else {
        return Some((rest, None));
    };
    let digits = &rest[at + 1..];
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&rest[..at], Some(digits.parse().ok()?)))
}

/// Lower-case DNS labels of letters, digits and inner hyphens. A host of digits and dots only is an IPv4 address
/// and must be one in its canonical text (`999.1.1.1` and `01.2.3.4` are refused).
fn dns_host(host: &str) -> bool {
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.to_string() == host);
    }
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// `[` an IPv6 address in its canonical text (RFC 5952: lower case, zeros compressed) `]`.
fn ipv6_host(host: &str) -> bool {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .is_some_and(|inner| {
            inner
                .parse::<Ipv6Addr>()
                .is_ok_and(|ip| ip.to_string() == inner)
        })
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::PlatformId as _;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn the_audience_is_the_computes_own_and_compared_whole() {
        let (ws, cmp) = (
            WorkspaceId::from_uuid(Uuid::now_v7()),
            ComputeId::from_uuid(Uuid::now_v7()),
        );
        let aud = compute_audience(ws, cmp);
        assert_eq!(aud, format!("krishiv:cmp:{ws}/{cmp}"));
        assert!(is_compute_audience(&aud, ws, cmp));
        assert!(!is_compute_audience(
            &aud,
            ws,
            ComputeId::from_uuid(Uuid::now_v7())
        ));
        assert!(!is_compute_audience(&format!("{aud}/x"), ws, cmp));
        assert!(!is_compute_audience(&format!("krishiv:ws:{ws}"), ws, cmp));
    }

    #[test]
    fn a_body_is_absent_or_empty() {
        for ok in ["", "  \n", "{}", " { } "] {
            assert_eq!(read_body(ok.as_bytes()), Ok(()), "{ok:?}");
        }
        for bad in [
            r#"{"statement": "x"}"#,
            "[]",
            "null",
            // An unclosed opening brace, escaped so the source's braces stay balanced for the store's call-site scan.
            "\u{7b}",
            r#"{"space": null}"#,
        ] {
            assert_eq!(read_body(bad.as_bytes()), Err(BodyRefused), "{bad:?}");
        }
    }

    #[test]
    fn the_token_is_redacted_in_debug() {
        let token = StatementToken {
            token: "secret-jwt".into(),
            expires_at: "2026-12-21T10:00:00Z".into(),
            compute: "cmp_x".into(),
            endpoint: "c-http.example".into(),
        };
        let shown = format!("{token:?}");
        assert!(!shown.contains("secret-jwt"), "{shown}");
        assert!(
            shown.contains("<redacted>") && shown.contains("cmp_x"),
            "{shown}"
        );
    }

    #[test]
    fn only_a_session_or_a_write_token_mints() {
        assert!(may_mint(Credential::ConsoleSession));
        for make in [Credential::Cli, Credential::Personal, Credential::Service] {
            assert!(may_mint(make(CapScope::Write)));
            assert!(!may_mint(make(CapScope::Read)));
            assert!(!may_mint(make(CapScope::Run)));
        }
        assert!(!may_mint(Credential::Statement));
        assert!(!may_mint(Credential::Kernel));
    }

    #[test]
    fn origins_are_exact_https_origins() -> Result<(), OriginRefused> {
        let list = AllowedOrigins::parse(&[
            "https://app.example.com",
            "https://app.example.com:8443",
            "http://localhost:5173",
            "http://127.0.0.1",
            "http://[::1]:3000",
            "https://[2001:db8::1]",
            "https://10.0.0.1:8443",
        ])?;
        assert_eq!(list.iter().count(), 7);
        let console = "https://console.example.com";
        assert!(list.answers(console, console));
        assert!(list.answers(console, "https://app.example.com:8443"));
        assert!(!list.answers(console, "https://app.example.com:8444"));
        assert!(!list.answers(console, "https://evil.example.com"));
        Ok(())
    }

    #[test]
    fn origins_break_each_rule() {
        let refused = |e: &str| AllowedOrigins::parse(&[e]).err();
        for bad in [
            "https://app.example.com/",
            "https://app.example.com/path",
            "https://*.example.com",
            "*",
            "null",
            "https://user@app.example.com",
            "https://app.example.com?x=1",
            "https://App.Example.com",
            "https://",
            "https://app.example.com:",
            "https://app.example.com:0",
            "https://app.example.com:08443",
            "https://app.example.com:70000",
            "https://-app.example.com",
            "https://app..example.com",
            "app.example.com",
            "HTTPS://app.example.com",
            "https://[::g]",
            "https://[:::]",
            "https://[0:0:0:0:0:0:0:1]",
            "http://[0:0:0:0:0:0:0:1]:3000",
            "https://[2001:DB8::1]",
            "https://[2001:db8:0::1]",
            "https://999.1.1.1",
            "https://01.2.3.4",
            "https://1.2.3",
        ] {
            assert_eq!(refused(bad), Some(OriginRefused::NotAnOrigin(0)), "{bad:?}");
        }
        for bad in ["http://app.example.com", "ftp://app.example.com"] {
            assert_eq!(refused(bad), Some(OriginRefused::NotHttps(0)), "{bad:?}");
        }
        for bad in ["https://app.example.com:443", "http://localhost:80"] {
            assert_eq!(refused(bad), Some(OriginRefused::DefaultPort(0)), "{bad:?}");
        }
        assert_eq!(
            AllowedOrigins::parse(&["https://a.example", "https://a.example"]),
            Err(OriginRefused::Repeated(1))
        );
        let many: Vec<String> = (0..=MAX_ALLOWED_ORIGINS)
            .map(|i| format!("https://a{i}.example"))
            .collect();
        assert_eq!(AllowedOrigins::parse(&many), Err(OriginRefused::TooMany));
        assert!(AllowedOrigins::parse(&many[..MAX_ALLOWED_ORIGINS]).is_ok());
    }
}
