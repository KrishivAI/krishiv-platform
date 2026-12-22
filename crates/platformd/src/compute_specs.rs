// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute manager's spec resolver for the `local` and `kubernetes` backends ([`PlatformSpecs`]): what a member of an
//! installed compute runs, the trust it is given and the activity the idle stop reads.
//!
//! - **The engine.** One configured binary and its version ([`MemberEngine`]): until a release catalog exists every
//!   compute's `engine_setting` resolves to it. `krishiv.server.memberId` is set only when the binary takes it
//!   ([`MemberEngine::member_id`], engine need CM-E1): an older engine refuses an unknown `krishiv.*` key at start,
//!   and the readiness probe then identifies the member by its certificate's name (below the floor; the spec's
//!   reading CS17 until CM-E1 ships).
//! - **The size.** The member row's size from the install's size list, CPU in thousandths of a core.
//! - **The trust** (CS13 (2)). A server certificate of the install authority's server key whose one DNS name is the
//!   member's [`server_name`], so every caller checks this member's certificate and no other; the client trust
//!   anchor is the program issuing certificate ([`Authority::member_trust`] for [`ROLE_STATEMENTS`], whose settings
//!   go in the engine configuration); the verification keys and the member's compute-internal token come from the
//!   [`MemberCredentials`]. The certificate is kept per member in memory and issued again when 14 days of it are
//!   left ([`RENEW_LEFT`]) or after a restart of `platformd` (the next pass then renews the member's material in
//!   place), so [`Specs::trust_version`] signs at most once per member per renewal.
//! - **No refusal causes** outside the compute row: the open edition has no admin run state and no organisation
//!   certificate.
//! - **The activity**: `ListQueries` on the member's admin port (`local`'s `backend_ref` `admin_port` at the
//!   member's host), with the program certificate.

use krishiv_platform_compute_kubernetes::backend::{self as kubernetes, ADMIN_PORT};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use krishiv_platform_computes::backend::{
    BackendError, BackendRef, COMPUTE_INTERNAL_URL, EngineArtifact, MEMBER_TOKEN_PATH, MemberId,
    MemberSize, MemberSpec, MemberToken, TrustMaterial,
};
use krishiv_platform_computes::catalog_settings::{CatalogInputs, catalog_settings};
use krishiv_platform_computes::claims::{ComputeKey, ComputeRow, MemberRow};
use krishiv_platform_computes::local::{self, server_name};
use krishiv_platform_computes::pass::{Activity, Specs};
use krishiv_platform_computes::refusal::RefusalCauses;
use krishiv_platform_computes::resource_groups;
use krishiv_platform_computes::settings::Limits;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_engine_client::{AdminClient, TlsMaterial};
use krishiv_platform_ext::storage::Prefix;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_http::internal::Program;
use krishiv_platform_identity::authority::{
    Authority, Issued, ProgramCertificate, ROLE_STATEMENTS,
};
use krishiv_platform_store::{Store, StoreError};
use serde_json::Value;

use crate::access_check::{ACCESS_CHECK, compute_name, confirmed_program};
use crate::log_text::error_text;

/// A member certificate is issued again when this much of it is left.
pub const RENEW_LEFT: Duration = Duration::from_secs(14 * 24 * 3600);

/// The engine setting that names the member (engine need CM-E1).
pub const MEMBER_ID_KEY: &str = "krishiv.server.memberId";

/// The engine every member runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberEngine {
    /// What a member runs: a binary (`local` members) or an image (`kubernetes` members).
    pub artifact: EngineArtifact,
    /// Its exact version (`compute_members.engine_version`).
    pub version: String,
    /// Whether it takes [`MEMBER_ID_KEY`] (CM-E1).
    pub member_id: bool,
    /// Whether it takes the catalog settings ([`krishiv_platform_computes::catalog_settings`]: a `token` read
    /// per request and `option.actAsUser`, engine PR #1239); an older engine refuses them at start.
    pub catalogs: bool,
    /// Whether it asks `platformd` before it opens a session ([`access_check_settings`], engine need MCP-E3,
    /// both of its PRs); an older engine refuses those settings at start.
    pub access_check: bool,
}

impl MemberEngine {
    /// The backend whose members run this engine (`computes.backend`).
    #[must_use]
    pub fn backend(&self) -> &'static str {
        match self.artifact {
            EngineArtifact::Binary(_) => local::KIND,
            EngineArtifact::Image(_) => kubernetes::KIND,
        }
    }
}

/// The platform's verification keys and the members' compute-internal tokens: the identity module's
/// signer.
pub trait MemberCredentials: Send + Sync {
    /// The verification keys a member is given (a JWKS document).
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when they cannot be read now.
    fn verification_keys(&self) -> Result<String, BackendError>;

    /// A fresh compute-internal token of member `member` of compute `key`.
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when the signer cannot sign now.
    fn member_token(&self, key: &ComputeKey, member: MemberId)
    -> Result<MemberToken, BackendError>;
}

/// What a member needs to read its workspace's catalogs through `platformd` (J6-E4;
/// [`krishiv_platform_computes::catalog_settings`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogWiring {
    /// The compute-internal listener's Iceberg root as a member reaches it (`http://127.0.0.1:<port>` and
    /// [`crate::compute_internal::ICEBERG_ROOT`], with a final `/`).
    pub iceberg_root: String,
    /// The managed storage root's folder (`KRISHIV_STORAGE_ROOT`); a workspace's managed folder is
    /// `<folder>/o/<org>/w/<ws>/`.
    pub storage_folder: PathBuf,
}

/// The spec resolver (see the module doc).
pub struct PlatformSpecs {
    engine: MemberEngine,
    sizes: SizeList,
    certificate: Arc<ProgramCertificate>,
    credentials: Arc<dyn MemberCredentials>,
    /// Each member's certificate, under the fingerprint of the server-certificate CA in its chain.
    issued: Mutex<HashMap<MemberId, (String, Issued)>>,
    /// With [`PlatformSpecs::with_catalogs`]: the store the workspace's name and catalogs are read from, and the
    /// wiring. `None`: a member declares no catalog.
    catalogs: Option<(Store, CatalogWiring)>,
}

impl std::fmt::Debug for PlatformSpecs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformSpecs")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

fn unavailable(reason: impl std::fmt::Display) -> BackendError {
    BackendError::Unavailable {
        reason: reason.to_string(),
    }
}

fn invalid(reason: impl std::fmt::Display) -> BackendError {
    BackendError::Invalid {
        reason: reason.to_string(),
    }
}

impl PlatformSpecs {
    /// A resolver running `engine` at `sizes`, with the authority and program certificate of `certificate` and the
    /// keys and tokens of `credentials`.
    #[must_use]
    pub fn new(
        engine: MemberEngine,
        sizes: SizeList,
        certificate: Arc<ProgramCertificate>,
        credentials: Arc<dyn MemberCredentials>,
    ) -> Self {
        Self {
            engine,
            sizes,
            certificate,
            credentials,
            issued: Mutex::new(HashMap::new()),
            catalogs: None,
        }
    }

    /// Members declare their workspace's catalogs ([`catalog_settings`]): read from `store` when each member's spec
    /// is made, so a member started later sees the catalogs made since.
    #[must_use]
    pub fn with_catalogs(mut self, store: Store, wiring: CatalogWiring) -> Self {
        self.catalogs = Some((store, wiring));
        self
    }

    /// The catalog settings of a member of workspace `key`, or none without [`PlatformSpecs::with_catalogs`].
    async fn catalog_config(
        &self,
        key: &ComputeKey,
    ) -> Result<Vec<(String, String)>, BackendError> {
        let Some((store, wiring)) = &self.catalogs else {
            return Ok(Vec::new());
        };
        // The text reaches the log (`compute_member_failed`): without the database's own words.
        let (workspace, catalogs) = workspace_catalogs(store, key)
            .await
            .map_err(|e| unavailable(error_text(&e)))?;
        let folder = managed_folder(&wiring.storage_folder, key);
        let made = catalog_settings(&CatalogInputs {
            iceberg_root: &wiring.iceberg_root,
            workspace_name: &workspace,
            catalogs: &catalogs,
            managed_folder: &folder,
        })
        .map_err(invalid)?;
        // The engine refuses at start an allowed root that is not an existing folder, and a workspace's folder is
        // otherwise made only by its first managed write: made here, through the folder store (no link followed).
        let prefix = Prefix::folder(&format!("o/{}/w/{}/", key.org_id, key.workspace_id))
            .map_err(invalid)?;
        FolderBackend::new(wiring.storage_folder.clone())
            .make_folder(&prefix)
            .await
            .map_err(|e| unavailable(format!("the workspace's managed folder: {e}")))?;
        // `system`, every workspace's default catalog, is reserved by the engine: left out by design, not logged.
        let skipped: Vec<&str> = made
            .skipped
            .iter()
            .map(String::as_str)
            .filter(|name| !name.eq_ignore_ascii_case("system"))
            .collect();
        if !skipped.is_empty() {
            crate::serve::log(
                "compute_catalogs_skipped",
                &format!(
                    "workspace {}: {} (names the engine cannot declare)",
                    key.workspace_id,
                    skipped.join(", ")
                ),
            );
        }
        Ok(made.settings)
    }

    fn authority(&self) -> Arc<Authority> {
        self.certificate.authority()
    }

    /// The TLS material `platformd` presents to member `member`: the program certificate, the install root as the
    /// server's anchor and the member's own name.
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when the program certificate cannot be renewed.
    pub fn member_tls(&self, member: MemberId) -> Result<TlsMaterial, BackendError> {
        program_tls(&self.certificate, member)
    }

    /// The member's server certificate, issued when there is none here, less than [`RENEW_LEFT`] of it is left or
    /// its chain carries a server-certificate CA that was renewed since.
    fn member_certificate(&self, member: MemberId) -> Result<Issued, BackendError> {
        let now = SystemTime::now();
        let authority = self.authority();
        let issuer = authority.server_ca_sha256().map_err(unavailable)?;
        let mut issued = self.issued.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((under, current)) = issued.get(&member)
            && *under == issuer
            && current
                .not_after
                .duration_since(now)
                .is_ok_and(|left| left > RENEW_LEFT)
        {
            return Ok(current.clone());
        }
        let fresh = authority
            .issue_member_server(&server_name(member), now)
            .map_err(unavailable)?;
        // A certificate past its end belongs to a member that is gone (a running one is renewed 14 days before):
        // its key is dropped here, so the map holds the members of the last 30 days at most.
        issued.retain(|_, (_, held)| held.not_after > now);
        issued.insert(member, (issuer, fresh.clone()));
        Ok(fresh)
    }

    fn trust(&self, key: &ComputeKey, member: MemberId) -> Result<TrustMaterial, BackendError> {
        let certificate = self.member_certificate(member)?;
        let anchor = self
            .authority()
            .member_trust(ROLE_STATEMENTS)
            .map_err(unavailable)?;
        Ok(TrustMaterial {
            verification_keys: self.credentials.verification_keys()?,
            certificate_pem: certificate.chain_pem,
            private_key_pem: certificate.key_pem.to_string(),
            client_ca_pem: anchor.program_ca_pem,
            member_token: self.credentials.member_token(key, member)?,
        })
    }

    /// The engine configuration of member `member` of compute `key`: the client-certificate settings of the program
    /// trust and, when the engine takes them, the member id and the session-open check. Sorted by key.
    fn engine_config(
        &self,
        key: &ComputeKey,
        member: MemberId,
    ) -> Result<Vec<(String, String)>, BackendError> {
        let anchor = self
            .authority()
            .member_trust(ROLE_STATEMENTS)
            .map_err(unavailable)?;
        let mut config = anchor.settings;
        if self.engine.member_id {
            config.push((MEMBER_ID_KEY.to_owned(), member.0.to_string()));
        }
        if self.engine.access_check {
            config.extend(access_check_settings(key));
        }
        config.sort();
        Ok(config)
    }
}

/// The settings that make a member of compute `key` ask `platformd` ([`ACCESS_CHECK`]) before it opens a session
/// (MCP-E3), all of them or none: the engine refuses at start a check without the compute's id or the token, and
/// confirmed roles without a check.
///
/// - `krishiv.compute.id`, the compute's name in its tokens' audience, which the check requires in the question.
/// - `platformd`'s own statements certificate keeps what [`Authority::member_trust`] gives it (`trustedRoles`); the
///   data plane's platform MCP certificate opens a session only when the check confirms it (`confirmedRoles`).
/// - The check's URL on the compute-internal listener and the member's own token, as a plain path.
#[must_use]
pub fn access_check_settings(key: &ComputeKey) -> Vec<(String, String)> {
    [
        (
            "krishiv.compute.id",
            compute_name(key.workspace_id, key.compute_id),
        ),
        (
            "krishiv.auth.program.trustedRoles",
            format!("{}/{ROLE_STATEMENTS}", Program::Platformd.as_str()),
        ),
        ("krishiv.auth.program.confirmedRoles", confirmed_program()),
        (
            "krishiv.platform.accessCheck.url",
            format!("{COMPUTE_INTERNAL_URL}{}", ACCESS_CHECK.path),
        ),
        (
            "krishiv.platform.accessCheck.tokenFile",
            MEMBER_TOKEN_PATH.to_owned(),
        ),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into()
}

/// A workspace's managed folder under the storage root's folder.
fn managed_folder(storage_folder: &Path, key: &ComputeKey) -> PathBuf {
    let mut folder = storage_folder
        .join("o")
        .join(key.org_id.to_string())
        .join("w")
        .join(key.workspace_id.to_string());
    // The engine compares whole path components; the final separator says the root is a folder.
    folder.push("");
    folder
}

/// The workspace's name and its live catalogs' names, read in the workspace's own transaction.
async fn workspace_catalogs(
    store: &Store,
    key: &ComputeKey,
) -> Result<(String, Vec<String>), StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let name: String = sqlx::query_scalar("SELECT name FROM workspaces WHERE id = $1")
        .bind(key.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
    let catalogs: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM catalogs WHERE workspace_id = $1 AND deleted_at IS NULL ORDER BY name",
    )
    .bind(key.workspace_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((name, catalogs))
}

/// The TLS material for `member` from the program certificate `certificate` (see [`PlatformSpecs::member_tls`]).
///
/// # Errors
/// [`BackendError::Unavailable`] when the program certificate cannot be renewed.
pub fn program_tls(
    certificate: &ProgramCertificate,
    member: MemberId,
) -> Result<TlsMaterial, BackendError> {
    let pair = certificate
        .current(SystemTime::now())
        .map_err(unavailable)?;
    Ok(TlsMaterial {
        ca_pem: certificate.authority().root_pem().to_owned(),
        cert_pem: pair.chain_pem,
        key_pem: pair.key_pem,
        domain: server_name(member),
    })
}

/// The member's admin address: its host (from `address`) and, for `kubernetes`, its Service's fixed
/// [`ADMIN_PORT`]; for `local`, the reference's `admin_port`.
pub(crate) fn admin_address(
    address: Option<&str>,
    reference: Option<&BackendRef>,
) -> Result<String, BackendError> {
    let no_address = || unavailable("the member has no address");
    let address = address.ok_or_else(no_address)?;
    if reference
        .and_then(|r| r.get("backend"))
        .and_then(Value::as_str)
        == Some(kubernetes::KIND)
    {
        let (host, _) = address.rsplit_once(':').ok_or_else(no_address)?;
        return Ok(format!("{host}:{ADMIN_PORT}"));
    }
    let ip = address
        .parse::<SocketAddr>()
        .map_err(|_| no_address())?
        .ip();
    let port = reference
        .and_then(|r| r.get("admin_port"))
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| unavailable("the member's reference has no admin port"))?;
    Ok(SocketAddr::new(ip, port).to_string())
}

impl Specs for PlatformSpecs {
    async fn member_spec(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<MemberSpec, BackendError> {
        let backend = self.engine.backend();
        if compute.backend != backend {
            return Err(invalid(format!(
                "the compute's backend is {:?}; this platformd runs {backend} members only",
                compute.backend
            )));
        }
        let size = self
            .sizes
            .get(&member.size)
            .map_err(|e| invalid(format!("size {:?}: {e}", member.size)))?;
        let id = MemberId(member.id);
        let mut engine_config = self.engine_config(key, id)?;
        engine_config.extend(self.catalog_config(key).await?);
        engine_config.sort();
        Ok(MemberSpec {
            member_id: id,
            org_id: key.org_id,
            workspace_id: key.workspace_id,
            compute_id: key.compute_id,
            owner_id: compute.owner_principal,
            size: MemberSize {
                name: size.name.clone(),
                cpu_millis: size.cpu.saturating_mul(1000),
                memory_bytes: size.memory_bytes,
            },
            engine_version: self.engine.version.clone(),
            engine: self.engine.artifact.clone(),
            spark_version: compute.spark_version.clone(),
            engine_config,
            // The compute's limits stay out of it: each one answers `pending` until the pass sets it on a member.
            resource_groups: Some(
                resource_groups::document(compute.profile, &Limits::default()).to_string(),
            ),
            environment_ref: None,
            trust: self.trust(key, id)?,
            // The pass sets it from the member row.
            run_as: None,
        })
    }

    async fn refusal_causes(&self, _key: &ComputeKey) -> Result<RefusalCauses, StoreError> {
        // No admin run state and no organisation certificate in the open edition: none holds.
        Ok(RefusalCauses {
            org_certificate_issued: true,
            ..RefusalCauses::default()
        })
    }

    async fn activity(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<Activity, BackendError> {
        let tls = self.member_tls(MemberId(member.id))?;
        let client = AdminClient::connect_lazy(
            &admin_address(member.address.as_deref(), member.backend_ref.as_ref())?,
            Some(&tls),
        )
        .map_err(unavailable)?;
        if client.busy().await.map_err(unavailable)? {
            Ok(Activity::Busy)
        } else {
            // The engine does not report its newest session yet (E-k).
            Ok(Activity::Idle {
                newest_session: None,
            })
        }
    }

    async fn wanted_engine_version(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
    ) -> Option<String> {
        Some(self.engine.version.clone())
    }

    /// The reach of the member's admin endpoint (the same call the idle poll makes). A stand-in: the test query
    /// the replace design names (`SELECT 1` and a catalog list over the statement API) comes with the router's
    /// statement path; until then a member that does not answer its admin endpoint is not switched to.
    async fn probe(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<(), BackendError> {
        self.activity(key, compute, member).await.map(|_| ())
    }

    async fn member_token(
        &self,
        key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<MemberToken, BackendError> {
        self.credentials.member_token(key, MemberId(member.id))
    }

    async fn trust_version(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<String, BackendError> {
        let certificate = self.member_certificate(MemberId(member.id))?;
        let anchor = self
            .authority()
            .member_trust(ROLE_STATEMENTS)
            .map_err(unavailable)?;
        Ok(krishiv_platform_computes::backend::trust_version(
            &self.credentials.verification_keys()?,
            &certificate.chain_pem,
            &anchor.program_ca_pem,
        ))
    }

    async fn member_trust(
        &self,
        key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<TrustMaterial, BackendError> {
        self.trust(key, MemberId(member.id))
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    #[test]
    fn a_kubernetes_members_admin_address_is_its_service_on_the_admin_port() {
        let reference = super::kubernetes::reference(super::MemberId(Uuid::from_u128(1)));
        assert_eq!(
            super::admin_address(Some("member.ns.svc:15002"), Some(&reference)).ok(),
            Some(format!("member.ns.svc:{}", super::ADMIN_PORT))
        );
    }

    #[test]
    fn the_backend_client_ca_stand_in_is_the_authority_one() {
        assert_eq!(
            krishiv_platform_computes::backend::CLIENT_CA_PATH,
            krishiv_platform_identity::authority::CLIENT_CA_PATH
        );
    }
}
