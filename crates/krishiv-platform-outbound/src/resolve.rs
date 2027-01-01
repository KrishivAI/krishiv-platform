// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checked resolution of TA1.20: an address from data becomes one socket address, resolved once and judged
//! by [`Egress`], and the connection goes to that address and not to a second resolution.
//!
//! **The address is parsed by the WHATWG URL parser** (`url`), so a numeric host such as `http://2130706433/` or
//! `http://0x7f.1/` is the IPv4 address it means and is judged as one, never handed to a resolver as a name.
//! **Every address a name resolves to must pass**: an answer that mixes a public and a refused address is refused,
//! so the choice among them cannot be steered. A URL with a user or password is refused (it would be sent).
//! `https` is the only scheme unless the caller allows `http` ([`Rules::http`]), for every host or only
//! for those the policy names.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

use url::{Host, Url};

use crate::address::Egress;

/// What a resolution answers.
pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;

/// Turns a name into addresses. Tests give one whose answers they control.
pub trait Resolve: Send + Sync + fmt::Debug {
    /// The addresses of `host` (a name, never a numeric address), each with `port`.
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a>;
}

/// The system's resolver (`getaddrinfo` on a blocking thread, through tokio).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// Why an address from data is not reached.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OutboundError {
    /// The text is not an address this client requests: not a URL, another scheme, a user or password, no host.
    #[error("not an address this client requests: {0}")]
    BadUrl(String),
    /// The name did not resolve, or resolved to nothing.
    #[error("{host} does not resolve: {reason}")]
    Unresolved {
        /// The name.
        host: String,
        /// What the resolver said.
        reason: String,
    },
    /// An address of the host is one the egress policy refuses.
    #[error("{host} is refused: {addr} is not an address requests from data may reach")]
    Refused {
        /// The host as the URL names it.
        host: String,
        /// The refused address.
        addr: IpAddr,
    },
    /// The TCP connection to the checked address failed.
    #[error("the connection failed: {0}")]
    Connect(String),
    /// The TLS handshake failed (an untrusted certificate, a name it does not cover, a protocol refusal).
    #[error("TLS failed: {0}")]
    Tls(String),
    /// The HTTP exchange failed, or a redirect could not be followed.
    #[error("the HTTP exchange failed: {0}")]
    Http(String),
    /// The exchange took longer than its deadline.
    #[error("no answer within {0:?}")]
    Deadline(std::time::Duration),
    /// The answer's body is longer than the limit (bytes).
    #[error("the answer is longer than {0} bytes")]
    TooLarge(usize),
}

/// Which `http` URLs are requested besides `https` ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Http {
    /// None.
    #[default]
    Never,
    /// Those of a host the admin named ([`Egress::allow_private_hosts`]).
    NamedHosts,
    /// All of them (a test).
    Always,
}

/// What a request may reach: the egress policy and whether `http` is allowed besides `https`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// The address policy.
    pub egress: Egress,
    /// Which `http` URLs are requested; `https` otherwise only.
    pub http: Http,
}

/// A URL checked against [`Rules`]: the address to connect to and the name to present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The URL as parsed.
    pub url: Url,
    /// The host as the URL names it (lower case; an IP address in its text form): TLS's server name.
    pub host: String,
    /// The one address the connection goes to.
    pub addr: SocketAddr,
}

/// Whether [`Rules::check_host`] reads `text` as a host: a name, or an IP address (an IPv6 one in brackets). Resolves
/// nothing.
#[must_use]
pub fn is_host(text: &str) -> bool {
    Host::parse(text).is_ok()
}

impl Rules {
    /// Whether the `http` address `url` is requested.
    fn requests_http(&self, url: &Url) -> bool {
        match self.http {
            Http::Never => false,
            Http::NamedHosts => url.host_str().is_some_and(|host| self.egress.names(host)),
            Http::Always => true,
        }
    }

    /// Parses `text`, resolves its host once with `resolver` and judges every address.
    ///
    /// # Errors
    ///
    /// [`OutboundError::BadUrl`] for a text that is not an `https` (or allowed `http`) URL with a host and no user
    /// or password; [`OutboundError::Unresolved`] when the name has no address; [`OutboundError::Refused`] when any
    /// address is one the policy refuses.
    pub async fn check(
        &self,
        text: &str,
        resolver: &dyn Resolve,
    ) -> Result<Checked, OutboundError> {
        let url = Url::parse(text).map_err(|error| OutboundError::BadUrl(format!("{error}")))?;
        match url.scheme() {
            "https" => {}
            "http" if self.requests_http(&url) => {}
            other => {
                return Err(OutboundError::BadUrl(format!(
                    "the scheme {other:?} is not requested"
                )));
            }
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(OutboundError::BadUrl(
                "a URL with a user or password is not requested".to_owned(),
            ));
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| OutboundError::BadUrl("no port".to_owned()))?;
        let host = match url.host() {
            None => return Err(OutboundError::BadUrl("no host".to_owned())),
            Some(host) => host.to_owned(),
        };
        let (host, addr) = self.judge(host, port, resolver).await?;
        Ok(Checked { url, host, addr })
    }

    /// The same check for a server that has no URL, a mail server: `host` is a name or an IP address (an IPv6 one in
    /// brackets), read by the same parser. Answers the host as [`Checked::host`] writes it and the one address the
    /// connection goes to.
    ///
    /// # Errors
    ///
    /// As [`Rules::check`]; [`OutboundError::BadUrl`] for a text that is not a host.
    pub async fn check_host(
        &self,
        host: &str,
        port: u16,
        resolver: &dyn Resolve,
    ) -> Result<(String, SocketAddr), OutboundError> {
        let host = Host::parse(host).map_err(|error| OutboundError::BadUrl(format!("{error}")))?;
        self.judge(host, port, resolver).await
    }

    /// Resolves `host` once and judges every address: the host's text and the address to connect to.
    async fn judge(
        &self,
        host: Host<String>,
        port: u16,
        resolver: &dyn Resolve,
    ) -> Result<(String, SocketAddr), OutboundError> {
        let (host, addrs) = match host {
            Host::Ipv4(v4) => (v4.to_string(), vec![SocketAddr::new(IpAddr::V4(v4), port)]),
            Host::Ipv6(v6) => (v6.to_string(), vec![SocketAddr::new(IpAddr::V6(v6), port)]),
            Host::Domain(name) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                let unresolved = |reason: String| OutboundError::Unresolved {
                    host: name.clone(),
                    reason,
                };
                let addrs = resolver
                    .resolve(&name, port)
                    .await
                    .map_err(|error| unresolved(error.to_string()))?;
                if addrs.is_empty() {
                    return Err(unresolved("no address".to_owned()));
                }
                (name, addrs)
            }
        };
        if let Some(refused) = addrs
            .iter()
            .find(|addr| !self.egress.admits(&host, addr.ip()))
        {
            return Err(OutboundError::Refused {
                host,
                addr: refused.ip(),
            });
        }
        Ok((host, addrs[0]))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// A resolver whose answers the test sets; a name it does not know does not resolve.
    #[derive(Debug, Default)]
    struct Fixed(HashMap<&'static str, Vec<IpAddr>>);

    impl Resolve for Fixed {
        fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
            let answer = self
                .0
                .get(host)
                .map(|ips| ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect());
            Box::pin(async move {
                answer.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown name"))
            })
        }
    }

    fn fixed(entries: &[(&'static str, &[&str])]) -> Result<Fixed, std::net::AddrParseError> {
        let mut map = HashMap::new();
        for (name, ips) in entries {
            map.insert(
                *name,
                ips.iter()
                    .map(|ip| ip.parse())
                    .collect::<Result<Vec<IpAddr>, _>>()?,
            );
        }
        Ok(Fixed(map))
    }

    fn refused(result: Result<Checked, OutboundError>) -> bool {
        matches!(result, Err(OutboundError::Refused { .. }))
    }

    #[tokio::test]
    async fn a_public_name_is_checked_and_kept() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[("idp.example", &["93.184.216.34"])])?;
        let checked = Rules::default()
            .check("https://IdP.Example./realms/a", &resolver)
            .await?;
        assert_eq!(checked.host, "idp.example");
        assert_eq!(checked.addr, "93.184.216.34:443".parse()?);
        Ok(())
    }

    #[tokio::test]
    async fn names_that_resolve_inward_are_refused() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[
            ("loop.example", &["127.0.0.1"]),
            ("meta.example", &["169.254.169.254"]),
            ("cell.example", &["10.96.0.10"]),
            ("mapped.example", &["::ffff:127.0.0.1"]),
            ("mixed.example", &["93.184.216.34", "10.0.0.1"]),
        ])?;
        let rules = Rules::default();
        for name in ["loop", "meta", "cell", "mapped", "mixed"] {
            assert!(
                refused(
                    rules
                        .check(&format!("https://{name}.example/"), &resolver)
                        .await
                ),
                "{name}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn numeric_hosts_are_addresses() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = Fixed::default();
        let rules = Rules {
            http: Http::Always,
            ..Rules::default()
        };
        for url in [
            "http://2130706433/",
            "http://0x7f.1/",
            "http://127.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::ffff:7f00:1]/",
            "https://[fd00::1]:8443/",
            "http://100.64.0.1/",
            "http://169.254.169.254/latest",
        ] {
            assert!(refused(rules.check(url, &resolver).await), "{url}");
        }
        let checked = rules
            .check("http://[2606:4700::1111]:8080/", &resolver)
            .await?;
        assert_eq!(checked.addr, "[2606:4700::1111]:8080".parse()?);
        Ok(())
    }

    #[tokio::test]
    async fn the_url_itself() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[("idp.example", &["93.184.216.34"])])?;
        let rules = Rules::default();
        for url in [
            "http://idp.example/",
            "ftp://idp.example/",
            "https://u:p@idp.example/",
            "https://u@idp.example/",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(
                matches!(
                    rules.check(url, &resolver).await,
                    Err(OutboundError::BadUrl(_))
                ),
                "{url}"
            );
        }
        assert!(matches!(
            rules.check("https://nowhere.example/", &resolver).await,
            Err(OutboundError::Unresolved { .. })
        ));
        let empty = Fixed(HashMap::from([("empty.example", vec![])]));
        assert!(matches!(
            rules.check("https://empty.example/", &empty).await,
            Err(OutboundError::Unresolved { .. })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_named_private_host() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[("idp.corp", &["10.1.2.3"]), ("other.corp", &["10.1.2.4"])])?;
        let mut rules = Rules::default();
        rules.egress.allow_private_hosts.push("idp.corp".to_owned());
        assert_eq!(
            rules.check("https://idp.corp/", &resolver).await?.addr,
            "10.1.2.3:443".parse()?
        );
        assert!(refused(rules.check("https://other.corp/", &resolver).await));
        Ok(())
    }

    #[tokio::test]
    async fn http_for_the_named_hosts_only() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[
            ("hooks.corp", &["10.1.2.3"]),
            ("idp.example", &["93.184.216.34"]),
        ])?;
        let mut rules = Rules {
            http: Http::NamedHosts,
            ..Rules::default()
        };
        rules.egress.allow_private_hosts = vec!["hooks.corp".to_owned(), "10.1.2.4".to_owned()];
        for url in [
            "http://hooks.corp/",
            "http://Hooks.Corp.:8080/",
            "http://10.1.2.4/",
        ] {
            assert!(rules.check(url, &resolver).await.is_ok(), "{url}");
        }
        for url in [
            "http://idp.example/",
            "http://93.184.216.34/",
            "http://a.hooks.corp/",
        ] {
            assert!(
                matches!(
                    rules.check(url, &resolver).await,
                    Err(OutboundError::BadUrl(_))
                ),
                "{url}"
            );
        }
        assert!(rules.check("https://idp.example/", &resolver).await.is_ok());
        rules.http = Http::Never;
        assert!(matches!(
            rules.check("http://hooks.corp/", &resolver).await,
            Err(OutboundError::BadUrl(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_host_without_a_url_is_judged_the_same() -> Result<(), Box<dyn std::error::Error>> {
        let resolver = fixed(&[
            ("mail.example", &["93.184.216.34"]),
            ("mixed.example", &["93.184.216.34", "10.0.0.1"]),
            ("mail.corp", &["10.1.2.3"]),
        ])?;
        let mut rules = Rules::default();
        assert_eq!(
            rules.check_host("Mail.Example.", 465, &resolver).await?,
            ("mail.example".to_owned(), "93.184.216.34:465".parse()?)
        );
        for host in [
            "mixed.example",
            "mail.corp",
            "2130706433",
            "0x7f.1",
            "[::1]",
        ] {
            assert!(
                matches!(
                    rules.check_host(host, 25, &resolver).await,
                    Err(OutboundError::Refused { .. })
                ),
                "{host}"
            );
        }
        for host in [
            "",
            "a b",
            "mail.example:25",
            "mail.example/x",
            "u@mail.example",
        ] {
            assert!(
                matches!(
                    rules.check_host(host, 25, &resolver).await,
                    Err(OutboundError::BadUrl(_))
                ),
                "{host:?}"
            );
        }
        rules
            .egress
            .allow_private_hosts
            .push("mail.corp".to_owned());
        let (_, addr) = rules.check_host("mail.corp", 587, &resolver).await?;
        assert_eq!(addr, "10.1.2.3:587".parse()?);
        Ok(())
    }
}
