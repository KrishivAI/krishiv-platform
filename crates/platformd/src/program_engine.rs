// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement routes' engine (HQ1-2b): a [`ConnectEngine`] presenting `platformd`'s program certificate (role
//! `statements`, from the install authority, [`InstallAuthority::statements_certificate`]) to each member, anchored
//! at the install root, checking the member's [`server_name`]. Never plain gRPC.
//!
//! **Before the certificate exists** (no authority directory, or no install before `platformd admin init`) every
//! call is answered [`NO_ENGINE`] and nothing reaches a member, as before HQ1-2b. The first call after `init` reads
//! the certificate ([`InstallAuthority::statements_certificate`] makes the authority then) and builds the engine,
//! which is kept for the life of the process: its kept operations are one map. A certificate read that fails is
//! logged and answered [`NO_READ`] (not [`NO_ENGINE`]: one is configured, it could not be read). Until the engine
//! is built, a read that found no certificate (or failed) is not tried again for [`RETRY_AFTER`]: the calls in
//! between answer as that read did, without a store read or a log line, so the polls of many clients make one read
//! and one line in that time.
//!
//! **Renewal:** the material is asked for at each call ([`TlsSource`]), so a renewed program certificate
//! ([`StatementsCertificate`]) is presented from the next call on; a renewal that fails past the current
//! certificate's end is that call's no-answer.
//!
//! The same engine is the housekeeping's [`EngineReattach`](krishiv_platform_computes::statement_api::EngineReattach)
//! (`serve` registers it), so a process that took over another's rows asks their members with the same material.
//!
//! **Act-as (C-6):** given [`Assertions`] ([`ProgramEngine::signing`]), each call of a statement on a member of the
//! `statement` path carries the assertion the `platform` signer signs for it, naming the compute-internal listener
//! as its issuer and the program certificate's name as its actor. Before the signer is loaded or the listener is
//! bound the call carries none, and the member's catalogs refuse it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use krishiv_platform_api::internal::Program;
use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::server_name;
use krishiv_platform_computes::statement_api::{
    ActAs, AgentQuery, CancelAnswer, ConnectEngine, KEEP_EVERY, NoAnswer, PageLimits, PageRead,
    Progress, ResultTypes, StatementEngine, StatementSigner, Submission, Submitted, Target,
    TlsSource,
};
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_engine_client::flight::Named;
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_identity::authority::{
    Authority, AuthorityError, Issued, McpCertificate, ROLE_STATEMENTS, StatementsCertificate,
};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::statement::StatementAssertion;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use tokio::sync::{OnceCell, mpsc};
use uuid::Uuid;

use crate::install_authority::InstallAuthority;
use crate::log_text::log_error;
use crate::serve::log;

/// The answer while `platformd` has no program certificate to present.
pub const NO_ENGINE: &str = "no program certificate is configured for the members' engines";

/// The answer while the last read of the program certificate failed (a database or file error; the log has the
/// cause).
pub const NO_READ: &str =
    "the program certificate could not be read; the platform log has the cause";

/// The answer when the program certificate cannot be renewed past its end.
pub const NO_RENEWAL: &str = "the program certificate has ended and could not be renewed";

fn no_engine() -> NoAnswer {
    NoAnswer(NO_ENGINE.into())
}

fn no_read() -> NoAnswer {
    NoAnswer(NO_READ.into())
}

/// The material for each member from `certificate`: the install root as the trust anchor, the current program
/// certificate (renewed when due) and the member's server name.
pub fn tls_source(certificate: Arc<StatementsCertificate>) -> TlsSource {
    material_from(move |now| {
        let issued = certificate.current(now)?;
        Ok((certificate.authority(), issued))
    })
}

/// As [`tls_source`], from the certificate the MCP data tools present.
fn mcp_tls_source(certificate: Arc<McpCertificate>) -> TlsSource {
    material_from(move |now| {
        let issued = certificate.current(now)?;
        Ok((certificate.authority(), issued))
    })
}

fn material_from(
    current: impl Fn(SystemTime) -> Result<(Arc<Authority>, Issued), AuthorityError>
    + Send
    + Sync
    + 'static,
) -> TlsSource {
    Arc::new(move |member| {
        let (authority, issued) = current(SystemTime::now()).map_err(|e| {
            log("statement_engine", &format!("program certificate: {e}"));
            NoAnswer(NO_RENEWAL.into())
        })?;
        Ok(TlsMaterial {
            ca_pem: authority.root_pem().to_owned(),
            cert_pem: issued.chain_pem,
            key_pem: issued.key_pem,
            domain: server_name(MemberId(member)),
        })
    })
}

/// What act-as assertions are signed with: the `platform` signer's slot, and the issuer, the compute-internal
/// listener's root URL, set once it is bound ([`Assertions::issued_at`]). Clones share both.
#[derive(Debug, Clone)]
pub struct Assertions {
    slot: SignerSlot,
    issuer: Arc<OnceLock<Arc<str>>>,
}

impl Assertions {
    /// Over `slot`, with no issuer yet.
    #[must_use]
    pub fn new(slot: SignerSlot) -> Self {
        Self {
            slot,
            issuer: Arc::new(OnceLock::new()),
        }
    }

    /// Names `issuer` (the listener's root URL, as the exchange checks it); the first one named stays.
    pub fn issued_at(&self, issuer: Arc<str>) {
        let _ = self.issuer.set(issuer);
    }
}

/// [`Assertions`] with the actor: the name on the program certificate the engine presents.
pub(crate) struct Signing {
    pub(crate) assertions: Assertions,
    pub(crate) actor: String,
}

impl StatementSigner for Signing {
    fn assertion(
        &self,
        member_id: Uuid,
        principal: Uuid,
        groups: &[&str],
        act_as: ActAs,
    ) -> Option<String> {
        let issuer = self.assertions.issuer.get()?;
        let signer = self.assertions.slot.get()?;
        signer
            .statement_assertion(&StatementAssertion {
                issuer,
                member_id,
                principal_id: principal,
                groups,
                actor: &self.actor,
                statement_id: act_as.statement_id,
                submitted: act_as.submitted,
            })
            .inspect_err(|e| log("statement_engine", &format!("act-as assertion: {e}")))
            .ok()
    }
}

/// The statement engine over the install authority (see the module documentation).
pub struct ProgramEngine {
    authority: Option<Arc<InstallAuthority>>,
    keep_every: Duration,
    retry_after: Duration,
    assertions: Option<Assertions>,
    /// No certificate read before this (set when a read found none or failed).
    not_before: Mutex<Option<Instant>>,
    /// Whether the last certificate read failed (answered [`NO_READ`] until the next read).
    read_failed: AtomicBool,
    engine: OnceCell<ConnectEngine>,
}

/// How long a certificate read that found none, or failed, is not repeated.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

impl std::fmt::Debug for ProgramEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgramEngine")
            .field("authority", &self.authority.is_some())
            .field("built", &self.engine.initialized())
            .finish_non_exhaustive()
    }
}

impl ProgramEngine {
    /// Over `authority` (`None`: no authority directory, every call is [`NO_ENGINE`]).
    #[must_use]
    pub fn new(authority: Option<Arc<InstallAuthority>>) -> Self {
        Self::with(authority, KEEP_EVERY, RETRY_AFTER)
    }

    /// As [`ProgramEngine::new`], keeping operations every `keep_every` and reading the certificate again
    /// `retry_after` after a read that found none.
    #[must_use]
    pub fn with(
        authority: Option<Arc<InstallAuthority>>,
        keep_every: Duration,
        retry_after: Duration,
    ) -> Self {
        Self {
            authority,
            keep_every,
            retry_after,
            assertions: None,
            not_before: Mutex::new(None),
            read_failed: AtomicBool::new(false),
            engine: OnceCell::new(),
        }
    }

    /// As this engine, signing act-as assertions with `assertions` (see the module documentation).
    #[must_use]
    pub fn signing(mut self, assertions: Assertions) -> Self {
        self.assertions = Some(assertions);
        self
    }

    /// Whether a read may be made now; if so, the next one waits [`Self::retry_after`] unless this one succeeds.
    fn may_read(&self) -> bool {
        let now = Instant::now();
        let mut not_before = self
            .not_before
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if not_before.is_some_and(|t| now < t) {
            return false;
        }
        // An overflowing wait (a huge `retry_after`) is no wait rather than a panic.
        *not_before = now.checked_add(self.retry_after);
        true
    }

    /// The engine, built at the first call that finds the program certificate.
    async fn engine(&self) -> Result<&ConnectEngine, NoAnswer> {
        if let Some(engine) = self.engine.get() {
            return Ok(engine);
        }
        let Some(authority) = &self.authority else {
            return Err(no_engine());
        };
        if !self.may_read() {
            return Err(if self.read_failed.load(Ordering::Relaxed) {
                no_read()
            } else {
                no_engine()
            });
        }
        let certificate = match authority.statements_certificate().await {
            Ok(Some(certificate)) => certificate,
            Ok(None) => {
                self.read_failed.store(false, Ordering::Relaxed);
                return Err(no_engine());
            }
            Err(e) => {
                self.read_failed.store(true, Ordering::Relaxed);
                log_error("statement_engine", Some("program certificate"), &e);
                return Err(no_read());
            }
        };
        // Read with the statements certificate, so this answers from what is already kept.
        let mcp = match authority.mcp_certificate().await {
            Ok(Some(certificate)) => certificate,
            Ok(None) => return Err(no_engine()),
            Err(e) => {
                log_error("statement_engine", Some("program certificate"), &e);
                return Err(no_read());
            }
        };
        Ok(self
            .engine
            .get_or_init(|| async {
                let actor = certificate
                    .authority()
                    .program_uri(Program::Platformd, ROLE_STATEMENTS);
                let tls = tls_source(certificate);
                match &self.assertions {
                    Some(assertions) => {
                        let signing = Signing {
                            assertions: assertions.clone(),
                            actor,
                        };
                        ConnectEngine::signing(tls, Arc::new(signing), self.keep_every)
                    }
                    None => ConnectEngine::new(tls, self.keep_every),
                }
                .with_agent_tls(mcp_tls_source(mcp))
            })
            .await)
    }
}

impl StatementEngine for ProgramEngine {
    fn agent_query<'a>(
        &'a self,
        member_id: Uuid,
        address: &'a str,
        who: Named<'a>,
        sql: &'a str,
        max_bytes: usize,
        messages: mpsc::Sender<Vec<u8>>,
    ) -> Option<AgentQuery<'a>> {
        // Always `Some`: the engine built here has the agent certificate.
        Some(Box::pin(async move {
            let engine = self.engine().await?;
            match engine.agent_query(member_id, address, who, sql, max_bytes, messages) {
                Some(query) => query.await,
                None => Err(no_engine()),
            }
        }))
    }

    fn takes_writes<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async move { self.engine().await?.takes_writes(target).await })
    }

    fn submit<'a>(
        &'a self,
        submission: &'a Submission,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async move { self.engine().await?.submit(submission).await })
    }

    fn submit_load<'a>(
        &'a self,
        target: &'a Target,
        plan: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async move { self.engine().await?.submit_load(target, plan).await })
    }

    fn progress<'a>(
        &'a self,
        target: &'a Target,
        wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async move { self.engine().await?.progress(target, wait).await })
    }

    fn page<'a>(
        &'a self,
        target: &'a Target,
        cursor: Option<&'a str>,
        types: Option<&'a ResultTypes>,
        limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async move {
            self.engine()
                .await?
                .page(target, cursor, types, limits)
                .await
        })
    }

    fn release<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(engine) = self.engine().await {
                engine.release(target).await;
            }
        })
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async move { self.engine().await?.cancel(target).await })
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn target() -> Target {
        Target {
            member_id: Uuid::new_v4(),
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
            act_as: None,
        }
    }

    #[tokio::test]
    async fn without_an_authority_every_call_is_no_engine() {
        let engine = ProgramEngine::new(None);
        let target = target();
        let none = Err(no_engine());
        assert_eq!(engine.progress(&target, Duration::ZERO).await, none);
        assert_eq!(engine.cancel(&target).await.map(|_| ()), Err(no_engine()));
        engine.release(&target).await;
        assert!(!engine.engine.initialized(), "no engine is built");
    }

    #[test]
    fn the_material_is_the_program_certificate_under_the_root_for_the_members_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let now = SystemTime::now();
        let authority = Arc::new(Authority::create("install", now)?);
        let certificate = Arc::new(StatementsCertificate::new(Arc::clone(&authority), now)?);
        let source = tls_source(Arc::clone(&certificate));
        let member = Uuid::new_v4();
        let material = source(member)?;
        let issued = certificate.current(now)?;
        assert_eq!(material.ca_pem, authority.root_pem());
        assert_eq!(material.cert_pem, issued.chain_pem);
        assert_eq!(material.key_pem, issued.key_pem);
        assert_eq!(material.domain, format!("m-{member}"));
        assert_eq!(
            source(Uuid::from_u128(0x1234))?.domain,
            "m-00000000-0000-0000-0000-000000001234"
        );
        Ok(())
    }

    /// An assertion is signed once there are both a signer and an issuer, and the exchange of that issuer takes it
    /// as the statement's; the first issuer named stays.
    #[test]
    fn an_assertion_needs_the_signer_and_the_issuer_and_names_the_statement()
    -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_identity::signer::Signer;
        use krishiv_platform_identity::signer::statement::AssertedStatement;
        use krishiv_platform_identity::verifier::PlatformKeys;

        let now = SystemTime::now();
        let slot = SignerSlot::default();
        let assertions = Assertions::new(slot.clone());
        let signing = Signing {
            assertions: assertions.clone(),
            actor: "spiffe://install/platformd/statements".to_owned(),
        };
        let (member, principal, statement) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let act_as = ActAs {
            statement_id: statement,
            submitted: now - Duration::from_secs(60),
        };
        let sign = || signing.assertion(member, principal, &["krishiv-statement"], act_as);
        assert_eq!(sign(), None, "neither a signer nor an issuer");

        let dir = tempfile::tempdir()?;
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let (signer, _) = Signer::load_or_create(dir.path(), now)?;
        let keys = PlatformKeys::new();
        keys.replace([(signer.kid().to_owned(), signer.public_key())]);
        slot.put(Arc::new(signer));
        assert_eq!(sign(), None, "no issuer: the listener is not bound");

        assertions.issued_at(Arc::from("http://127.0.0.1:7400"));
        assertions.issued_at(Arc::from("http://127.0.0.1:7401"));
        let assertion = sign().ok_or("signed")?;
        assert_eq!(
            keys.verify_assertion_at(&assertion, "http://127.0.0.1:7400", now)?,
            AssertedStatement {
                member_id: member,
                principal_id: principal,
                statement_id: statement,
            }
        );
        assert!(
            keys.verify_assertion_at(&assertion, "http://127.0.0.1:7401", now)
                .is_err(),
            "the first issuer stays"
        );

        let bare = Assertions::new(SignerSlot::default());
        bare.issued_at(Arc::from("http://127.0.0.1:7400"));
        let unsigned = Signing {
            assertions: bare,
            actor: String::new(),
        };
        assert_eq!(
            unsigned.assertion(member, principal, &[], act_as),
            None,
            "no signer: not loaded yet"
        );
        Ok(())
    }

    #[test]
    fn an_overflowing_retry_wait_is_no_wait() {
        let engine = ProgramEngine::with(None, KEEP_EVERY, Duration::MAX);
        assert!(engine.may_read());
        assert!(engine.may_read(), "no wait, no panic");
        let waiting = ProgramEngine::with(None, KEEP_EVERY, Duration::from_secs(3600));
        assert!(waiting.may_read());
        assert!(!waiting.may_read());
    }
}
