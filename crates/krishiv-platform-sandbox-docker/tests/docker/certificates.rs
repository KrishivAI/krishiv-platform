// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The certificates of the callers in the tests.

#![expect(clippy::unwrap_used, reason = "fixed test data")]

use std::str::FromStr as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use sha2 as _;
use x509_cert::TbsCertificate;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder as _, CertificateBuilder};
use x509_cert::der::EncodePem as _;
use x509_cert::der::asn1::Ia5String;
use x509_cert::der::oid::db::rfc5280::ID_KP_CLIENT_AUTH;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, SubjectAltName};
use x509_cert::ext::{Extension, ToExtension as _};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use x509_cert::time::{Time, Validity};

/// The caller of the control channel.
pub(crate) const MANAGER: &str = "spiffe://install/platformd/api";
/// The caller of the data channel.
pub(crate) const RELAY: &str = "spiffe://install/platformd/relay";
const HOUR: Duration = Duration::from_secs(3600);

struct Profile {
    issuer: Name,
    subject: Name,
    is_authority: bool,
    names: Vec<String>,
}

impl BuilderProfile for Profile {
    fn get_issuer(&self, _: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        _: SubjectPublicKeyInfoRef<'_>,
        _: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let subject = tbs.subject();
        let mut out = Vec::new();
        let constraints = BasicConstraints {
            ca: self.is_authority,
            path_len_constraint: None,
        };
        out.push(constraints.to_extension(subject, &out)?);
        if !self.names.is_empty() {
            let usage = ExtendedKeyUsage(vec![ID_KP_CLIENT_AUTH]);
            out.push(usage.to_extension(subject, &out)?);
            let names = self
                .names
                .iter()
                .map(|name| GeneralName::UniformResourceIdentifier(Ia5String::new(name).unwrap()));
            out.push(SubjectAltName(names.collect()).to_extension(subject, &out)?);
        }
        Ok(out)
    }
}

/// A key and its certificate, as PEM.
pub(crate) struct Shown {
    pub(crate) certificate: String,
    pub(crate) key: String,
}

/// Who signs the certificates.
pub(crate) struct Authority {
    key: SigningKey,
    name: Name,
}

impl Authority {
    pub(crate) fn new(number: u8) -> Self {
        Self {
            key: SigningKey::from_slice(&[number; 32]).unwrap(),
            name: Name::from_str(&format!("CN=authority {number}")).unwrap(),
        }
    }

    fn sign(&self, key: &SigningKey, profile: Profile, until: SystemTime) -> Shown {
        let validity = Validity::new(
            Time::try_from(UNIX_EPOCH + HOUR).unwrap(),
            Time::try_from(until).unwrap(),
        );
        let certificate = CertificateBuilder::new(
            profile,
            SerialNumber::new(&[1]).unwrap(),
            validity,
            SubjectPublicKeyInfoOwned::from_key(key.verifying_key()).unwrap(),
        )
        .unwrap()
        .build::<_, DerSignature>(&self.key)
        .unwrap();
        Shown {
            certificate: certificate.to_pem(LineEnding::LF).unwrap(),
            key: key.to_pkcs8_pem(LineEnding::LF).unwrap().to_string(),
        }
    }

    /// Its own certificate.
    pub(crate) fn certificate(&self) -> String {
        let profile = Profile {
            issuer: self.name.clone(),
            subject: self.name.clone(),
            is_authority: true,
            names: Vec::new(),
        };
        let until = SystemTime::now() + HOUR;
        self.sign(&self.key, profile, until).certificate
    }

    fn issue(&self, names: &[&str], until: SystemTime) -> Shown {
        let profile = Profile {
            issuer: self.name.clone(),
            subject: Name::from_str("CN=caller").unwrap(),
            is_authority: false,
            names: names.iter().map(|&name| name.to_owned()).collect(),
        };
        self.sign(&SigningKey::from_slice(&[99; 32]).unwrap(), profile, until)
    }

    /// A caller's certificate.
    pub(crate) fn role(&self, name: &str) -> Shown {
        self.issue(&[name], SystemTime::now() + HOUR)
    }
}
