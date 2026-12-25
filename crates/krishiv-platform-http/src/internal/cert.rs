// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program-internal listener's proof over TCP: the client certificate the TLS handshake verified (KB1-d3).
//!
//! The accept loop puts the connection's verified leaf into every request's extensions as a [`PeerLeaf`]; the
//! chain, validity and extended key usage were checked by the TLS verifier, so [`CertPrograms`] reads only the
//! name: the leaf's one URI name, `spiffe://<install>/<program>/<role>`. A connection without a leaf is a
//! [`InternalCaller::Bootstrap`] caller, which only the route that issues a program its certificate admits.

use std::fmt;
use std::str::FromStr as _;
use std::sync::{Arc, OnceLock};

use axum::extract::Request;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;
use x509_cert::Certificate;
use x509_cert::der::Decode as _;
use x509_cert::der::oid::AssociatedOid as _;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;

use super::{InternalAuth, InternalCaller, Program, ProgramCaller, unauthenticated};

/// The verified leaf certificate (DER) of the TLS connection a request came on, put into the request's
/// extensions by the accept loop. A connection without a client certificate has none.
#[derive(Clone, PartialEq, Eq)]
pub struct PeerLeaf(pub Arc<[u8]>);

impl fmt::Debug for PeerLeaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerLeaf({} bytes)", self.0.len())
    }
}

/// The program-internal listener's proof over TCP: a client certificate of this install names the program and
/// its role; a connection without one is a [`InternalCaller::Bootstrap`] caller.
#[derive(Debug, Clone)]
pub struct CertPrograms {
    install: Arc<OnceLock<Uuid>>,
}

impl CertPrograms {
    /// The programs of the install whose id `install` holds, read at each request: `platformd` may serve before
    /// `init` has made the install. While it is empty every certificate is refused.
    #[must_use]
    pub const fn new(install: Arc<OnceLock<Uuid>>) -> Self {
        Self { install }
    }

    /// The program a verified leaf names, or why it names none (a cause naming the part that failed, never the
    /// certificate's bytes).
    fn program_of(&self, der: &[u8]) -> Result<ProgramCaller, Cause> {
        let cert = Certificate::from_der(der)
            .map_err(|_| Cause::new("the client certificate does not parse"))?;
        let mut uris = Vec::new();
        for extension in cert.tbs_certificate().extensions().into_iter().flatten() {
            if extension.extn_id != SubjectAltName::OID {
                continue;
            }
            let names =
                SubjectAltName::from_der(extension.extn_value.as_bytes()).map_err(|_| {
                    Cause::new("the client certificate's subject alternative names do not parse")
                })?;
            for name in names.0 {
                if let GeneralName::UniformResourceIdentifier(uri) = name {
                    uris.push(uri.as_str().to_owned());
                }
            }
        }
        let [uri] = uris.as_slice() else {
            return Err(if uris.is_empty() {
                Cause::new("the client certificate has no URI name")
            } else {
                Cause::new("the client certificate has ")
                    .number(uris.len())
                    .words(" URI names, not one")
            });
        };
        let parts = uri
            .strip_prefix("spiffe://")
            .map(|rest| rest.split('/').collect::<Vec<_>>());
        let Some([install, program, role]) = parts.as_deref() else {
            return Err(Cause::new(
                "the client certificate's URI is not spiffe://<install>/<program>/<role>",
            ));
        };
        let Some(&install_id) = self.install.get() else {
            return Err(Cause::new("this install has no identity yet"));
        };
        if *install != install_id.hyphenated().to_string() {
            return Err(Cause::new(
                "the client certificate's URI names another install",
            ));
        }
        let program = Program::from_str(program)
            .map_err(|_| Cause::new("the client certificate's URI names no program"))?;
        if !plain_name(role) {
            return Err(Cause::new(
                "the client certificate's URI names a role that is not a plain name",
            ));
        }
        Ok(ProgramCaller {
            program,
            role: (*role).to_owned(),
            install_id,
        })
    }
}

impl InternalAuth for CertPrograms {
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError> {
        let Some(leaf) = request.extensions().get::<PeerLeaf>() else {
            return Ok(InternalCaller::Bootstrap);
        };
        self.program_of(&leaf.0)
            .map(InternalCaller::Program)
            .map_err(unauthenticated)
    }
}

/// A role as the install authority writes it in a certificate: lower case letters, digits, `-`, `_` and `.`.
fn plain_name(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use p256::ecdsa::{DerSignature, SigningKey};
    use x509_cert::TbsCertificate;
    use x509_cert::builder::profile::BuilderProfile;
    use x509_cert::builder::{Builder as _, CertificateBuilder};
    use x509_cert::der::Encode as _;
    use x509_cert::der::asn1::Ia5String;
    use x509_cert::ext::pkix::{BasicConstraints, SubjectAltName};
    use x509_cert::ext::{Extension, ToExtension as _};
    use x509_cert::name::Name;
    use x509_cert::serial_number::SerialNumber;
    use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
    use x509_cert::time::Validity;

    use super::*;

    type Res = Result<(), Box<dyn std::error::Error>>;

    const INSTALL: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0009);

    /// A self-signed leaf whose subject alternative names are `uris` (and one DNS name, which the proof ignores).
    struct Leaf {
        uris: Vec<String>,
        san: bool,
    }

    impl BuilderProfile for Leaf {
        fn get_issuer(&self, subject: &Name) -> Name {
            subject.clone()
        }

        fn get_subject(&self) -> Name {
            Name::default()
        }

        fn build_extensions(
            &self,
            _spk: SubjectPublicKeyInfoRef<'_>,
            _issuer_spk: SubjectPublicKeyInfoRef<'_>,
            tbs: &TbsCertificate,
        ) -> x509_cert::builder::Result<Vec<Extension>> {
            let subject = tbs.subject();
            let mut out = vec![
                BasicConstraints {
                    ca: false,
                    path_len_constraint: None,
                }
                .to_extension(subject, &[])?,
            ];
            if self.san {
                let mut names = vec![GeneralName::DnsName(Ia5String::new("programs.local")?)];
                for uri in &self.uris {
                    names.push(GeneralName::UniformResourceIdentifier(Ia5String::new(uri)?));
                }
                out.push(SubjectAltName(names).to_extension(subject, &out)?);
            }
            Ok(out)
        }
    }

    fn leaf_der(uris: &[&str], san: bool) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let key = SigningKey::from_slice(&[7; 32])?;
        let profile = Leaf {
            uris: uris.iter().map(|u| (*u).to_owned()).collect(),
            san,
        };
        let cert = CertificateBuilder::new(
            profile,
            SerialNumber::from(1_u32),
            Validity::from_now(Duration::from_secs(3600))?,
            SubjectPublicKeyInfoOwned::from_key(key.verifying_key())?,
        )?
        .build::<_, DerSignature>(&key)?;
        Ok(cert.to_der()?)
    }

    fn programs() -> CertPrograms {
        CertPrograms::new(Arc::new(OnceLock::from(INSTALL)))
    }

    fn request(leaf: Option<Vec<u8>>) -> Request {
        let mut request = Request::new(axum::body::Body::empty());
        if let Some(der) = leaf {
            request.extensions_mut().insert(PeerLeaf(der.into()));
        }
        request
    }

    fn refusal(uris: &[&str], san: bool) -> Result<String, Box<dyn std::error::Error>> {
        let proof = programs();
        match proof.caller(&request(Some(leaf_der(uris, san)?))) {
            Ok(caller) => Err(format!("admitted: {caller:?}").into()),
            Err(e) => Ok(format!("{e:?}")),
        }
    }

    #[test]
    fn a_leaf_is_refused_until_the_install_has_an_identity() -> Res {
        let install = Arc::new(OnceLock::new());
        let proof = CertPrograms::new(Arc::clone(&install));
        let uri = format!("spiffe://{INSTALL}/krishiv-router/default");
        let request = request(Some(leaf_der(&[&uri], true)?));
        assert!(proof.caller(&request).is_err());
        let _ = install.set(INSTALL);
        assert!(proof.caller(&request).is_ok());
        Ok(())
    }

    #[test]
    fn a_leaf_of_this_install_names_its_program_and_role() -> Res {
        let proof = programs();
        let uri = format!("spiffe://{INSTALL}/krishiv-router/default");
        let caller = proof.caller(&request(Some(leaf_der(&[&uri], true)?)))?;
        assert_eq!(
            caller,
            InternalCaller::Program(ProgramCaller {
                program: Program::Router,
                role: "default".to_owned(),
                install_id: INSTALL,
            })
        );
        // `platformd`'s own leaf is a program caller too; whether a route admits it is the route's declaration.
        let uri = format!("spiffe://{INSTALL}/platformd/statements");
        let caller = proof.caller(&request(Some(leaf_der(&[&uri], true)?)))?;
        assert!(matches!(caller, InternalCaller::Program(p) if p.program == Program::Platformd));
        Ok(())
    }

    #[test]
    fn a_connection_without_a_leaf_is_a_bootstrap_caller() -> Res {
        let caller = programs().caller(&request(None))?;
        assert_eq!(caller, InternalCaller::Bootstrap);
        Ok(())
    }

    #[test]
    fn each_wrong_part_of_the_name_is_refused_and_named() -> Res {
        let other = Uuid::from_u128(1);
        let cases: [(Vec<String>, bool, &str); 9] = [
            (Vec::new(), false, "has no URI name"),
            (Vec::new(), true, "has no URI name"),
            (
                vec![
                    format!("spiffe://{INSTALL}/krishiv-router/default"),
                    format!("spiffe://{INSTALL}/krishiv-dataplane/files"),
                ],
                true,
                "has 2 URI names, not one",
            ),
            (
                vec![format!("spiffe://{other}/krishiv-router/default")],
                true,
                "names another install",
            ),
            (
                vec![format!("spiffe://{INSTALL}/router/default")],
                true,
                "names no program",
            ),
            (
                vec![format!("spiffe://{INSTALL}/krishiv-router/Default")],
                true,
                "not a plain name",
            ),
            (
                vec![format!("spiffe://{INSTALL}/krishiv-router/")],
                true,
                "not a plain name",
            ),
            (
                vec![format!("spiffe://{INSTALL}/krishiv-router/default/more")],
                true,
                "is not spiffe://",
            ),
            (
                vec![format!("https://{INSTALL}/krishiv-router/default")],
                true,
                "is not spiffe://",
            ),
        ];
        for (uris, san, cause) in cases {
            let uris: Vec<&str> = uris.iter().map(String::as_str).collect();
            let refused = refusal(&uris, san)?;
            assert!(refused.contains("Unauthenticated"), "{uris:?}: {refused}");
            assert!(refused.contains(cause), "{uris:?}: {refused}");
            // The cause names the part, never the name itself.
            assert!(!refused.contains("krishiv-router/"), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn a_leaf_that_does_not_parse_is_refused() -> Res {
        let proof = programs();
        let refused = proof
            .caller(&request(Some(vec![0x30, 0x03, 0x01])))
            .err()
            .ok_or("admitted")?;
        assert!(format!("{refused:?}").contains("does not parse"));
        Ok(())
    }

    #[test]
    fn the_leaf_debugs_as_its_length() {
        assert_eq!(
            format!("{:?}", PeerLeaf(vec![1, 2, 3].into())),
            "PeerLeaf(3 bytes)"
        );
    }
}
