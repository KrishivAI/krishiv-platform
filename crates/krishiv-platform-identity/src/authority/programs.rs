// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program-internal listener over the network (T9 KB1-d3): its server certificate and the leaves the bootstrap
//! issues to programs for keys they hold.
//!
//! - [`Authority::issue_programs_server`]: `CN=platformd-programs, O=<install>`, URI SAN
//!   `spiffe://<install>/platformd/program-internal` (the pin a router checks: no member leaf carries a URI SAN) and
//!   the configured DNS names ([`ListenerNames`]), EKU `serverAuth`, under the server-certificate key, 24 h, key made
//!   per issue.
//! - [`Authority::issue_program_for_key`]: `CN=<program>, OU=<role>, O=<install>`, URI SAN
//!   `spiffe://<install>/<program>/<role>`, EKU `clientAuth`, under the program issuing key, for a public key the
//!   program made; never for `platformd`, whose principal every member's engine trusts.
//! - [`Authority::issue_member_server`] refuses a member named like a listener name ([`ListenerNames::refuse_member`]).

use std::fmt;
use std::time::SystemTime;

use krishiv_platform_http::internal::Program;
use x509_cert::spki::SubjectPublicKeyInfoOwned;

use super::{Authority, AuthorityError, Issued, Kind, PROGRAM_LIFE, build_err, name, rdn_value};

/// Code of a `KRISHIV_LISTEN_PROGRAMS_TLS_NAMES` that is empty or holds a name that is not an RFC 1123 DNS name.
pub const LISTENER_NAMES_INVALID: &str = "programs_tls_names_invalid";
/// Code of a member name that equals or ends with a listener name.
pub const MEMBER_NAME_REFUSED: &str = "member_name_refused";
/// Code of a request for a leaf the bootstrap never issues (`platformd`'s).
pub const PROGRAM_NOT_ISSUABLE: &str = "program_not_issuable";
/// The role in the listener certificate's URI: `spiffe://<install>/platformd/program-internal`.
pub const PROGRAMS_SERVER_ROLE: &str = "program-internal";

const MAX_NAME: usize = 253;
const MAX_LABEL: usize = 63;

/// The program-internal listener's DNS names (`KRISHIV_LISTEN_PROGRAMS_TLS_NAMES`): lower-case RFC 1123 names. An
/// empty set (the default) is an install without the TCP listener; [`ListenerNames::parse`] never makes one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenerNames(Vec<String>);

/// Why a names setting was refused; the text names the bad entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{LISTENER_NAMES_INVALID}: {0}")]
pub struct ListenerNamesError(String);

impl ListenerNames {
    /// The comma-separated names: at least one, each a lower-case DNS name per RFC 1123 (labels of 1 to 63 letters,
    /// digits and inner `-`, 253 characters at most), no duplicate.
    ///
    /// # Errors
    /// [`ListenerNamesError`] naming the first entry refused.
    pub fn parse(text: &str) -> Result<Self, ListenerNamesError> {
        let mut names: Vec<String> = Vec::new();
        for entry in text.split(',').map(str::trim) {
            if !dns_name(entry) {
                return Err(ListenerNamesError(format!(
                    "`{entry}` is not a lower-case DNS name"
                )));
            }
            if names.iter().any(|n| n == entry) {
                return Err(ListenerNamesError(format!("`{entry}` is named twice")));
            }
            names.push(entry.to_owned());
        }
        Ok(Self(names))
    }

    /// The names, in the order given.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.0
    }

    /// Refuses `member` when it equals a listener name or ends with `.<name>`.
    ///
    /// # Errors
    /// [`AuthorityError::ListenerName`] naming the colliding listener name.
    pub fn refuse_member(&self, member: &str) -> Result<(), AuthorityError> {
        // DNS names match without regard to case; listener names are lower-case.
        let lower = member.to_ascii_lowercase();
        match self.0.iter().find(|listener| {
            lower == listener.as_str()
                || lower
                    .strip_suffix(listener.as_str())
                    .is_some_and(|head| head.ends_with('.'))
        }) {
            Some(listener) => Err(AuthorityError::ListenerName {
                member: member.to_owned(),
                listener: listener.clone(),
            }),
            None => Ok(()),
        }
    }
}

fn dns_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME
        // An all-digit last label is an IP address, which no client looks up as a name.
        && !text
            .rsplit('.')
            .next()
            .is_some_and(|last| last.bytes().all(|b| b.is_ascii_digit()))
        && text.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// A leaf issued for a key the program holds: the chain, no key.
#[derive(Clone, PartialEq, Eq)]
pub struct ProgramLeaf {
    /// The leaf followed by the program issuing certificate.
    pub chain_pem: String,
    /// The leaf's `notAfter`.
    pub not_after: SystemTime,
}

impl fmt::Debug for ProgramLeaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgramLeaf")
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

/// The `notAfter` of the DER certificate `der`; `None` when it does not parse.
#[must_use]
pub fn certificate_not_after(der: &[u8]) -> Option<SystemTime> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(der).ok()?;
    Some(super::not_after(&cert))
}

impl Authority {
    /// The SHA-256 (lowercase hex) of the program issuing certificate's public key. A renewal of that certificate
    /// keeps it; only a new issuing key changes it, and then every leaf under the old key is refused.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the key cannot be encoded.
    pub fn program_key_sha256(&self) -> Result<String, AuthorityError> {
        use sha2::Digest as _;
        use x509_cert::der::Encode as _;
        let spki = self
            .program
            .cert
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()
            .map_err(build_err)?;
        Ok(sha2::Sha256::digest(&spki)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    /// The program-internal listener's server certificate for `names`, valid from `now` for [`PROGRAM_LIFE`], with
    /// a key made for it.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when `names` is empty or the certificate cannot be built; an issuer error when
    /// the server-certificate CA has ended.
    pub fn issue_programs_server(
        &self,
        names: &ListenerNames,
        now: SystemTime,
    ) -> Result<Issued, AuthorityError> {
        if names.0.is_empty() {
            return Err(AuthorityError::Build(
                "the program listener has no DNS name".into(),
            ));
        }
        let subject = name(&format!("CN=platformd-programs,O={}", self.install))?;
        self.leaf(
            &self.server,
            subject,
            Kind::Server {
                dns: names.0.clone(),
                uri: Some(self.program_uri(Program::Platformd, PROGRAMS_SERVER_ROLE)),
            },
            now,
            PROGRAM_LIFE,
        )
    }

    /// A client leaf for `program` with `role`, for the public key `key` the program made (the bootstrap route's
    /// CSR), valid from `now` for [`PROGRAM_LIFE`]. `platformd` is refused: its own leaf comes from
    /// [`Authority::issue_program`] only.
    ///
    /// # Errors
    /// [`AuthorityError::NotIssuable`] for [`Program::Platformd`]; [`AuthorityError::Build`] when `role` is not a
    /// plain name or the certificate cannot be built.
    pub fn issue_program_for_key(
        &self,
        program: Program,
        role: &str,
        key: &SubjectPublicKeyInfoOwned,
        now: SystemTime,
    ) -> Result<ProgramLeaf, AuthorityError> {
        if program == Program::Platformd {
            return Err(AuthorityError::NotIssuable { program });
        }
        let role = rdn_value(role)?;
        let subject = name(&format!("CN={program},OU={role},O={}", self.install))?;
        let (chain_pem, not_after) = self.leaf_for_key(
            &self.program,
            subject,
            Kind::Client(self.program_uri(program, role)),
            key,
            now,
            PROGRAM_LIFE,
        )?;
        Ok(ProgramLeaf {
            chain_pem,
            not_after,
        })
    }
}

#[cfg(test)]
mod tests {
    //! The program-internal listener's leaf, the member-name refusal and the leaves issued for a program's key.

    use std::time::{Duration, SystemTime};

    use krishiv_platform_http::internal::Program;
    use x509_cert::Certificate;
    use x509_cert::der::Decode as _;
    use x509_cert::der::oid::db::rfc5280::{
        ID_CE_EXT_KEY_USAGE, ID_CE_SUBJECT_ALT_NAME, ID_KP_CLIENT_AUTH, ID_KP_SERVER_AUTH,
    };
    use x509_cert::ext::pkix::name::GeneralName;
    use x509_cert::ext::pkix::{ExtendedKeyUsage, SubjectAltName};

    use super::{
        LISTENER_NAMES_INVALID, ListenerNames, MEMBER_NAME_REFUSED, PROGRAM_NOT_ISSUABLE,
        PROGRAMS_SERVER_ROLE,
    };
    use crate::authority::tests::{INSTALL, ext, leaf, member_takes, platformd_takes};
    use crate::authority::{
        AdminTrust, Authority, AuthorityError, Issued, PROGRAM_LIFE, ROLE_MANAGER, ROLE_STATEMENTS,
        new_key, spki,
    };

    type Res = Result<(), Box<dyn std::error::Error>>;

    /// The SAN entries of `cert`: (DNS names, URIs).
    fn sans(cert: &Certificate) -> Result<(Vec<String>, Vec<String>), Box<dyn std::error::Error>> {
        let san = SubjectAltName::from_der(ext(cert, ID_CE_SUBJECT_ALT_NAME).ok_or("no SAN")?)?;
        let (mut dns, mut uris) = (Vec::new(), Vec::new());
        for name in san.0 {
            match name {
                GeneralName::DnsName(d) => dns.push(d.as_str().to_owned()),
                GeneralName::UniformResourceIdentifier(u) => uris.push(u.as_str().to_owned()),
                other => return Err(format!("unexpected SAN {other:?}").into()),
            }
        }
        Ok((dns, uris))
    }

    fn eku(
        cert: &Certificate,
    ) -> Result<Vec<x509_cert::der::asn1::ObjectIdentifier>, Box<dyn std::error::Error>> {
        Ok(ExtendedKeyUsage::from_der(ext(cert, ID_CE_EXT_KEY_USAGE).ok_or("no EKU")?)?.0)
    }

    #[test]
    fn the_programs_server_leaf_carries_its_names_and_the_listener_uri() -> Res {
        let now = SystemTime::now();
        let authority = Authority::create(INSTALL, now)?;
        let names = ListenerNames::parse("platformd-programs.krishiv.svc, platformd-programs")?;
        let issued = authority.issue_programs_server(&names, now)?;
        let cert = leaf(&issued)?;
        assert_eq!(
            cert.tbs_certificate().subject().to_string(),
            format!("CN=platformd-programs,O={INSTALL}")
        );
        let (dns, uris) = sans(&cert)?;
        assert_eq!(
            dns,
            ["platformd-programs.krishiv.svc", "platformd-programs"]
        );
        assert_eq!(
            uris,
            [format!(
                "spiffe://{INSTALL}/platformd/{PROGRAMS_SERVER_ROLE}"
            )]
        );
        assert_eq!(eku(&cert)?, [ID_KP_SERVER_AUTH]);
        for name in names.names() {
            assert!(
                platformd_takes(authority.root_pem(), &issued, name, now)?,
                "{name}"
            );
        }
        assert!(!platformd_takes(
            authority.root_pem(),
            &issued,
            "other.krishiv.svc",
            now
        )?);
        let life = issued.not_after.duration_since(now)?;
        assert!(life <= PROGRAM_LIFE && life > PROGRAM_LIFE - Duration::from_secs(5));
        let der = x509_cert::der::Encode::to_der(&cert)?;
        assert_eq!(super::certificate_not_after(&der), Some(issued.not_after));
        assert_eq!(super::certificate_not_after(b"not a certificate"), None);
        let other = Authority::create(INSTALL, now)?;
        assert_ne!(authority.program_key_sha256()?, other.program_key_sha256()?);
        assert!(matches!(
            authority.issue_programs_server(&ListenerNames::default(), now),
            Err(AuthorityError::Build(_))
        ));
        Ok(())
    }

    #[test]
    fn a_member_leaf_has_no_uri_and_never_a_listener_name() -> Res {
        let now = SystemTime::now();
        let authority = Authority::create(INSTALL, now)?;
        let names = ListenerNames::parse("platformd-programs.krishiv.svc")?;
        let member = authority.issue_member_server("m-1.members", &names, now)?;
        let cert = leaf(&member)?;
        let (dns, uris) = sans(&cert)?;
        assert_eq!(dns, ["m-1.members"]);
        assert!(uris.is_empty(), "{uris:?}");
        assert_eq!(eku(&cert)?, [ID_KP_SERVER_AUTH]);
        for refused in [
            "platformd-programs.krishiv.svc",
            "x.platformd-programs.krishiv.svc",
        ] {
            let err = authority
                .issue_member_server(refused, &names, now)
                .err()
                .ok_or(refused)?;
            assert!(
                matches!(&err, AuthorityError::ListenerName { member, listener }
                    if member == refused && listener == "platformd-programs.krishiv.svc"),
                "{err:?}"
            );
            assert!(err.to_string().contains(MEMBER_NAME_REFUSED), "{err}");
        }
        // A suffix without the dot is another name.
        authority.issue_member_server("xplatformd-programs.krishiv.svc", &names, now)?;
        Ok(())
    }

    #[test]
    fn listener_names_are_lower_case_dns_names_once_each() {
        for bad in [
            "",
            "a,,b",
            "Platformd",
            "a_b",
            "-a",
            "a-",
            "a..b",
            "a.",
            "a, a",
            "127.0.0.1",
            "a.1",
            &"a".repeat(64),
            &["a"; 128].join("."),
        ] {
            let err = ListenerNames::parse(bad).err();
            assert!(
                err.as_ref()
                    .is_some_and(|e| e.to_string().starts_with(LISTENER_NAMES_INVALID)),
                "{bad:?}: {err:?}"
            );
        }
        let names = ListenerNames::parse(" a-1.b ,c").ok();
        assert_eq!(
            names.as_ref().map(ListenerNames::names),
            Some(&["a-1.b".to_owned(), "c".to_owned()][..])
        );
    }

    #[test]
    fn a_program_leaf_for_a_key_names_the_program_and_platformd_is_refused() -> Res {
        let now = SystemTime::now();
        let authority = Authority::create(INSTALL, now)?;
        let key = spki(&new_key()?)?;
        let err = authority
            .issue_program_for_key(Program::Platformd, ROLE_STATEMENTS, &key, now)
            .err()
            .ok_or("platformd issued")?;
        assert!(
            matches!(
                err,
                AuthorityError::NotIssuable {
                    program: Program::Platformd
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains(PROGRAM_NOT_ISSUABLE), "{err}");
        assert!(
            authority
                .issue_program_for_key(Program::Router, "a,b", &key, now)
                .is_err()
        );

        let router = authority.issue_program_for_key(Program::Router, "route", &key, now)?;
        let issued = Issued {
            chain_pem: router.chain_pem.clone(),
            key_pem: String::new().into(),
            not_after: router.not_after,
        };
        let cert = leaf(&issued)?;
        assert_eq!(
            cert.tbs_certificate().subject().to_string(),
            format!("CN=krishiv-router,OU=route,O={INSTALL}")
        );
        assert_eq!(cert.tbs_certificate().subject_public_key_info(), &key);
        let (dns, uris) = sans(&cert)?;
        assert!(dns.is_empty(), "{dns:?}");
        let router_uri = authority.program_uri(Program::Router, "route");
        assert_eq!(
            router_uri,
            format!("spiffe://{INSTALL}/krishiv-router/route")
        );
        assert_eq!(uris, std::slice::from_ref(&router_uri));
        assert_eq!(eku(&cert)?, [ID_KP_CLIENT_AUTH]);
        let life = router.not_after.duration_since(now)?;
        assert!(life <= PROGRAM_LIFE && life > PROGRAM_LIFE - Duration::from_secs(5));

        // The router's leaf chains to the engines' only client anchor, but the member trust admits only the
        // `platformd` URI: no role, no privilege, no impersonation for it.
        let trust = authority.member_trust(AdminTrust::Both);
        assert!(member_takes(&trust.program_ca_pem, &issued, now)?);
        assert!(
            trust
                .settings
                .iter()
                .all(|(k, v)| !k.contains(&router_uri) && !v.contains(&router_uri)),
            "{:?}",
            trust.settings
        );
        assert!(
            trust
                .settings
                .iter()
                .any(|(k, _)| k == "krishiv.auth.roles.admin"),
        );
        assert!(
            trust
                .settings
                .iter()
                .filter(|(k, _)| k.starts_with("krishiv.auth.roles."))
                .flat_map(|(_, v)| v.split(','))
                .all(
                    |uri| uri == authority.program_uri(Program::Platformd, ROLE_STATEMENTS)
                        || uri == authority.program_uri(Program::Platformd, ROLE_MANAGER)
                )
        );
        Ok(())
    }
}
