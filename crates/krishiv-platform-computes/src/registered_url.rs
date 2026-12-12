// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The URLs of a `registered` compute, checked at register and at `PATCH`.
//!
//! `url` is `sc://host[:port]` with the one parameter `use_ssl=true`, which it must carry; `flight_sql_url` is
//! `grpc+tls://host:port`. Anything else is refused naming the part, so no bearer secret (`token=` and the rest)
//! can reach `computes.url`. The stored forms are the normalised ones the migration's checks accept.
//!
//! A host is a DNS name or an address literal; a name `inet_aton` would read as an IPv4 address (`127.1`,
//! `2130706433`, `0x7f000001`) is refused, so the stored host is what the page shows. **Which addresses the health
//! check may reach** (loopback, private ranges, the cloud metadata address) is not decided here: it is an owed
//! spec rule that lands before the real `HealthProbe`.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

/// The error class of a refused registered URL (`400`).
pub const KRISHIV_COMPUTE_URL_INVALID: &str = "KRISHIV_COMPUTE_URL_INVALID";

/// Spark Connect's default port, filled in when `url` has none.
pub const SPARK_CONNECT_DEFAULT_PORT: u16 = 15002;

/// Which registered URL a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlField {
    /// `url` (Spark Connect).
    Url,
    /// `flight_sql_url`.
    FlightSqlUrl,
}

impl UrlField {
    /// The request field's name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::FlightSqlUrl => "flight_sql_url",
        }
    }
}

/// The part of the URL that was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlPart {
    /// The scheme is not the one allowed (`sc://` or `grpc+tls://`).
    Scheme,
    /// The host is empty or not a DNS name, an IPv4 address or a bracketed IPv6 address.
    Host,
    /// The port is not a number in 1..=65535 (or missing where it is required).
    Port,
    /// A path, query, fragment or user part, which neither URL has.
    Path,
    /// A parameter other than `use_ssl=true`; carries the parameter's name only, never its value.
    Parameter(String),
    /// `use_ssl=true` is missing.
    UseSslMissing,
}

/// A refused registered URL: `KRISHIV_COMPUTE_URL_INVALID` naming the field and the part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlInvalid {
    /// The field.
    pub field: UrlField,
    /// The part.
    pub part: UrlPart,
}

impl UrlInvalid {
    /// The error class.
    #[must_use]
    pub fn error_class(&self) -> &'static str {
        KRISHIV_COMPUTE_URL_INVALID
    }
}

impl fmt::Display for UrlInvalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = self.field.as_str();
        match &self.part {
            UrlPart::Scheme => write!(f, "{KRISHIV_COMPUTE_URL_INVALID}: {field}: scheme"),
            UrlPart::Host => write!(f, "{KRISHIV_COMPUTE_URL_INVALID}: {field}: host"),
            UrlPart::Port => write!(f, "{KRISHIV_COMPUTE_URL_INVALID}: {field}: port"),
            UrlPart::Path => write!(f, "{KRISHIV_COMPUTE_URL_INVALID}: {field}: path"),
            UrlPart::Parameter(name) => {
                write!(
                    f,
                    "{KRISHIV_COMPUTE_URL_INVALID}: {field}: parameter {name:?}"
                )
            }
            UrlPart::UseSslMissing => {
                write!(
                    f,
                    "{KRISHIV_COMPUTE_URL_INVALID}: {field}: use_ssl=true missing"
                )
            }
        }
    }
}

impl std::error::Error for UrlInvalid {}

/// Checks a Spark Connect `url` and returns its stored form `sc://host:port/;use_ssl=true`.
///
/// # Errors
/// [`UrlInvalid`] naming the refused part.
pub fn normalise_connect_url(input: &str) -> Result<String, UrlInvalid> {
    let bad = |part| UrlInvalid {
        field: UrlField::Url,
        part,
    };
    let rest = strip_scheme(input, "sc://").ok_or_else(|| bad(UrlPart::Scheme))?;
    // Spark Connect: `sc://host[:port][/;k=v;k=v]`; the slash before the parameters is optional.
    let (authority, params) = match rest.find(['/', ';']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let (host, port) = split_authority(authority, UrlField::Url)?;
    let port = port.unwrap_or(SPARK_CONNECT_DEFAULT_PORT);
    let params = params.strip_prefix('/').unwrap_or(params);
    if params.contains(['/', '?', '#']) {
        return Err(bad(UrlPart::Path));
    }
    let mut use_ssl = false;
    for p in params.split(';').filter(|p| !p.is_empty()) {
        let has_value = p.contains('=');
        let (name, value) = p.split_once('=').unwrap_or((p, ""));
        if name.eq_ignore_ascii_case("use_ssl") && value.eq_ignore_ascii_case("true") && !use_ssl {
            use_ssl = true;
        } else {
            return Err(bad(UrlPart::Parameter(echoable_name(name, has_value))));
        }
    }
    if !use_ssl {
        return Err(bad(UrlPart::UseSslMissing));
    }
    Ok(format!("sc://{host}:{port}/;use_ssl=true"))
}

/// Checks a `flight_sql_url` and returns its stored form `grpc+tls://host:port`.
///
/// # Errors
/// [`UrlInvalid`] naming the refused part.
pub fn normalise_flight_sql_url(input: &str) -> Result<String, UrlInvalid> {
    let bad = |part| UrlInvalid {
        field: UrlField::FlightSqlUrl,
        part,
    };
    let rest = strip_scheme(input, "grpc+tls://").ok_or_else(|| bad(UrlPart::Scheme))?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', ';', '?', '#']) {
        return Err(bad(UrlPart::Path));
    }
    let (host, port) = split_authority(authority, UrlField::FlightSqlUrl)?;
    let port = port.ok_or_else(|| bad(UrlPart::Port))?;
    Ok(format!("grpc+tls://{host}:{port}"))
}

fn strip_scheme<'a>(input: &'a str, scheme: &str) -> Option<&'a str> {
    let head = input.get(..scheme.len())?;
    head.eq_ignore_ascii_case(scheme)
        .then(|| &input[scheme.len()..])
}

/// Splits `host[:port]` and returns the lower-cased host and the port, if any.
fn split_authority(authority: &str, field: UrlField) -> Result<(String, Option<u16>), UrlInvalid> {
    let bad = |part| UrlInvalid { field, part };
    if authority.contains('@') {
        // A user part could carry a secret: refused as a path-like extra, never echoed.
        return Err(bad(UrlPart::Path));
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (v6, after) = inner.split_once(']').ok_or_else(|| bad(UrlPart::Host))?;
        v6.parse::<Ipv6Addr>().map_err(|_| bad(UrlPart::Host))?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or_else(|| bad(UrlPart::Port))?),
        };
        (format!("[{}]", v6.to_ascii_lowercase()), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        // A host a resolver would read as an IPv4 address (`127.1`, `2130706433`, `0x7f000001`, `0177.0.0.1`:
        // `inet_aton`'s forms) must be a plain dotted quad, so the stored host is the address it reaches.
        if host.parse::<Ipv4Addr>().is_err() && (!is_dns_name(host) || looks_numeric(host)) {
            return Err(bad(UrlPart::Host));
        }
        (host.to_ascii_lowercase(), port)
    };
    let port = port
        .map(|p| parse_port(p).ok_or_else(|| bad(UrlPart::Port)))
        .transpose()?;
    Ok((host, port))
}

/// A parameter's name as echoed in the refusal: a short word before an `=`, else `?` (a bare parameter with no
/// `=` could be a secret of letters, so it is never echoed).
fn echoable_name(name: &str, has_value: bool) -> String {
    let word = has_value
        && !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_');
    if word {
        name.to_ascii_lowercase()
    } else {
        "?".to_owned()
    }
}

/// 1..=65535, digits only (no sign, no stray `:`).
fn parse_port(p: &str) -> Option<u16> {
    if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    p.parse::<u16>().ok().filter(|&n| n != 0)
}

/// Whether a DNS-shaped host is one `inet_aton` reads as an address, or could be read as one: every label is
/// decimal or `0x` and hex (`inet_aton`'s parts), or the last label is all digits (no top-level domain is).
/// `0xcafe.example.com` is a name.
fn looks_numeric(host: &str) -> bool {
    let digits = |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit());
    let hex = |l: &str| {
        l.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x"))
            && l.bytes().skip(2).all(|b| b.is_ascii_hexdigit())
    };
    host.rsplit('.').next().is_some_and(digits) || host.split('.').all(|l| digits(l) || hex(l))
}

/// LDH labels of 1 to 63 characters, not starting or ending with `-`, at most 253 characters.
fn is_dns_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::{
        KRISHIV_COMPUTE_URL_INVALID, UrlField, UrlInvalid, UrlPart, normalise_connect_url,
        normalise_flight_sql_url,
    };

    /// The refusal, or (so the next assertion fails and shows it) the accepted form as a parameter.
    fn refused(r: Result<String, UrlInvalid>) -> UrlInvalid {
        match r {
            Err(e) => e,
            Ok(stored) => url_err(UrlPart::Parameter(format!("accepted {stored}"))),
        }
    }

    fn url_err(part: UrlPart) -> UrlInvalid {
        UrlInvalid {
            field: UrlField::Url,
            part,
        }
    }

    fn fs_err(part: UrlPart) -> UrlInvalid {
        UrlInvalid {
            field: UrlField::FlightSqlUrl,
            part,
        }
    }

    #[test]
    fn connect_url_is_normalised_with_the_default_port() {
        assert_eq!(
            normalise_connect_url("sc://Spark.Example.com/;use_ssl=true").as_deref(),
            Ok("sc://spark.example.com:15002/;use_ssl=true")
        );
        assert_eq!(
            normalise_connect_url("SC://10.0.0.5:443;USE_SSL=TRUE").as_deref(),
            Ok("sc://10.0.0.5:443/;use_ssl=true")
        );
        assert_eq!(
            normalise_connect_url("sc://[::1]:15003/;use_ssl=true").as_deref(),
            Ok("sc://[::1]:15003/;use_ssl=true")
        );
    }

    #[test]
    fn connect_url_must_carry_use_ssl_and_nothing_else() {
        assert_eq!(
            normalise_connect_url("sc://h:15002"),
            Err(url_err(UrlPart::UseSslMissing))
        );
        assert_eq!(
            normalise_connect_url("sc://h/;use_ssl=false"),
            Err(url_err(UrlPart::Parameter("use_ssl".into())))
        );
        let e = refused(normalise_connect_url("sc://h/;use_ssl=true;token=s3cr3t"));
        assert_eq!(e, url_err(UrlPart::Parameter("token".into())));
        assert!(!e.to_string().contains("s3cr3t"), "{e}");
        assert_eq!(e.error_class(), KRISHIV_COMPUTE_URL_INVALID);
        assert_eq!(
            normalise_connect_url("sc://h/;use_ssl=true;use_ssl=true"),
            Err(url_err(UrlPart::Parameter("use_ssl".into())))
        );
        assert_eq!(
            normalise_connect_url("sc://h/x;use_ssl=true"),
            // A bare `x` (no `=`) could be a secret of letters: never echoed.
            Err(url_err(UrlPart::Parameter("?".into())))
        );
        let e = refused(normalise_connect_url("sc://h/;use_ssl=true;ghp_9a8b7c6d5e"));
        assert_eq!(e, url_err(UrlPart::Parameter("?".into())));
        assert!(!e.to_string().contains("ghp_"), "{e}");
        assert_eq!(
            normalise_connect_url("sc://h/;use_ssl=true?x=1"),
            Err(url_err(UrlPart::Path))
        );
    }

    #[test]
    fn other_schemes_are_refused() {
        for u in [
            "grpc://h:1",
            "grpc+tcp://h:1",
            "https://h/;use_ssl=true",
            "h:1",
            "",
        ] {
            assert_eq!(
                normalise_connect_url(u),
                Err(url_err(UrlPart::Scheme)),
                "{u}"
            );
        }
        for u in ["grpc://h:1", "grpc+tcp://h:1", "sc://h:1"] {
            assert_eq!(
                normalise_flight_sql_url(u),
                Err(fs_err(UrlPart::Scheme)),
                "{u}"
            );
        }
    }

    #[test]
    fn port_range_and_stray_colon_are_refused() {
        // Fable a53f5b1 nit 1: the stored check's `[0-9]{1,5}` admits 0 and 65536..99999; the validator does not.
        for p in ["0", "65536", "99999", "-1", "+80", "", "123456", "1a"] {
            assert_eq!(
                normalise_connect_url(&format!("sc://h:{p}/;use_ssl=true")),
                Err(url_err(UrlPart::Port)),
                "{p}"
            );
            assert_eq!(
                normalise_flight_sql_url(&format!("grpc+tls://h:{p}")),
                Err(fs_err(UrlPart::Port)),
                "{p}"
            );
        }
        assert_eq!(
            normalise_connect_url("sc://a:b:15002/;use_ssl=true"),
            Err(url_err(UrlPart::Port))
        );
        assert_eq!(
            normalise_flight_sql_url("grpc+tls://h:65535").as_deref(),
            Ok("grpc+tls://h:65535")
        );
        assert_eq!(
            normalise_flight_sql_url("grpc+tls://h:1/").as_deref(),
            Ok("grpc+tls://h:1")
        );
    }

    #[test]
    fn hosts_and_user_parts() {
        for h in [
            "",
            "-a",
            "a-",
            "a..b",
            "a_b",
            "[::1",
            "[zz]",
            "a b",
            // `inet_aton`'s other forms of 127.0.0.1, and a dotted quad with a leading zero (octal to it).
            "127.1",
            "2130706433",
            "0x7f000001",
            "0X7F.0.0.1",
            "0177.0.0.1",
            "127.0.0.01",
            "host.123",
        ] {
            assert_eq!(
                normalise_connect_url(&format!("sc://{h}:1/;use_ssl=true")),
                Err(url_err(UrlPart::Host)),
                "{h:?}"
            );
        }
        assert_eq!(
            normalise_connect_url(&format!("sc://{}:1/;use_ssl=true", "a".repeat(64))),
            Err(url_err(UrlPart::Host))
        );
        assert_eq!(
            normalise_connect_url("sc://[::1]x/;use_ssl=true"),
            Err(url_err(UrlPart::Port))
        );
        let e = refused(normalise_connect_url("sc://user:pw@h/;use_ssl=true"));
        assert_eq!(e, url_err(UrlPart::Path));
        assert!(!e.to_string().contains("pw"), "{e}");
        assert_eq!(
            normalise_flight_sql_url("grpc+tls://u:p@h:1"),
            Err(fs_err(UrlPart::Path))
        );
        assert_eq!(
            normalise_flight_sql_url("grpc+tls://h"),
            Err(fs_err(UrlPart::Port))
        );
        assert_eq!(
            normalise_flight_sql_url("grpc+tls://h:1/x"),
            Err(fs_err(UrlPart::Path))
        );
    }

    #[test]
    fn dotted_quads_and_names_with_digits_pass() {
        assert_eq!(
            normalise_connect_url("sc://127.0.0.1:1/;use_ssl=true").as_deref(),
            Ok("sc://127.0.0.1:1/;use_ssl=true")
        );
        assert_eq!(
            normalise_connect_url("sc://node-1.0xide.example:1/;use_ssl=true").as_deref(),
            Ok("sc://node-1.0xide.example:1/;use_ssl=true")
        );
        // A hex-looking label in a name: `inet_aton` needs every part numeric.
        for name in ["0xcafe.example.com", "a.0x1"] {
            assert_eq!(
                normalise_connect_url(&format!("sc://{name}:1/;use_ssl=true")),
                Ok(format!("sc://{name}:1/;use_ssl=true"))
            );
        }
    }

    #[test]
    fn a_bare_parameter_is_never_echoed() {
        assert_eq!(
            normalise_connect_url("sc://h/;use_ssl=true;SecretWord"),
            Err(url_err(UrlPart::Parameter("?".into())))
        );
        assert_eq!(
            normalise_connect_url("sc://h/;use_ssl=true;token=abc"),
            Err(url_err(UrlPart::Parameter("token".into())))
        );
    }

    #[test]
    fn display_names_field_and_part() {
        assert_eq!(
            fs_err(UrlPart::Port).to_string(),
            "KRISHIV_COMPUTE_URL_INVALID: flight_sql_url: port"
        );
        assert_eq!(
            url_err(UrlPart::UseSslMissing).to_string(),
            "KRISHIV_COMPUTE_URL_INVALID: url: use_ssl=true missing"
        );
        assert_eq!(UrlField::Url.as_str(), "url");
    }
}
