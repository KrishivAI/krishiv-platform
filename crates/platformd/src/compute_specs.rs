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
//!   anchor is the program issuing certificate. The settings in the engine configuration come from
//!   [`Authority::member_trust`] with the trust the member's row records ([`ADMIN_TRUST`] for a new row; a row without
//!   one is configured as [`AdminTrust::Both`]). The verification keys and the member's compute-internal token come
//!   from the [`MemberCredentials`]. The certificate is kept per member in memory and issued again when 14 days of it are
//!   left ([`RENEW_LEFT`]) or after a restart of `platformd` (the next pass then renews the member's material in
//!   place), so [`Specs::trust_version`] signs at most once per member per renewal.
//! - **No refusal causes** outside the compute row: the open edition has no admin run state and no organisation
//!   certificate.
//! - **The activity**: `ListQueries` on the member's admin port (`local`'s `backend_ref` `admin_port` at the
//!   member's host), with the program certificate the member takes ([`admin_tls`]).

use krishiv_platform_agent::limits::{BudgetPeriod, Limits as AgentLimits, capped, with_agents};
use krishiv_platform_api::workspace_token::compute_name;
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
use krishiv_platform_computes::catalog_settings::{
    CatalogAuth, CatalogInputs, CatalogStorage, catalog_settings, declared_names,
};
use krishiv_platform_computes::claims::{ComputeKey, ComputeRow, MemberRow};
use krishiv_platform_computes::customer_code::ActAsPath;
use krishiv_platform_computes::local::{self, server_name};
use krishiv_platform_computes::pass::{Activity, Specs};
use krishiv_platform_computes::refusal::RefusalCauses;
use krishiv_platform_computes::resource_groups::{self, MemberGroups};
use krishiv_platform_computes::settings::{Limits, Profile};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_engine_client::{AdminClient, TlsMaterial};
use krishiv_platform_ext::storage::Prefix;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_http::internal::Program;
use krishiv_platform_identity::authority::{
    AdminTrust, Authority, Issued, ListenerNames, ROLE_STATEMENTS, StatementsCertificate,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ComputeId, PlatformId as _, ServicePrincipalId, WorkspaceId};
use serde_json::Value;
use sqlx::Row as _;
use uuid::Uuid;

use crate::access_check::{ACCESS_CHECK, confirmed_program};
use crate::compute_internal::METRIC_VIEWS_ROOT;
use crate::install_authority::ProgramCertificates;
use crate::log_text::error_text;
use crate::member_storage::{MemberStorage, folder_url};
use crate::pipeline_runs::made_us;
use crate::session_grants::LIFETIME_SECONDS;
use crate::statement_exchange::open_statement;

/// A member certificate is issued again when this much of it is left.
pub const RENEW_LEFT: Duration = Duration::from_secs(14 * 24 * 3600);

/// The program certificates recorded for a new member; its engine is then configured from its row.
pub const ADMIN_TRUST: AdminTrust = AdminTrust::Both;

/// The engine setting that names the member (engine need CM-E1).
pub const MEMBER_ID_KEY: &str = "krishiv.server.memberId";

/// The engine setting that names the member's compute (engine 0.3.0, so every engine a member can run takes it): what
/// every query event calls the compute. Without it an engine writes its host's name, and records ingest refuses events
/// that name another compute.
pub const COMPUTE_ID_KEY: &str = "krishiv.compute.id";

/// The engine setting that keeps a query's rows for its next run: the default of a member's sessions, which a
/// session may change.
pub const RESULT_CACHE_KEY: &str = "krishiv.resultCache.enabled";

/// The folder of the workspace's own pipelines: a member's engine lets a caller keep a pipeline's state in a direct
/// child of it, and nowhere else without a grant on the path.
pub const MANAGED_PIPELINES_KEY: &str = "krishiv.pipeline.managedStorageRoot";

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
    /// Whether it takes the signed-assertion and delegated catalog settings (built with `oidc`; design C-6): a new
    /// member with catalogs then takes the statement path ([`ActAsPath::Statement`]).
    pub statements: bool,
    /// Whether it takes [`MANAGED_PIPELINES_KEY`] (0.4.0 or later); an older engine refuses it at start.
    pub pipelines: bool,
    /// Whether it takes a catalog's `option.metricViewsUrl` (0.4.0 or later); an older engine refuses it at start.
    pub metric_views: bool,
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
    /// The managed storage; a workspace's folder on this machine is `<local folder>/o/<org>/w/<ws>/`.
    pub storage: MemberStorage,
    /// The compute-internal listener's root as a member reaches it (`http://127.0.0.1:<port>`, no final `/`): the
    /// statement path's issuer, and the root of its keys, token and metric view routes.
    pub listener_root: String,
}

/// The spec resolver (see the module doc).
pub struct PlatformSpecs {
    engine: MemberEngine,
    sizes: SizeList,
    certificates: ProgramCertificates,
    credentials: Arc<dyn MemberCredentials>,
    /// Each member's certificate, under the fingerprint of the server-certificate CA in its chain.
    issued: Mutex<HashMap<MemberId, (String, Issued)>>,
    /// With [`PlatformSpecs::with_catalogs`]: the store the workspace's name and catalogs are read from, and the
    /// wiring. `None`: a member declares no catalog.
    catalogs: Option<(Store, CatalogWiring)>,
    /// The program-internal listener's DNS names: no member is issued a leaf named like one.
    listener_names: ListenerNames,
    /// With [`PlatformSpecs::with_groups`]: the store a compute's limits and its workspace's agents are read from, for
    /// the members' resource groups. `None`: the pass sets no group on a member.
    groups: Option<Store>,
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
    /// A resolver running `engine` at `sizes`, with the authority and program certificates of `certificates` and the
    /// keys and tokens of `credentials`.
    /// A member named like one of `listener_names` (the program-internal listener's DNS names; empty without that
    /// listener) is refused a certificate.
    #[must_use]
    pub fn new(
        engine: MemberEngine,
        sizes: SizeList,
        certificates: ProgramCertificates,
        credentials: Arc<dyn MemberCredentials>,
        listener_names: ListenerNames,
    ) -> Self {
        Self {
            engine,
            sizes,
            certificates,
            credentials,
            issued: Mutex::new(HashMap::new()),
            catalogs: None,
            listener_names,
            groups: None,
        }
    }

    /// The pass sets each compute's limits in force, and the groups of its workspace's agents, on its running members
    /// (T8 RT2-c; [`Specs::resource_groups`]): read from `store` on every pass that applies them.
    #[must_use]
    pub fn with_groups(mut self, store: Store) -> Self {
        self.groups = Some(store);
        self
    }

    /// Members declare their workspace's catalogs ([`catalog_settings`]): read from `store` when each member's spec
    /// is made, so a member started later sees the catalogs made since.
    #[must_use]
    pub fn with_catalogs(mut self, store: Store, wiring: CatalogWiring) -> Self {
        self.catalogs = Some((store, wiring));
        self
    }

    /// The catalog settings of `member` of workspace `key`, or none without [`PlatformSpecs::with_catalogs`]: by the
    /// member's act-as path, a member token or the statement assertion's exchange.
    async fn catalog_config(
        &self,
        key: &ComputeKey,
        member: &MemberRow,
    ) -> Result<Vec<(String, String)>, BackendError> {
        let Some((store, wiring)) = &self.catalogs else {
            return Ok(Vec::new());
        };
        // A member from before the statement path asks for every table as itself: it would hand one caller's key to
        // the next. It declares nothing until it is replaced.
        if matches!(wiring.storage, MemberStorage::Bucket { .. })
            && member.act_as_path == ActAsPath::MemberToken
        {
            crate::serve::log(
                "compute_catalogs_skipped",
                &format!(
                    "workspace {}, member {}: no catalogs, as its managed tables are in an object store and this \
                     member does not run each statement as its owner; restart the compute",
                    key.workspace_id, member.id
                ),
            );
            return Ok(Vec::new());
        }
        // The text reaches the log (`compute_member_failed`): without the database's own words.
        let (workspace, catalogs) = workspace_catalogs(store, key)
            .await
            .map_err(|e| unavailable(error_text(&e)))?;
        let local = wiring.storage.local_folder();
        let folder = local.map(|root| managed_folder(root, key));
        let storage = match (&wiring.storage, &folder) {
            (MemberStorage::Folder(_), Some(folder)) => CatalogStorage::Folder(folder),
            (MemberStorage::Folder(_), None) => {
                return Err(invalid("a storage root without a folder"));
            }
            (
                MemberStorage::Bucket {
                    endpoint, region, ..
                },
                folder,
            ) => CatalogStorage::Vended {
                local_folder: folder.as_deref(),
                endpoint,
                region,
            },
        };
        let metric_views_url = self.engine.metric_views.then(|| {
            format!(
                "{}{METRIC_VIEWS_ROOT}/{}",
                wiring.listener_root, key.workspace_id
            )
        });
        let made = catalog_settings(&CatalogInputs {
            iceberg_root: &wiring.iceberg_root,
            workspace_name: &workspace,
            catalogs: &catalogs,
            storage,
            auth: match member.act_as_path {
                ActAsPath::Statement => CatalogAuth::Statement {
                    listener_root: &wiring.listener_root,
                    member: member.id,
                },
                ActAsPath::MemberToken => CatalogAuth::MemberToken,
            },
            metric_views_url: metric_views_url.as_deref(),
        })
        .map_err(invalid)?;
        // The engine refuses at start an allowed root that is not an existing folder, and a workspace's folder is
        // otherwise made only by its first managed write: made here, through the folder store (no link followed).
        if let Some(root) = local {
            let prefix = Prefix::folder(&format!("o/{}/w/{}/", key.org_id, key.workspace_id))
                .map_err(invalid)?;
            FolderBackend::new(root)
                .make_folder(&prefix)
                .await
                .map_err(|e| unavailable(format!("the workspace's managed folder: {e}")))?;
        }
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
        let mut settings = made.settings;
        if let Some(root) = local.filter(|_| self.engine.pipelines) {
            settings.push((
                MANAGED_PIPELINES_KEY.to_owned(),
                crate::pipelines_mount::pipelines_folder(
                    &folder_url(root),
                    key.org_id,
                    key.workspace_id,
                ),
            ));
        }
        Ok(settings)
    }

    fn authority(&self) -> Arc<Authority> {
        self.certificates.authority()
    }

    /// The TLS material `platformd` presents on the admin service of member `member`, whose row records `trust`
    /// (see [`admin_tls`]).
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when the program certificate cannot be renewed.
    pub fn member_tls(
        &self,
        member: MemberId,
        trust: Option<AdminTrust>,
    ) -> Result<TlsMaterial, BackendError> {
        admin_tls(&self.certificates, trust, member)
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
            .issue_member_server(&server_name(member), &self.listener_names, now)
            .map_err(unavailable)?;
        // A certificate past its end belongs to a member that is gone (a running one is renewed 14 days before):
        // its key is dropped here, so the map holds the members of the last 30 days at most.
        issued.retain(|_, (_, held)| held.not_after > now);
        issued.insert(member, (issuer, fresh.clone()));
        Ok(fresh)
    }

    fn trust(&self, key: &ComputeKey, member: MemberId) -> Result<TrustMaterial, BackendError> {
        let certificate = self.member_certificate(member)?;
        Ok(TrustMaterial {
            verification_keys: self.credentials.verification_keys()?,
            certificate_pem: certificate.chain_pem,
            private_key_pem: certificate.key_pem.to_string(),
            client_ca_pem: self.authority().program_ca_pem().to_owned(),
            member_token: self.credentials.member_token(key, member)?,
        })
    }

    /// The engine configuration of member `member` of the compute `key`, whose row records `trust`: the
    /// client-certificate settings of that trust, the compute's name and, when the engine takes them, the member id and
    /// the session-open check. Sorted by key.
    ///
    /// The row may be from another release than this `platformd`, so the settings come from it and not from
    /// [`ADMIN_TRUST`]: [`admin_tls`] picks the certificate from the same record. A row without one is managed with the
    /// statements certificate, which an engine takes on its admin service under [`AdminTrust::Both`].
    fn engine_config(
        &self,
        key: &ComputeKey,
        member: MemberId,
        trust: Option<AdminTrust>,
    ) -> Result<Vec<(String, String)>, BackendError> {
        let trust = trust.unwrap_or(AdminTrust::Both);
        let mut config = self.authority().member_trust(trust).settings;
        config.push((
            COMPUTE_ID_KEY.to_owned(),
            compute_name(
                WorkspaceId::from_uuid(key.workspace_id),
                ComputeId::from_uuid(key.compute_id),
            ),
        ));
        if self.engine.member_id {
            config.push((MEMBER_ID_KEY.to_owned(), member.0.to_string()));
        }
        if self.engine.access_check {
            config.extend(access_check_settings());
        }
        config.sort();
        Ok(config)
    }
}

/// Whether a member of `profile` starts with the result cache on (`computes.md` section 8.1): dashboards and
/// editors ask the same query again, a batch job does not.
fn result_cache(profile: Profile) -> bool {
    matches!(profile, Profile::Sql)
}

/// The settings that make a member ask `platformd` ([`ACCESS_CHECK`]) before it opens a session (MCP-E3), all of them
/// or none: the engine refuses at start a check without the token, and confirmed roles without a check. The check
/// also needs the compute's name in the question, which every member has ([`COMPUTE_ID_KEY`]).
///
/// - `platformd`'s own statements certificate opens a session without a confirmation (`trustedRoles`, set here); the
///   data plane's platform MCP certificate opens one only when the check confirms it (`confirmedRoles`).
/// - The check's URL on the compute-internal listener and the member's own token, as a plain path.
#[must_use]
pub fn access_check_settings() -> Vec<(String, String)> {
    [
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

/// A workspace's managed folder under the folder `storage_folder` of this machine.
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

/// Whether the platform holds open work on the member: an open statement; one that ended in the last five minutes and
/// whose result nobody has read yet; one whose result was read in the last five minutes and has more pages; a task's
/// open session; a pipeline's update or check; a client's session. `mcp`, `lineage` and `check` statements read their
/// result before they end, and a load's append has none to read. `updated_at` is no sign of a read: the housekeeping
/// moves it on too. A client that connects to the compute itself counts by its session's grant, and by a query of its
/// own in the last ten minutes (its session keeps temporary views and settings between queries, and an engine may not
/// ask for grants). A member of a run's own compute is always at work.
const OPEN_WORK: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM console_statements WHERE member_id = $1 AND workspace_id = $2 AND ((",
    open_statement!(),
    ") OR (state = 'succeeded' AND greatest(result_read_at, finished_at) > now() - interval '5 minutes' \
           AND (page_cursor IS NOT NULL \
                OR (result_read_at IS NULL AND origin NOT IN ('mcp', 'lineage', 'check') \
                    AND NOT (origin = 'load' AND writes)))))) \
     OR EXISTS (SELECT 1 FROM task_attempts WHERE engine_member_id = $1 AND workspace_id = $2 \
                AND state = 'running' AND session_closed_at IS NULL) \
     OR EXISTS (SELECT 1 FROM updates u JOIN runs r \
                ON r.org_id = u.org_id AND r.workspace_id = u.workspace_id AND r.id = u.job_run_id \
                JOIN compute_members m \
                ON m.org_id = r.org_id AND m.workspace_id = r.workspace_id AND m.compute_id = r.compute_id \
                WHERE m.id = $1 AND u.workspace_id = $2 AND u.state IN ('resolving', 'running') \
                AND (u.compute_generation IS NULL OR u.compute_generation = ",
    made_us!("m."),
    ")) \
     OR EXISTS (SELECT 1 FROM pipeline_checks WHERE member_id = $1 AND workspace_id = $2 AND expires_at > now()) \
     OR EXISTS (SELECT 1 FROM session_grants WHERE member_id = $1 AND workspace_id = $2 AND closed_at IS NULL \
                AND renewed_at > now() - make_interval(secs => $3)) \
     OR EXISTS (SELECT 1 FROM query_history h WHERE h.member_id = $1::text AND h.workspace_id = $2 \
                AND h.ended_at > now() - interval '10 minutes' AND h.job_run_id IS NULL \
                AND NOT EXISTS (SELECT 1 FROM console_statements s WHERE s.org_id = h.org_id \
                                AND s.workspace_id = h.workspace_id AND s.member_id = $1 \
                                AND s.session_id::text = h.session_id)) \
     OR EXISTS (SELECT 1 FROM compute_members m JOIN computes c \
                ON c.org_id = m.org_id AND c.workspace_id = m.workspace_id AND c.id = m.compute_id \
                WHERE m.id = $1 AND m.workspace_id = $2 AND c.job_run_id IS NOT NULL)"
);

/// [`OPEN_WORK`] of `member`, read in its workspace's own transaction.
pub(crate) async fn has_open_work(
    store: &Store,
    key: &ComputeKey,
    member: Uuid,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let open: bool = sqlx::query_scalar(OPEN_WORK)
        .bind(member)
        .bind(key.workspace_id)
        .bind(f64::from(LIFETIME_SECONDS))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(open)
}

/// The columns of one set of agent limits, in [`AgentLimits`]'s order, under the table alias `t`.
macro_rules! limit_columns {
    ($t:literal) => {
        concat!(
            $t,
            ".max_concurrent, ",
            $t,
            ".max_queued, ",
            $t,
            ".per_query_memory_bytes, ",
            $t,
            ".agent_memory_bytes, ",
            $t,
            ".scan_budget_bytes, ",
            $t,
            ".scan_budget_period, ",
            $t,
            ".max_scan_bytes, ",
            $t,
            ".max_query_seconds, ",
            $t,
            ".max_result_rows, ",
            $t,
            ".max_result_bytes"
        )
    };
}

/// One set of agent limits as stored (an agent's own, or its workspace's defaults); a null is not set there.
type StoredLimits = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// The agent limits of `stored`. Tool-call limits are no group's, so they stay unset.
fn agent_limits(stored: StoredLimits) -> Result<AgentLimits, StoreError> {
    let (concurrent, queued, per_query, agent_memory, budget, period, scan, seconds, rows, bytes) =
        stored;
    let count = |v: Option<i64>| v.and_then(|v| u64::try_from(v).ok());
    let scan_budget_period = period
        .map(|p| {
            serde_json::from_value::<BudgetPeriod>(Value::String(p))
                .map_err(|e| StoreError::Refused(format!("agent limits: scan_budget_period: {e}")))
        })
        .transpose()?;
    Ok(AgentLimits {
        max_concurrent: count(concurrent),
        max_queued: count(queued),
        per_query_memory_bytes: count(per_query),
        agent_memory_bytes: count(agent_memory),
        scan_budget_bytes: count(budget),
        scan_budget_period,
        max_scan_bytes: count(scan),
        max_query_seconds: count(seconds),
        max_result_rows: count(rows),
        max_result_bytes: count(bytes),
        ..AgentLimits::default()
    })
}

/// The agents a compute of workspace `key` gives a group, each with the limits in force for it: the admitted ones,
/// and those removed whose last token has not ended (`leaves_at`). An agent's own limit, else the workspace's
/// default, else the platform's ([`AgentLimits::PLATFORM`]); its memory per query at most `per_query_cap`, the
/// compute's own.
async fn workspace_agents(
    conn: &mut sqlx::PgConnection,
    key: &ComputeKey,
    per_query_cap: Option<u64>,
) -> Result<Vec<(ServicePrincipalId, AgentLimits)>, StoreError> {
    let defaults: Option<StoredLimits> = sqlx::query_as(concat!(
        "SELECT ",
        limit_columns!("s"),
        " FROM workspace_agent_settings s WHERE s.org_id = $1 AND s.workspace_id = $2"
    ))
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_optional(&mut *conn)
    .await?;
    let defaults = defaults.map(agent_limits).transpose()?.unwrap_or_default();
    let rows = sqlx::query(concat!(
        "SELECT a.id, ",
        limit_columns!("l"),
        " FROM agents a \
         LEFT JOIN agent_workspace_limits l \
                ON l.org_id = a.org_id AND l.workspace_id = $2 AND l.agent_id = a.id \
         WHERE a.org_id = $1 \
           AND (EXISTS (SELECT 1 FROM role_bindings b WHERE b.org_id = a.org_id AND b.workspace_id = $2 \
                                                        AND b.principal_id = a.id) \
                OR l.leaves_at > now()) \
         ORDER BY a.id"
    ))
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut agents = Vec::with_capacity(rows.len());
    for row in rows {
        // An agent with no limits of its own has a null in every column.
        let own: StoredLimits = (
            row.try_get(1)?,
            row.try_get(2)?,
            row.try_get(3)?,
            row.try_get(4)?,
            row.try_get(5)?,
            row.try_get(6)?,
            row.try_get(7)?,
            row.try_get(8)?,
            row.try_get(9)?,
            row.try_get(10)?,
        );
        let mut limits = agent_limits(own)?.or(defaults).or(AgentLimits::PLATFORM);
        limits.per_query_memory_bytes = capped(limits.per_query_memory_bytes, per_query_cap).0;
        agents.push((ServicePrincipalId::from_uuid(row.try_get(0)?), limits));
    }
    Ok(agents)
}

/// The TLS material for the admin service of `member`, whose row records `trust`: the manager certificate when the
/// member takes it, the statements certificate for a member started before there was one (`None`). The choice is made
/// here alone, from the record: a refused call is never tried again with the other certificate.
///
/// # Errors
/// [`BackendError::Unavailable`] when the certificate cannot be renewed.
pub fn admin_tls(
    certificates: &ProgramCertificates,
    trust: Option<AdminTrust>,
    member: MemberId,
) -> Result<TlsMaterial, BackendError> {
    match trust {
        None => return program_tls(&certificates.statements, member),
        Some(AdminTrust::Both | AdminTrust::Manager) => {}
    }
    let pair = certificates
        .manager
        .current(SystemTime::now())
        .map_err(unavailable)?;
    Ok(TlsMaterial {
        ca_pem: certificates.manager.authority().root_pem().to_owned(),
        cert_pem: pair.chain_pem,
        key_pem: pair.key_pem,
        domain: server_name(member),
    })
}

/// The TLS material for `member` from the statements certificate `certificate`: the install root as the server's
/// anchor and the member's own name.
///
/// # Errors
/// [`BackendError::Unavailable`] when the certificate cannot be renewed.
pub fn program_tls(
    certificate: &StatementsCertificate,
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
        let mut engine_config = self.engine_config(key, id, member.admin_trust)?;
        engine_config.extend(self.catalog_config(key, member).await?);
        engine_config.push((
            RESULT_CACHE_KEY.to_owned(),
            result_cache(compute.profile).to_string(),
        ));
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

    /// The statement path when the engine takes it and members declare catalogs; else the member token.
    fn act_as_path(&self) -> ActAsPath {
        if self.engine.statements && self.catalogs.is_some() {
            ActAsPath::Statement
        } else {
            ActAsPath::MemberToken
        }
    }

    fn admin_trust(&self) -> Option<AdminTrust> {
        Some(ADMIN_TRUST)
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
        let tls = self.member_tls(MemberId(member.id), member.admin_trust)?;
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

    async fn wanted_catalogs(&self, key: &ComputeKey) -> Result<Option<Vec<String>>, BackendError> {
        let Some((store, _)) = &self.catalogs else {
            return Ok(None);
        };
        let (_, catalogs) = workspace_catalogs(store, key)
            .await
            .map_err(|e| unavailable(error_text(&e)))?;
        Ok(Some(declared_names(&catalogs)))
    }

    async fn open_work(&self, key: &ComputeKey, member: &MemberRow) -> Result<bool, BackendError> {
        let Some((store, _)) = &self.catalogs else {
            return Ok(true);
        };
        has_open_work(store, key, member.id)
            .await
            .map_err(|e| unavailable(error_text(&e)))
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
        Ok(krishiv_platform_computes::backend::trust_version(
            &self.credentials.verification_keys()?,
            &certificate.chain_pem,
            self.authority().program_ca_pem(),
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

    async fn resource_groups(
        &self,
        key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
    ) -> Result<Option<MemberGroups>, BackendError> {
        let Some(store) = &self.groups else {
            return Ok(None);
        };
        // The text reaches the log: without the database's own words.
        let read = async {
            let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
            let Some((document, limits)) =
                resource_groups::compute_document(&mut tx, key, member.engine_version.as_deref())
                    .await?
            else {
                tx.commit().await?;
                return Ok(None);
            };
            let agents = workspace_agents(&mut tx, key, limits.memory_per_query_bytes).await?;
            tx.commit().await?;
            Ok::<_, StoreError>(Some((document, agents)))
        };
        let Some((document, agents)) = read.await.map_err(|e| unavailable(error_text(&e)))? else {
            return Ok(None);
        };
        let limits_version = resource_groups::version(&document);
        let document = with_agents(document, resource_groups::ROOT, &agents).map_err(invalid)?;
        Ok(Some(MemberGroups {
            document,
            limits_version,
        }))
    }

    async fn apply_groups(
        &self,
        _key: &ComputeKey,
        _compute: &ComputeRow,
        member: &MemberRow,
        document: &Value,
    ) -> Result<(), BackendError> {
        let tls = self.member_tls(MemberId(member.id), member.admin_trust)?;
        let client = AdminClient::connect_lazy(
            &admin_address(member.address.as_deref(), member.backend_ref.as_ref())?,
            Some(&tls),
        )
        .map_err(unavailable)?;
        let held = client.resource_groups().await.map_err(unavailable)?;
        if resource_groups::in_force(&held.document, document) {
            return Ok(());
        }
        // One change per content held and content wanted: a repeat after a lost answer is the same change.
        let request_id = format!("{}-{}", held.etag, resource_groups::version(document));
        client
            .replace_resource_groups(&document.to_string(), &held.etag, &request_id)
            .await
            .map_err(unavailable)?;
        Ok(())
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

    #[test]
    fn the_statement_settings_name_the_routes_audiences_the_platform_uses() {
        use krishiv_platform_computes::catalog_settings as settings;
        assert_eq!(
            settings::STATEMENT_ROOT,
            crate::statement_exchange::STATEMENT_ROOT
        );
        assert_eq!(
            settings::COMPUTE_INTERNAL_AUDIENCE,
            krishiv_platform_http::internal::COMPUTE_INTERNAL_AUDIENCE
        );
        let member = Uuid::from_u128(7);
        assert_eq!(
            settings::member_audience(member),
            krishiv_platform_identity::signer::statement::member_audience(member)
        );
    }
}
