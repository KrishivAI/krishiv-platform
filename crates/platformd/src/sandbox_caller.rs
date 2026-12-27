// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The certificate that the sandbox manager shows to the agents it reaches over TCP.
//!
//! An agent takes a caller whose certificate comes from the install's program issuing certificate and whose one URI name
//! is the manager's: role [`ROLE_SANDBOX_CONTROL`], and no other role of `platformd`. The certificate is a short-lived
//! one that renews itself ([`ProgramCertificate`]). It is issued from the authority that the install's certificate
//! for managing members holds, so a renewal of the issuing certificates, which changes that one, reaches this one at its
//! next use. A renewed issuing certificate keeps its key and its subject, so an agent started with the old one takes
//! both.
//!
//! When there is no valid certificate none is shown, and the agent refuses the connection.

use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use krishiv_platform_http::internal::Program;
use krishiv_platform_identity::authority::{
    AuthorityError, ManagerCertificate, ProgramCertificate, ROLE_SANDBOX_CONTROL,
};
use rustls::SignatureScheme;
use rustls::client::ResolvesClientCert;
use rustls::crypto::aws_lc_rs::sign::any_supported_type;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;

use crate::serve::log;

/// The manager's certificate, as rustls asks for it at each connection.
pub struct SandboxCaller {
    /// The certificate of the statement routes: it holds the install's current authority.
    shared: Arc<ManagerCertificate>,
    own: ProgramCertificate,
}

impl fmt::Debug for SandboxCaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxCaller").finish_non_exhaustive()
    }
}

impl SandboxCaller {
    /// The manager's certificate, from the authority that `shared` holds now and later.
    ///
    /// # Errors
    /// [`AuthorityError`] when the first certificate cannot be issued.
    pub fn new(shared: Arc<ManagerCertificate>, now: SystemTime) -> Result<Self, AuthorityError> {
        let own = ProgramCertificate::new(shared.authority(), ROLE_SANDBOX_CONTROL, now)?;
        Ok(Self { shared, own })
    }

    /// What an agent is told to trust: the issuing certificate, as PEM.
    #[must_use]
    pub fn ca_pem(&self) -> String {
        self.shared.authority().program_ca_pem().to_owned()
    }

    /// What an agent is told to look for: the one URI name in the manager's certificate.
    #[must_use]
    pub fn name(&self) -> String {
        self.shared
            .authority()
            .program_uri(Program::Platformd, ROLE_SANDBOX_CONTROL)
    }

    /// The certificate to show at `now`.
    fn pair(&self, now: SystemTime) -> Result<CertifiedKey, String> {
        let authority = self.shared.authority();
        if !Arc::ptr_eq(&authority, &self.own.authority())
            && let Err(e) = self.own.adopt(authority, now)
        {
            // The held certificate may still be valid, and the next connection tries again.
            log(
                "sandbox_caller",
                &format!("the renewed authority was not taken: {e}"),
            );
        }
        let issued = self.own.current(now).map_err(|e| e.to_string())?;
        let chain: Result<Vec<_>, _> =
            CertificateDer::pem_slice_iter(issued.chain_pem.as_bytes()).collect();
        let chain = chain.map_err(|_| "its certificate cannot be read".to_owned())?;
        let key = PrivateKeyDer::from_pem_slice(issued.key_pem.as_bytes())
            .map_err(|_| "its key cannot be read".to_owned())?;
        let key = any_supported_type(&key).map_err(|_| "its key cannot be used".to_owned())?;
        Ok(CertifiedKey::new(chain, key))
    }
}

impl ResolvesClientCert for SandboxCaller {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        match self.pair(SystemTime::now()) {
            Ok(pair) => Some(Arc::new(pair)),
            Err(e) => {
                log("sandbox_caller", &format!("no certificate to show: {e}"));
                None
            }
        }
    }

    fn has_certs(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use krishiv_platform_identity::authority::{
        Authority, ISSUER_LIFE, LOCK_WAIT, ROLE_STATEMENTS,
    };
    use rustls::RootCertStore;
    use rustls::crypto::aws_lc_rs::default_provider;
    use rustls::pki_types::UnixTime;
    use rustls::server::WebPkiClientVerifier;
    use uuid::Uuid;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    /// An install's authority in a directory of its own, removed at the end.
    struct Install {
        dir: PathBuf,
        id: String,
        shared: Arc<ManagerCertificate>,
    }

    impl Install {
        fn new(now: SystemTime) -> Result<Self, Box<dyn std::error::Error>> {
            let id = Uuid::new_v4().to_string();
            // A test directory with a fresh UUID in its name.
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let dir = std::env::temp_dir().join(format!("krishiv-sandbox-caller-{id}"));
            let (authority, _) = Authority::load_or_create(&dir, &id, now)?;
            let shared = ManagerCertificate::new(Arc::new(authority), now)?;
            Ok(Self {
                dir,
                id,
                shared: Arc::new(shared),
            })
        }
    }

    impl Drop for Install {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Whether an agent that trusts `ca` takes the caller's certificate at `now`.
    fn taken(
        ca: &str,
        pair: &CertifiedKey,
        now: SystemTime,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_slice(ca.as_bytes())?)?;
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(default_provider()),
        )
        .build()?;
        let now = UnixTime::since_unix_epoch(now.duration_since(SystemTime::UNIX_EPOCH)?);
        let (leaf, rest) = pair.cert.split_first().ok_or("no certificate")?;
        Ok(verifier.verify_client_cert(leaf, rest, now).is_ok())
    }

    /// Whether the leaf holds `name`, which DER keeps as its plain bytes.
    fn holds(pair: &CertifiedKey, name: &str) -> bool {
        pair.cert.first().is_some_and(|leaf| {
            leaf.as_ref()
                .windows(name.len())
                .any(|part| part == name.as_bytes())
        })
    }

    #[test]
    fn an_agent_takes_the_managers_name_from_its_own_install_only() -> TestResult {
        let now = SystemTime::now();
        let (one, other) = (Install::new(now)?, Install::new(now)?);
        let caller = SandboxCaller::new(Arc::clone(&one.shared), now)?;
        assert_eq!(
            caller.name(),
            format!("spiffe://{}/platformd/sandbox-control", one.id)
        );
        let pair = caller.resolve(&[], &[]).ok_or("no certificate")?;
        assert!(holds(&pair, &caller.name()));
        assert!(!holds(
            &pair,
            &one.shared
                .authority()
                .program_uri(Program::Platformd, ROLE_STATEMENTS)
        ));
        assert!(taken(&caller.ca_pem(), &pair, now)?);
        assert!(!taken(
            other.shared.authority().program_ca_pem(),
            &pair,
            now
        )?);
        Ok(())
    }

    #[test]
    fn a_renewed_authority_is_taken_and_agents_of_before_still_take_the_caller() -> TestResult {
        let start = SystemTime::now();
        let install = Install::new(start)?;
        let caller = SandboxCaller::new(Arc::clone(&install.shared), start)?;
        let old = caller.ca_pem();
        let later = start + ISSUER_LIFE - DAY;
        let root = install.shared.authority().root_sha256()?;
        let (renewed, made) = Authority::renew(&install.dir, &install.id, &root, later, LOCK_WAIT)?;
        assert!(made.is_some(), "it was due");
        install.shared.adopt(Arc::new(renewed), later)?;
        assert_ne!(caller.ca_pem(), old);

        // Past the end of the first issuing certificate, which could issue nothing now.
        let after = start + ISSUER_LIFE + DAY;
        let pair = caller.pair(after)?;
        assert!(taken(&caller.ca_pem(), &pair, after)?);
        assert!(taken(&old, &pair, after)?, "the same key and subject");
        Ok(())
    }

    #[test]
    fn without_a_valid_certificate_none_is_shown() -> TestResult {
        // The authority ended before now and nobody renewed it.
        let start = SystemTime::now() - ISSUER_LIFE - DAY;
        let install = Install::new(start)?;
        let caller = SandboxCaller::new(Arc::clone(&install.shared), start)?;
        assert!(caller.pair(start).is_ok());
        assert!(caller.resolve(&[], &[]).is_none());
        Ok(())
    }
}
