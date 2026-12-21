// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The role's settings, fixed at start.

/// Most sessions one replica holds by default.
pub const DEFAULT_MAX_SESSIONS: usize = 10_000;

/// The MCP role's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConfig {
    /// The address clients reach the role at, without a trailing `/` (`http://localhost:8470` on one machine).
    pub public_base: String,
    /// The authorization server's issuer (the identity module), named in the protected-resource metadata.
    pub authorization_server: String,
    /// This replica's ordinal.
    pub replica_ordinal: u32,
    /// Whether `run_query` is listed: only inside the one trust domain of `platformd --all-in-one` in phase
    /// 1; any other placement does not serve it.
    pub serve_run_query: bool,
    /// Most sessions this replica holds.
    pub max_sessions: usize,
    /// The console's connection form, named by the secret refusal (AO1-6), when the console has one.
    pub connection_form_url: Option<String>,
    /// Browser origins (`scheme://host[:port]`) a request may carry besides the origin of [`Self::public_base`]
    /// and loopback origins; a request with any other `Origin` gets `403` (the transport's DNS-rebinding rule).
    pub allowed_origins: Vec<String>,
}

/// Why settings are refused. An address is kept with any user info replaced by `***`, so neither the
/// message nor `Debug` carries a password.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// Not an `http://` or `https://` address.
    #[error("`{0}` is not an http or https address")]
    NotHttp(String),
    /// Plain HTTP on a host that is not loopback.
    #[error("`{0}` is plain http on a host other than loopback; use https")]
    PlainHttp(String),
    /// No host, user info, or a port that is not a number from 1 to 65535.
    #[error("`{0}` has no host, carries user info or has an invalid port")]
    Authority(String),
}

impl McpConfig {
    /// Settings at `public_base` with `authorization_server`, ordinal 0, `run_query` not served.
    ///
    /// # Errors
    /// [`ConfigError`] when an address is not HTTPS, except plain HTTP on a loopback host.
    pub fn new(public_base: &str, authorization_server: &str) -> Result<Self, ConfigError> {
        let public_base = public_base.trim_end_matches('/').to_owned();
        check_address(&public_base)?;
        check_address(authorization_server)?;
        Ok(Self {
            public_base,
            authorization_server: authorization_server.to_owned(),
            replica_ordinal: 0,
            serve_run_query: false,
            max_sessions: DEFAULT_MAX_SESSIONS,
            connection_form_url: None,
            allowed_origins: Vec::new(),
        })
    }
}

pub(crate) fn check_address(address: &str) -> Result<(), ConfigError> {
    let (https, rest) = if let Some(rest) = address.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = address.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(ConfigError::NotHttp(redacted(address)));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // User info would make the text before `@` look like the host (`http://127.0.0.1@example.com`), and an
    // MCP address never carries credentials.
    if authority.contains('@') {
        return Err(ConfigError::Authority(redacted(address)));
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((host, after)) = v6.split_once(']') else {
            return Err(ConfigError::Authority(redacted(address)));
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(ConfigError::Authority(redacted(address)));
        }
        let port = match after.strip_prefix(':') {
            Some(port) => Some(port),
            None if after.is_empty() => None,
            None => return Err(ConfigError::Authority(redacted(address))),
        };
        (host, port)
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port_ok = port.is_none_or(|p| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n > 0)
    });
    let host_ok = !host.is_empty()
        && (authority.starts_with('[')
            || host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'%')
            }));
    if !port_ok || !host_ok {
        return Err(ConfigError::Authority(redacted(address)));
    }
    if https {
        return Ok(());
    }
    let loopback = host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    if loopback {
        Ok(())
    } else {
        Err(ConfigError::PlainHttp(redacted(address)))
    }
}

impl McpConfig {
    /// Whether a request carrying `origin` may be served: the origin of [`Self::public_base`], a loopback origin
    /// (a local browser-hosted client) or one of [`Self::allowed_origins`]. Scheme and host have no case.
    #[must_use]
    pub fn origin_allowed(&self, origin: &str) -> bool {
        let origin = without_default_port(origin.trim_end_matches('/'));
        let base_end = self
            .public_base
            .find("://")
            .map_or(self.public_base.len(), |scheme| {
                let rest = scheme + 3;
                self.public_base[rest..]
                    .find(['/', '?', '#'])
                    .map_or(self.public_base.len(), |end| rest + end)
            });
        if origin.eq_ignore_ascii_case(without_default_port(&self.public_base[..base_end]))
            || self.allowed_origins.iter().any(|allowed| {
                origin.eq_ignore_ascii_case(without_default_port(allowed.trim_end_matches('/')))
            })
        {
            return true;
        }
        let Some(rest) = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
        else {
            return false;
        };
        let host = if let Some(v6) = rest.strip_prefix('[') {
            v6.split_once(']').map_or("", |(host, _)| host)
        } else {
            rest.split(':').next().unwrap_or_default()
        };
        is_loopback(host)
    }

    /// Whether a request sent to `host` (its `Host`, or `:authority` on HTTP/2) may be served: the host and port of
    /// [`Self::public_base`], and at a loopback address the other names of this machine at the same port. A web page
    /// whose own name was pointed at this install sends that name here, so it is refused before anything is read.
    #[must_use]
    pub fn host_allowed(&self, host: &str) -> bool {
        let (scheme, rest) = self
            .public_base
            .split_once("://")
            .unwrap_or(("", &self.public_base));
        let own = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let default = if scheme.eq_ignore_ascii_case("https") {
            "443"
        } else {
            "80"
        };
        let (own_name, own_port) = name_and_port(own);
        let (name, port) = name_and_port(host);
        port.unwrap_or(default) == own_port.unwrap_or(default)
            && (name.eq_ignore_ascii_case(own_name) || (is_loopback(own_name) && is_loopback(name)))
    }
}

/// The name (an IPv6 address without its brackets) and the port of an authority.
fn name_and_port(authority: &str) -> (&str, Option<&str>) {
    if let Some((name, after)) = authority
        .strip_prefix('[')
        .and_then(|v6| v6.split_once(']'))
    {
        return match after.strip_prefix(':') {
            Some(port) => (name, Some(port)),
            None if after.is_empty() => (name, None),
            // Not an address: a port that equals no other.
            None => (name, Some(after)),
        };
    }
    authority
        .split_once(':')
        .map_or((authority, None), |(name, port)| (name, Some(port)))
}

/// Whether `host` names this machine.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `origin` without its scheme's default port (`:443` on https, `:80` on http): a browser leaves it out, a
/// configured address may not.
fn without_default_port(origin: &str) -> &str {
    let lower = origin.get(..8).unwrap_or(origin).to_ascii_lowercase();
    let default = if lower.starts_with("https://") {
        ":443"
    } else if lower.starts_with("http://") {
        ":80"
    } else {
        return origin;
    };
    origin.strip_suffix(default).unwrap_or(origin)
}

/// `address` with the user info of its authority (the text before the last `@`) replaced by `***`.
///
/// Everything from the scheme to the last `@` of the whole address goes, not only of the text before the first `/`,
/// `?` or `#`: a password typed with one of those unescaped (`https://alice:pa/ss@example.com`) would otherwise be
/// kept whole. An `@` in a path also cuts what is before it: the safe side.
fn redacted(address: &str) -> String {
    let (scheme, rest) = address
        .split_once("://")
        .map_or(("", address), |(s, r)| (s, r));
    match rest.rsplit_once('@') {
        Some((_, host)) if scheme.is_empty() => format!("***@{host}"),
        Some((_, host)) => format!("{scheme}://***@{host}"),
        None => address.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_served_at_the_installs_own_host_only() -> Result<(), ConfigError> {
        let public = McpConfig::new("https://krishiv.example.com", "https://krishiv.example.com")?;
        for host in [
            "krishiv.example.com",
            "Krishiv.Example.com",
            "krishiv.example.com:443",
        ] {
            assert!(public.host_allowed(host), "{host}");
        }
        for host in [
            "",
            "krishiv.example.com:8443",
            "krishiv.example.com.attacker.test",
            "attacker.test",
            "localhost",
            "127.0.0.1:443",
            "krishiv.example.com:443:443",
        ] {
            assert!(!public.host_allowed(host), "{host}");
        }
        let local = McpConfig::new("http://localhost:8470", "http://localhost:8470")?;
        for host in ["localhost:8470", "127.0.0.1:8470", "[::1]:8470"] {
            assert!(local.host_allowed(host), "{host}");
        }
        for host in [
            "localhost",
            "localhost:8471",
            "attacker.test:8470",
            "[::1]x:8470",
            "127.0.0.1.attacker.test:8470",
        ] {
            assert!(!local.host_allowed(host), "{host}");
        }
        Ok(())
    }

    /// the public origin, loopback and configured origins pass; others do not.
    #[test]
    fn origins_are_the_public_one_loopback_or_configured() -> Result<(), ConfigError> {
        let mut config = McpConfig::new("https://mcp.example.com/base", "https://id.example.com")?;
        config.allowed_origins = vec!["https://console.example.com/".to_owned()];
        for ok in [
            "https://mcp.example.com",
            "HTTPS://MCP.example.com",
            "https://console.example.com",
            "https://mcp.example.com:443",
            "http://localhost:6274",
            "http://127.0.0.1",
            "http://[::1]:3000",
        ] {
            assert!(config.origin_allowed(ok), "{ok}");
        }
        for bad in [
            "https://evil.example.com",
            "http://mcp.example.com",
            "https://mcp.example.com:8443",
            "https://mcp.example.com.evil.net",
            "http://localhost.evil.net",
            "http://10.0.0.1",
            "null",
            "",
        ] {
            assert!(!config.origin_allowed(bad), "{bad}");
        }
        let with_port = McpConfig::new("https://mcp.example.com:443", "https://id.example.com")?;
        assert!(with_port.origin_allowed("https://mcp.example.com"));
        Ok(())
    }

    #[test]
    fn plain_http_only_on_loopback() {
        for ok in [
            "http://localhost:8470",
            "http://127.0.0.1:8470/",
            "http://[::1]:8470",
            "https://mcp.example.com",
        ] {
            assert!(McpConfig::new(ok, "https://id.example.com").is_ok(), "{ok}");
        }
        for bad in [
            "http://10.0.0.5:8470",
            "http://example.com",
            "http://localhost.example.com",
        ] {
            assert!(
                matches!(
                    McpConfig::new(bad, "https://id.example.com"),
                    Err(ConfigError::PlainHttp(_))
                ),
                "{bad}"
            );
        }
        assert!(matches!(
            McpConfig::new("ftp://x", "https://id.example.com"),
            Err(ConfigError::NotHttp(_))
        ));
        assert!(McpConfig::new("https://mcp.example.com", "http://10.0.0.1").is_err());
    }

    #[test]
    fn an_address_needs_a_host_and_a_valid_port() {
        for bad in [
            "https://:443",
            "https:///path",
            "https://example.test:abc",
            "https://example.test:",
            "https://example.test:0",
            "https://example.test:65536",
            "https://[::1",
            "https://[nothost]:443",
            "https://[::1]x",
            "http://127.0.0.1:8470@example.com",
            "https://a b.example",
        ] {
            assert!(
                matches!(
                    McpConfig::new(bad, "https://id.example.com"),
                    Err(ConfigError::Authority(_))
                ),
                "{bad}"
            );
        }
        for ok in [
            "https://example.test:8443/prefix",
            "https://[::1]:443",
            "http://[::1]",
        ] {
            assert!(McpConfig::new(ok, "https://id.example.com").is_ok(), "{ok}");
        }
    }

    #[test]
    fn a_refused_address_carries_no_password() -> Result<(), String> {
        for address in [
            "http://alice:s3cret@example.com/x",
            "https://alice:s3cret@example.com",
            "ftp://alice:s3cret@example.com",
            "https://alice:s3/cret@example.com",
            "https://alice:s3?cret@example.com",
            "https://alice:s3#cret@example.com",
        ] {
            let Err(err) = McpConfig::new(address, "https://id.example.com") else {
                return Err(format!("{address} was accepted"));
            };
            for part in ["s3cret", "cret@", "alice"] {
                assert!(!err.to_string().contains(part), "{err}");
                assert!(!format!("{err:?}").contains(part), "{err:?}");
            }
            assert!(err.to_string().contains("***@example.com"), "{err}");
        }
        Ok(())
    }
}
