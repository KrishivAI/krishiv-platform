// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How the manager knows the agent it reaches over the network.
//!
//! The agent's TLS key is derived like the credential of its control channel: an Ed25519 key whose seed is an
//! HMAC-SHA256 of the sandbox's id under the install's [`ControlKey`](crate::credential::ControlKey), with a tag of its
//! own. The agent gets the key and a certificate at create. Any copy of `platformd` computes the same public key, so it
//! compares the key a listener presents with the one it must have, and no certificate of an agent is stored or signed by
//! an authority.
//!
//! The certificate only carries the key: nobody reads its name or its dates. It is the same each time it is made.

use std::fmt;
use std::sync::Arc;

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use krishiv_sandbox_protocol::Sensitive;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, DigitallySignedStruct, PeerIncompatible, SignatureScheme};
use signature::{Keypair, Signer};
use x509_cert::TbsCertificate;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder as _, CertificateBuilder};
use x509_cert::der::asn1::{BitString, ObjectIdentifier};
use x509_cert::der::pem::{LineEnding, encode_string};
use x509_cert::der::{self, Document, EncodePem as _};
use x509_cert::ext::pkix::BasicConstraints;
use x509_cert::ext::{Extension, ToExtension as _};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::{
    self, AlgorithmIdentifierOwned, DynSignatureAlgorithmIdentifier, EncodePublicKey,
    SignatureBitStringEncoding, SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef,
};
use x509_cert::time::{Time, Validity};
use zeroize::Zeroizing;

/// What stands before the 32 bytes of an Ed25519 key in a `SubjectPublicKeyInfo` (RFC 8410).
const PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");

/// The key and certificate of an agent could not be made.
#[derive(Debug, thiserror::Error)]
#[error("the key of the sandbox's agent could not be made: {0}")]
pub struct AgentKeyError(String);

/// The TLS key of one sandbox's agent.
pub struct AgentKey {
    pair: Ed25519KeyPair,
    spki: [u8; 44],
}

impl AgentKey {
    pub(crate) fn from_seed(seed: &Zeroizing<[u8; 32]>) -> Result<Self, AgentKeyError> {
        let pair = Ed25519KeyPair::from_seed_unchecked(seed.as_slice()).map_err(error)?;
        let mut spki = [0; 44];
        let bytes = PREFIX.iter().chain(pair.public_key().as_ref());
        for (to, from) in spki.iter_mut().zip(bytes) {
            *to = *from;
        }
        Ok(Self { pair, spki })
    }

    /// The private key as PEM (PKCS #8), for the agent's configuration and nothing else.
    pub fn private_key(&self) -> Result<Sensitive, AgentKeyError> {
        let document = self.pair.to_pkcs8v1().map_err(error)?;
        encode_string("PRIVATE KEY", LineEnding::LF, document.as_ref())
            .map(Sensitive::new)
            .map_err(error)
    }

    /// The certificate as PEM.
    pub fn certificate(&self) -> Result<String, AgentKeyError> {
        let name: Name = "CN=krishiv-sandboxd".parse().map_err(error)?;
        let start = der::DateTime::new(1970, 1, 1, 0, 0, 0).map_err(error)?;
        let validity = Validity::new(
            Time::UtcTime(der::asn1::UtcTime::from_date_time(start).map_err(error)?),
            Time::INFINITY,
        );
        CertificateBuilder::new(
            SelfSigned(name),
            SerialNumber::from(1_u8),
            validity,
            SubjectPublicKeyInfoOwned::from_key(&PublicKey(self.spki)).map_err(error)?,
        )
        .and_then(|builder| builder.build::<_, Signature>(&SigningKey(self)))
        .map_err(error)?
        .to_pem(LineEnding::LF)
        .map_err(error)
    }

    /// Takes a listener that holds this key and no other. Nothing is sent to one that does not.
    #[must_use]
    pub fn verifier(&self) -> Arc<dyn ServerCertVerifier> {
        Arc::new(Verifier(self.spki))
    }
}

impl fmt::Debug for AgentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AgentKey(<redacted>)")
    }
}

fn error(e: impl fmt::Display) -> AgentKeyError {
    AgentKeyError(e.to_string())
}

#[derive(Debug)]
struct Verifier([u8; 44]);

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = ParsedCertificate::try_from(end_entity)?.subject_public_key_info();
        if presented.as_ref() == self.0 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(PeerIncompatible::ServerTlsVersionIsDisabledByOurConfig.into())
    }

    /// The listener has signed this handshake with the key that was just compared.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

fn algorithms() -> WebPkiSupportedAlgorithms {
    rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms
}

/// A certificate issued by its own subject. With one extension it is of version 3, the only one rustls reads.
struct SelfSigned(Name);

impl BuilderProfile for SelfSigned {
    fn get_issuer(&self, _subject: &Name) -> Name {
        self.0.clone()
    }

    fn get_subject(&self) -> Name {
        self.0.clone()
    }

    fn build_extensions(
        &self,
        _spk: SubjectPublicKeyInfoRef<'_>,
        _issuer_spk: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let end_entity = BasicConstraints {
            ca: false,
            path_len_constraint: None,
        };
        Ok(vec![end_entity.to_extension(tbs.subject(), &[])?])
    }
}

// What the builder asks of a key, for one of aws-lc-rs.

#[derive(Clone)]
struct PublicKey([u8; 44]);

impl EncodePublicKey for PublicKey {
    fn to_public_key_der(&self) -> spki::Result<Document> {
        Ok(Document::try_from(self.0.as_slice())?)
    }
}

/// Keeps the builder's traits off the public type.
struct SigningKey<'a>(&'a AgentKey);

struct Signature(aws_lc_rs::signature::Signature);

impl SignatureBitStringEncoding for Signature {
    fn to_bitstring(&self) -> der::Result<BitString> {
        BitString::from_bytes(self.0.as_ref())
    }
}

impl Keypair for SigningKey<'_> {
    type VerifyingKey = PublicKey;

    fn verifying_key(&self) -> PublicKey {
        PublicKey(self.0.spki)
    }
}

impl Signer<Signature> for SigningKey<'_> {
    fn try_sign(&self, message: &[u8]) -> Result<Signature, signature::Error> {
        Ok(Signature(self.0.pair.sign(message)))
    }
}

impl DynSignatureAlgorithmIdentifier for SigningKey<'_> {
    fn signature_algorithm_identifier(&self) -> spki::Result<AlgorithmIdentifierOwned> {
        Ok(AlgorithmIdentifierOwned {
            oid: ED25519,
            parameters: None,
        })
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a key that cannot be made fails the test"
    )]

    use krishiv_platform_types::{PlatformId as _, SandboxId};
    use rustls::pki_types::PrivateKeyDer;
    use rustls::pki_types::pem::PemObject as _;
    use rustls::sign::{CertifiedKey, SingleCertAndKey};
    use rustls::{ClientConfig, ClientConnection, ServerConfig, ServerConnection};
    use uuid::Uuid;

    use super::*;
    use crate::credential::ControlKey;

    fn key(seed: u8) -> AgentKey {
        AgentKey::from_seed(&Zeroizing::new([seed; 32])).unwrap()
    }

    /// What a client that expects `expected` says about a listener with the certificate of one key that signs with
    /// another.
    fn handshake(
        expected: &AgentKey,
        certificate: &AgentKey,
        signer: &AgentKey,
    ) -> Result<(), rustls::Error> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let certificate = certificate.certificate().unwrap();
        let signer = signer.private_key().unwrap();
        let certified = CertifiedKey::new(
            vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()],
            provider.key_provider.load_private_key(
                PrivateKeyDer::from_pem_slice(signer.expose().as_bytes()).unwrap(),
            )?,
        );
        let client = ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(expected.verifier())
            .with_no_client_auth();
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified)));
        let name = ServerName::try_from("agent").unwrap();
        let mut client = ClientConnection::new(Arc::new(client), name)?;
        let mut server = ServerConnection::new(Arc::new(server))?;
        while client.is_handshaking() || server.is_handshaking() {
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut wire.as_slice()).unwrap();
            server.process_new_packets()?;
            wire.clear();
            server.write_tls(&mut wire).unwrap();
            client.read_tls(&mut wire.as_slice()).unwrap();
            client.process_new_packets()?;
        }
        Ok(())
    }

    #[test]
    fn only_the_derived_key_gets_through() {
        let (agent, other) = (key(1), key(2));
        assert_eq!(handshake(&agent, &agent, &agent), Ok(()));
        assert_eq!(
            handshake(&agent, &other, &other),
            Err(CertificateError::ApplicationVerificationFailure.into())
        );
        // Who copies the certificate of the agent does not have its key.
        assert_eq!(
            handshake(&agent, &agent, &other),
            Err(CertificateError::BadSignature.into())
        );
    }

    /// The value was computed with Python's `hmac` and `cryptography`. A change here locks `platformd` out of every
    /// running sandbox that it reaches over the network.
    #[test]
    fn the_key_is_pinned() {
        let key = ControlKey::new(&Zeroizing::new([7; 32]));
        let id = |n| SandboxId::from_uuid(Uuid::from_u128(n));
        let first = key
            .agent_key(id(0x0193_e0f2_7d1a_7c3b_8a44_5566_7788_99aa))
            .unwrap();
        let hex: String = first.spki[12..]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            hex,
            "01ddb990d3bc55304f80251b668157870b7f847dd3f931fe6c358207291de76a"
        );
        assert_ne!(first.spki, key.agent_key(id(1)).unwrap().spki);
    }

    #[test]
    fn the_certificate_is_the_same_each_time_and_prints_no_key() {
        assert_eq!(key(1).certificate().unwrap(), key(1).certificate().unwrap());
        assert_ne!(key(1).certificate().unwrap(), key(2).certificate().unwrap());
        assert_eq!(format!("{:?}", key(1)), "AgentKey(<redacted>)");
    }
}
