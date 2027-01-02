// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the sandbox manager asks the rest of the platform: [`OwnerRights`], whether the owner of a sandbox may still
//! have it, [`StoredSettings`], the workspace's settings it starts with, and [`SignerTokens`], the workspace tokens
//! its agent holds.
//!
//! **Fail closed.** A question the store cannot answer is "not decided" and never "yes": a new sandbox does not
//! start, and a running one keeps the files it has until they expire.

use std::fmt;
use std::sync::Arc;

use jiff::Timestamp;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::sandboxes::{RequestedBy, SandboxKey};
use krishiv_platform_api::workspace_token::{JobAttempt, SandboxRun, Subject};
use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_computes::compute_api::{ComputeAccess, Privilege};
use krishiv_platform_computes::statement_api::RunDecision;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::SandboxIdentity;
use krishiv_platform_sandbox_backend::Profile;
use krishiv_platform_sandboxes::identity::Owners;
use krishiv_platform_sandboxes::identity::{Tokens, WorkspaceToken};
use krishiv_platform_sandboxes::network::WorkspaceNetwork;
use krishiv_platform_sandboxes::row::Row;
use krishiv_platform_sandboxes::seams::{
    IdentityError, SeamFuture, Settings, SettingsUnavailable, WorkspaceSettings,
};
use krishiv_platform_sandboxes::store::SessionLimits;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_tenancy::sandbox_settings::{SandboxSettingsError, sandbox_settings};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, OrgId, PlatformId, WorkspaceId};
use krishiv_sandbox_protocol::Sensitive;
use uuid::Uuid;

use crate::computes_mount::RoleComputes;
use crate::statement_access::DecisionStatements;

/// How many sessions may live at once: of one principal in the organization, and of one workspace.
const SESSIONS: SessionLimits = SessionLimits {
    owner: 5,
    workspace: 100,
};

/// The rights of the owner of a sandbox, read from the store each time.
///
/// The owner must be active and still in the workspace, an organization admin too. The owner of a session that has a compute must also still hold
/// `USE` on it, and the owner of a task `RUN`, as the placement of its run asked: on the compute it has **now**, as a
/// right lost on an earlier one ends nothing.
pub(crate) struct OwnerRights {
    store: Store,
    check: RoleCheck,
    runs: DecisionStatements,
    computes: Arc<dyn ComputeAccess>,
}

impl fmt::Debug for OwnerRights {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerRights")
            .field("check", &self.check)
            .finish_non_exhaustive()
    }
}

impl OwnerRights {
    /// The rights `store` has.
    pub(crate) fn new(store: &Store, clock: Arc<dyn Clock>) -> Self {
        Self {
            store: store.clone(),
            runs: DecisionStatements::new(store.clone(), clock),
            check: RoleCheck::new(store.clone()),
            computes: Arc::new(RoleComputes::new(store.clone())),
        }
    }

    async fn decide(
        &self,
        key: &SandboxKey,
        owner: Uuid,
        profile: Profile,
        compute: Option<ComputeId>,
    ) -> Result<(), IdentityError> {
        let workspace = key.workspace.as_uuid();
        let caller = Caller {
            org_id: key.org.as_uuid(),
            principal_id: owner,
        };
        // Asked first, and not as a part of the rights below: those count an organization admin into every workspace.
        match self.check.belongs(&caller, workspace).await {
            Ok(true) => {}
            Ok(false) => return Err(IdentityError::Refused),
            Err(error) => return Err(undecided(&store_cause(&error))),
        }
        let Some(compute) = compute else {
            return Ok(());
        };
        let may = match profile {
            Profile::Session => self
                .computes
                .privileges(&caller, workspace, compute.as_uuid())
                .await
                .map(|held| held.contains(&Privilege::Use)),
            Profile::Task => self.task_may_run(&caller, workspace, compute).await,
        };
        match may {
            Ok(true) => Ok(()),
            Ok(false) => Err(IdentityError::Refused),
            Err(error) => Err(match error.cause() {
                Some(cause) => undecided(cause),
                None => undecided(&Cause::new("the rights on the compute cannot be read")),
            }),
        }
    }

    /// What the placement of the task's run asked, asked again: `RUN` in the workspace for a compute that was made for
    /// the run, as the run-as person owns that one whatever their role, and `RUN` on any other. Never on a compute
    /// that is deleted.
    async fn task_may_run(
        &self,
        caller: &Caller,
        workspace: Uuid,
        compute: ComputeId,
    ) -> Result<bool, ApiError> {
        let kind = live_kind(&self.store, caller.org_id, workspace, compute)
            .await
            .map_err(|error| {
                ApiError::new(ErrorCode::Internal, "the compute cannot be read")
                    .with_cause(store_cause(&error))
            })?;
        match kind.as_deref() {
            None => Ok(false),
            Some("job") => self.runs.runs_in(caller, workspace).await,
            Some(_) => {
                let answer = self
                    .runs
                    .may_run(caller, workspace, compute.as_uuid())
                    .await?;
                Ok(matches!(answer, RunDecision::Allowed { .. }))
            }
        }
    }
}

/// The kind of a compute that is not deleted.
async fn live_kind(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    compute: ComputeId,
) -> Result<Option<String>, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let kind = sqlx::query_scalar(
        "SELECT kind FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
    )
    .bind(org)
    .bind(workspace)
    .bind(compute.as_uuid())
    .fetch_optional(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(kind)
}

fn undecided(cause: &Cause) -> IdentityError {
    IdentityError::Unavailable(cause.as_str().to_owned())
}

impl Owners for OwnerRights {
    fn may_run<'a>(
        &'a self,
        sandbox: &'a Row,
        _by: &'a RequestedBy,
    ) -> SeamFuture<'a, (), IdentityError> {
        Box::pin(self.decide(
            &sandbox.key,
            sandbox.owner,
            sandbox.profile,
            sandbox.compute,
        ))
    }
}

/// The sandbox settings the workspace's admins keep.
#[derive(Debug)]
pub(crate) struct StoredSettings {
    store: Store,
}

impl StoredSettings {
    /// The settings in `store`.
    pub(crate) const fn new(store: Store) -> Self {
        Self { store }
    }
}

impl Settings for StoredSettings {
    fn workspace<'a>(
        &'a self,
        org: OrgId,
        workspace: WorkspaceId,
        _requested_by: &'a RequestedBy,
    ) -> SeamFuture<'a, WorkspaceSettings, SettingsUnavailable> {
        Box::pin(async move {
            let set = sandbox_settings(&self.store, org.as_uuid(), workspace.as_uuid())
                .await
                .map_err(|error| SettingsUnavailable(settings_cause(error)))?;
            Ok(WorkspaceSettings {
                network: if set.internet {
                    WorkspaceNetwork::Open
                } else {
                    WorkspaceNetwork::Allowlist(set.hosts)
                },
                // No setting lists package hosts yet.
                package_hosts: std::collections::BTreeSet::new(),
                // No setting names an image yet: the backend's own.
                image: None,
                min_isolation: set.min_isolation,
                idle_limit: Some(set.session_idle),
                limits: SESSIONS,
            })
        })
    }
}

fn settings_cause(error: SandboxSettingsError) -> Cause {
    match error {
        SandboxSettingsError::Store(error) => store_cause(&error),
        SandboxSettingsError::Sql(error) => store_cause(&StoreError::Database(error)),
        SandboxSettingsError::Value(key) => {
            Cause::new("a value this version cannot read in the setting ").words(key)
        }
    }
}

/// Workspace tokens for sandboxes, signed by the signer `serve` already mints compute tokens with.
pub(crate) struct SignerTokens(pub(crate) SignerSlot);

impl Tokens for SignerTokens {
    fn workspace_token<'a>(
        &'a self,
        sandbox: &'a Row,
        by: &'a RequestedBy,
        now: Timestamp,
    ) -> SeamFuture<'a, WorkspaceToken, IdentityError> {
        Box::pin(async move {
            let run = match by {
                RequestedBy::Notebook(_) => SandboxRun::Session,
                RequestedBy::Run {
                    job,
                    run,
                    task,
                    repair_pass,
                    attempt,
                } => SandboxRun::Task(JobAttempt {
                    job_id: job.as_uuid(),
                    job_run_id: run.as_uuid(),
                    task_key: task.clone(),
                    task_repair_pass: *repair_pass,
                    task_attempt: *attempt,
                }),
                // A route's token is that of a run of its task.
                RequestedBy::Route { attempt, .. } => SandboxRun::Task(JobAttempt {
                    job_id: attempt.job.as_uuid(),
                    job_run_id: attempt.run.as_uuid(),
                    task_key: attempt.task.clone(),
                    task_repair_pass: attempt.repair_pass,
                    task_attempt: attempt.attempt,
                }),
                RequestedBy::Ingest { .. } => {
                    return Err(IdentityError::Unavailable(
                        "an ingest takes no token of the platform".to_owned(),
                    ));
                }
                // Its token names a working copy and a remote, which `git_sandbox_token` signs.
                RequestedBy::GitOperation { .. } => {
                    return Err(IdentityError::Unavailable(
                        "a Git sandbox takes no workspace token".to_owned(),
                    ));
                }
            };
            let Some(compute) = sandbox.compute else {
                return Err(IdentityError::Unavailable(
                    "the sandbox has no compute".to_owned(),
                ));
            };
            let Some(signer) = self.0.get() else {
                return Err(IdentityError::Unavailable(
                    "the platform signer is not loaded".to_owned(),
                ));
            };
            let subject = Subject {
                org_id: sandbox.key.org.as_uuid(),
                workspace_id: sandbox.key.workspace,
                principal_id: sandbox.owner,
            };
            let identity =
                SandboxIdentity::new(subject, compute.as_uuid(), sandbox.key.id.as_uuid(), run);
            let minted = signer.sandbox_token(identity, now.into()).map_err(|e| {
                IdentityError::Unavailable(format!("the token was not signed: {e}"))
            })?;
            Ok(WorkspaceToken {
                text: Sensitive::new(minted.token.expose()),
                expires_at: minted.expires_at,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    use krishiv_platform_api::sandboxes::{SandboxState, TaskAttempt};
    use krishiv_platform_computes::compute_api::ComputePrincipal;
    use krishiv_platform_computes::start::Outside;
    use krishiv_platform_identity::signer::Signer;
    use krishiv_platform_sandbox_backend::{AllowedHost, Isolation, SandboxSize};
    use krishiv_platform_store::queue::housekeeping::BoxFuture;
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::clock::SystemClock;
    use krishiv_platform_types::{JobId, RunId, SandboxId};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    /// A workspace with the member `asha`.
    struct World {
        db: TestDb,
        key: SandboxKey,
        asha: Uuid,
    }

    async fn world() -> Result<World, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let [org, ws, asha, id] = std::array::from_fn(|_| Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
        )
        .bind(org)
        .bind(asha)
        .execute(&mut *tx)
        .await?;
        let label = format!("l{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let w = World {
            db,
            key: SandboxKey {
                org: OrgId::from_uuid(org),
                workspace: WorkspaceId::from_uuid(ws),
                id: SandboxId::from_uuid(id),
            },
            asha,
        };
        w.run("INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)")
            .await?;
        Ok(w)
    }

    impl World {
        /// Runs `sql` in the workspace with the organization, the workspace and asha.
        async fn run(&self, sql: &'static str) -> TestResult {
            let (org, ws) = (self.key.org.as_uuid(), self.key.workspace.as_uuid());
            let mut tx = self.db.store.workspace(org, ws).await?;
            let done = sqlx::query(sql)
                .bind(org)
                .bind(ws)
                .bind(self.asha)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            assert_eq!(done.rows_affected(), 1, "{sql}");
            Ok(())
        }

        async fn set(&self, key: &str, value: &str) -> TestResult {
            let (org, ws) = (self.key.org.as_uuid(), self.key.workspace.as_uuid());
            let mut tx = self.db.store.workspace(org, ws).await?;
            sqlx::query(
                "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version) VALUES ($1, $2, $3, $4, 1)",
            )
            .bind(org)
            .bind(ws)
            .bind(key)
            .bind(value)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }

        async fn settings(&self) -> Result<WorkspaceSettings, SettingsUnavailable> {
            StoredSettings::new(self.db.store.clone())
                .workspace(
                    self.key.org,
                    self.key.workspace,
                    &RequestedBy::Notebook(Uuid::nil()),
                )
                .await
        }
    }

    /// Computes on which the caller holds what `answer` says.
    struct Computes(fn(Uuid) -> Result<Vec<Privilege>, ApiError>);

    impl ComputeAccess for Computes {
        fn name_key(&self, name: &str) -> String {
            name.to_owned()
        }

        fn privileges<'a>(
            &'a self,
            _: &'a Caller,
            _: Uuid,
            compute: Uuid,
        ) -> BoxFuture<'a, Result<Vec<Privilege>, ApiError>> {
            Box::pin(async move { (self.0)(compute) })
        }

        fn principal(&self, _: Uuid, _: Uuid) -> BoxFuture<'_, Result<ComputePrincipal, ApiError>> {
            Box::pin(async { Err(not_asked()) })
        }

        fn agents<'a>(
            &'a self,
            _: Uuid,
            _: &'a [Uuid],
        ) -> BoxFuture<'a, Result<std::collections::HashSet<Uuid>, ApiError>> {
            Box::pin(async { Err(not_asked()) })
        }

        fn outside<'a>(&'a self, _: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>> {
            Box::pin(async { Err(not_asked()) })
        }
    }

    fn not_asked() -> ApiError {
        ApiError::new(ErrorCode::Internal, "the owner's rights do not ask this")
    }

    #[tokio::test]
    async fn an_owner_who_left_or_was_deactivated_has_no_sandbox_any_more() -> TestResult {
        let compute = Some(ComputeId::from_uuid(Uuid::new_v4()));
        for end in [
            "DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
            "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND $2::uuid IS NOT NULL AND id = $3",
        ] {
            let w = world().await?;
            let owners = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
            let cases = [
                (Profile::Session, compute),
                (Profile::Session, None),
                (Profile::Task, None),
            ];
            for (profile, compute) in cases {
                let may = owners.decide(&w.key, w.asha, profile, compute).await;
                assert_eq!(may, Ok(()), "{profile:?} {compute:?}");
            }
            w.run(end).await?;
            for (profile, compute) in cases {
                let may = owners.decide(&w.key, w.asha, profile, compute).await;
                assert_eq!(may, Err(IdentityError::Refused), "{profile:?} {end}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_session_needs_use_on_the_compute_it_has_now() -> TestResult {
        let w = world().await?;
        let mut owners = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
        // `USE` on the compute of the nil id, and nothing on any other.
        owners.computes = Arc::new(Computes(|compute| {
            Ok(match compute.as_u128() {
                0 => vec![Privilege::Use],
                _ => Vec::new(),
            })
        }));
        let [kept, lost] = [Uuid::nil(), Uuid::max()].map(|id| Some(ComputeId::from_uuid(id)));
        for (compute, may) in [
            (kept, Ok(())),
            (lost, Err(IdentityError::Refused)),
            (None, Ok(())),
        ] {
            let got = owners
                .decide(&w.key, w.asha, Profile::Session, compute)
                .await;
            assert_eq!(got, may, "{compute:?}");
        }
        owners.computes = Arc::new(Computes(|_| {
            Err(ApiError::new(ErrorCode::Internal, "no").with_cause(Cause::new("a timeout")))
        }));
        assert_eq!(
            owners.decide(&w.key, w.asha, Profile::Session, kept).await,
            Err(IdentityError::Unavailable("a timeout".to_owned())),
            "no answer is neither a yes nor a no"
        );
        Ok(())
    }

    const SHARED: &str = "00000000-0000-0000-0000-000000000001";
    const OWN: &str = "00000000-0000-0000-0000-000000000002";

    impl World {
        /// Adds a compute of somebody else ([`SHARED`]) and one made for a run of asha ([`OWN`]), which asha owns.
        async fn computes(&self) -> TestResult {
            self.run(
                "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, \
                                       profile, backend, spark_version, owner_principal, created_by) \
                 SELECT $1, $2, '00000000-0000-0000-0000-000000000001', 's', 's', 'aaaaaaaaaaaaaaaaaaaaaaaaaa', \
                        'shared', 'S', 'sql', 'local', '4.1', gen_random_uuid(), $3",
            )
            .await?;
            self.run(
                "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, \
                                       profile, backend, spark_version, owner_principal, created_by, job_run_id) \
                 VALUES ($1, $2, '00000000-0000-0000-0000-000000000002', 'j', 'j', 'bbbbbbbbbbbbbbbbbbbbbbbbbb', \
                         'job', 'S', 'batch', 'local', '4.1', $3, $3, gen_random_uuid())",
            )
            .await
        }

        /// Whether a task of asha may go on, on the compute `id`.
        async fn task(&self, id: &str) -> Result<Result<(), IdentityError>, Box<dyn Error>> {
            let compute = Some(ComputeId::from_uuid(id.parse()?));
            Ok(OwnerRights::new(&self.db.store, Arc::new(SystemClock))
                .decide(&self.key, self.asha, Profile::Task, compute)
                .await)
        }

        /// Gives asha `RUN` in the whole workspace by a role.
        async fn viewer(&self) -> TestResult {
            self.run(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, $3, 'viewer', $3)",
            )
            .await
        }
    }

    #[tokio::test]
    async fn a_task_goes_on_while_its_owner_holds_run_on_the_shared_compute() -> TestResult {
        let w = world().await?;
        w.computes().await?;
        assert_eq!(
            w.task(SHARED).await?,
            Err(IdentityError::Refused),
            "no grant"
        );
        w.run(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'compute', '00000000-0000-0000-0000-000000000001', 'RUN', '', $3, $3)",
        )
        .await?;
        assert_eq!(w.task(SHARED).await?, Ok(()));
        // The grant is on that compute only, and a run's own compute asks for the workspace's.
        assert_eq!(w.task(OWN).await?, Err(IdentityError::Refused));
        w.run("DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND grantee_id = $3")
            .await?;
        assert_eq!(
            w.task(SHARED).await?,
            Err(IdentityError::Refused),
            "taken away"
        );
        Ok(())
    }

    /// The compute made for a run is the run-as person's own, and that alone gives them no `RUN`.
    #[tokio::test]
    async fn a_task_on_its_runs_own_compute_needs_run_in_the_workspace() -> TestResult {
        let w = world().await?;
        w.computes().await?;
        w.viewer().await?;
        assert_eq!(w.task(OWN).await?, Ok(()));
        w.run(
            "DELETE FROM role_bindings WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
        )
        .await?;
        assert_eq!(
            w.task(OWN).await?,
            Err(IdentityError::Refused),
            "taken away"
        );
        let member = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
        assert_eq!(
            member.decide(&w.key, w.asha, Profile::Task, None).await,
            Ok(()),
            "still a member"
        );
        Ok(())
    }

    /// The workspace is left, whatever else the person still has there: the compute itself, or a team's grants.
    #[tokio::test]
    async fn an_organization_admin_who_left_the_workspace_has_no_sandbox_any_more() -> TestResult {
        const OWNS: &[&str] = &[
            "UPDATE computes SET owner_principal = $3 WHERE org_id = $1 AND workspace_id = $2 AND kind = 'shared'",
        ];
        const TEAM: [&str; 2] = [
            "INSERT INTO principals (org_id, id, kind, name, name_key) \
             SELECT $1, '00000000-0000-0000-0000-000000000009', 'team', 't', 't' \
             WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL",
            "INSERT INTO team_members (org_id, team_id, principal_id) \
             SELECT $1, '00000000-0000-0000-0000-000000000009', $3 WHERE $2::uuid IS NOT NULL",
        ];
        const ON_COMPUTE: &[&str] = &[
            TEAM[0],
            TEAM[1],
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'compute', '00000000-0000-0000-0000-000000000001', 'RUN', '', \
                     '00000000-0000-0000-0000-000000000009', $3)",
        ];
        const ON_WORKSPACE: &[&str] = &[
            TEAM[0],
            TEAM[1],
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'RUN', '', \
                     '00000000-0000-0000-0000-000000000009', $3)",
        ];
        for (holds, tasks) in [
            (OWNS, &[SHARED][..]),
            (ON_COMPUTE, &[SHARED][..]),
            (ON_WORKSPACE, &[SHARED, OWN][..]),
        ] {
            let w = world().await?;
            w.computes().await?;
            w.run(
                "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
                 SELECT $1, $3, 'org_admin', $3 WHERE $2::uuid IS NOT NULL",
            )
            .await?;
            for sql in holds {
                w.run(sql).await?;
            }
            let owners = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
            for id in tasks {
                assert_eq!(w.task(id).await?, Ok(()), "a member: {id}");
            }
            w.run("DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3")
                .await?;
            for id in tasks {
                assert_eq!(w.task(id).await?, Err(IdentityError::Refused), "{id}");
            }
            for profile in [Profile::Session, Profile::Task] {
                let may = owners.decide(&w.key, w.asha, profile, None).await;
                assert_eq!(may, Err(IdentityError::Refused), "{profile:?}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_task_ends_with_its_compute_whatever_its_owner_may_run() -> TestResult {
        let w = world().await?;
        w.computes().await?;
        w.viewer().await?;
        for (id, delete) in [
            (
                SHARED,
                "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', stop_reason = 'Delete', \
                 start_refusal = 'deleted' \
                 WHERE org_id = $1 AND workspace_id = $2 AND $3::uuid IS NOT NULL AND kind = 'shared'",
            ),
            (
                OWN,
                "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', stop_reason = 'Delete', \
                 start_refusal = 'deleted' \
                 WHERE org_id = $1 AND workspace_id = $2 AND owner_principal = $3 AND kind = 'job'",
            ),
        ] {
            assert_eq!(w.task(id).await?, Ok(()), "{id}");
            w.run(delete).await?;
            assert_eq!(w.task(id).await?, Err(IdentityError::Refused), "{id}");
        }
        assert_eq!(
            w.task("00000000-0000-0000-0000-000000000003").await?,
            Err(IdentityError::Refused),
            "never there"
        );
        Ok(())
    }

    /// Neither the compute nor the rights on it: what cannot be read is not decided, and no refusal.
    #[tokio::test]
    async fn a_task_whose_rights_cannot_be_read_is_not_refused() -> TestResult {
        let w = world().await?;
        w.computes().await?;
        w.viewer().await?;
        let mut admin = w.db.connect_admin().await?;
        for table in ["grants", "computes"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE {table} RENAME TO {table}_gone"
            )))
            .execute(&mut admin)
            .await?;
            for id in [SHARED, OWN] {
                let got = w.task(id).await?;
                assert!(
                    matches!(got, Err(IdentityError::Unavailable(_))),
                    "{table} {id}: {got:?}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_store_that_does_not_answer_decides_nothing() -> TestResult {
        let w = world().await?;
        let owners = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
        let mut admin = w.db.connect_admin().await?;
        for table in ["principals", "workspace_settings"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE {table} RENAME TO {table}_gone"
            )))
            .execute(&mut admin)
            .await?;
        }
        let got = owners.decide(&w.key, w.asha, Profile::Session, None).await;
        assert!(matches!(got, Err(IdentityError::Unavailable(_))), "{got:?}");
        assert!(w.settings().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn the_settings_are_the_workspaces_own() -> TestResult {
        let w = world().await?;
        let default = w.settings().await?;
        assert_eq!(default.min_isolation, None);
        assert_eq!(default.idle_limit, Some(Duration::from_secs(3600)));
        assert_eq!(default.limits, SESSIONS);

        w.set("kernel_internet", "false").await?;
        w.set("kernel_internet.hosts", r#"["pypi.org"]"#).await?;
        w.set("sandbox.min_isolation", r#""gvisor""#).await?;
        w.set("sandbox.idle_limits", r#"{"session": 1800}"#).await?;
        let closed = w.settings().await?;
        let pypi = AllowedHost::parse("pypi.org").ok_or("a host")?;
        assert_eq!(
            closed.network,
            WorkspaceNetwork::Allowlist(BTreeSet::from([pypi]))
        );
        assert_eq!(closed.min_isolation, Some(Isolation::Gvisor));
        assert_eq!(closed.idle_limit, Some(Duration::from_secs(1800)));
        Ok(())
    }

    #[tokio::test]
    async fn an_open_workspace_is_open_and_a_value_nobody_can_read_is_not() -> TestResult {
        let w = world().await?;
        w.set("kernel_internet", "true").await?;
        assert_eq!(w.settings().await?.network, WorkspaceNetwork::Open);
        w.set("sandbox.idle_limits", r#"{"later": 1}"#).await?;
        let SettingsUnavailable(cause) = w.settings().await.err().ok_or("it was read")?;
        assert_eq!(
            cause.as_str(),
            "a value this version cannot read in the setting sandbox.idle_limits"
        );
        Ok(())
    }

    /// A row of which only the key, the owner and the compute are read.
    fn a_row(compute: Option<ComputeId>, now: Timestamp) -> Row {
        Row {
            key: SandboxKey {
                org: OrgId::from_uuid(Uuid::new_v4()),
                workspace: WorkspaceId::from_uuid(Uuid::new_v4()),
                id: SandboxId::from_uuid(Uuid::new_v4()),
            },
            profile: Profile::Session,
            owner: Uuid::new_v4(),
            requested_by: serde_json::Value::Null,
            compute,
            size: SandboxSize {
                cpu_millis: 1,
                memory_bytes: 1,
                disk_bytes: 1,
            },
            state: SandboxState::Starting,
            state_since: now,
            stop: None,
            problem: None,
            end: None,
            finished_at: None,
            backend: None,
            sandbox: None,
            control_key: None,
            lease_until: now,
            last_keep_at: None,
            last_activity_at: now,
            idle_limit: None,
            hard_limit_at: now,
            deadline: false,
            created_at: now,
            operation: None,
            results: Vec::new(),
            results_kept: Vec::new(),
            halted_at: None,
        }
    }

    #[tokio::test]
    async fn a_workspace_token_is_signed_for_a_notebook_and_a_run_only() -> TestResult {
        let dir = tempfile::tempdir()?;
        let keys = dir.path().join("authority");
        std::fs::create_dir(&keys)?;
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700))?;
        let (signer, _) = Signer::load_or_create(&keys, SystemTime::now())?;
        let slot = SignerSlot::default();
        let tokens = SignerTokens(slot.clone());
        let now = Timestamp::now();
        let sandbox = a_row(Some(ComputeId::from_uuid(Uuid::new_v4())), now);
        let notebook = RequestedBy::Notebook(Uuid::new_v4());
        let run = RequestedBy::Run {
            job: JobId::from_uuid(Uuid::new_v4()),
            run: RunId::from_uuid(Uuid::new_v4()),
            task: "load".to_owned(),
            repair_pass: 0,
            attempt: 1,
        };

        let early = tokens.workspace_token(&sandbox, &notebook, now).await;
        assert!(
            matches!(early, Err(IdentityError::Unavailable(_))),
            "no signer yet: {early:?}"
        );
        slot.put(Arc::new(signer));
        for by in [&notebook, &run] {
            let token = tokens.workspace_token(&sandbox, by, now).await?;
            assert!(!token.text.expose().is_empty(), "{by:?}");
            assert!(token.expires_at > now, "{by:?}");
        }

        let git = RequestedBy::GitOperation {
            copy: Uuid::new_v4(),
            operation: Uuid::new_v4(),
            host: "git.example".to_owned(),
            port: 443,
        };
        let none = a_row(None, now);
        for (row, by) in [(&sandbox, &git), (&none, &notebook)] {
            let refused = tokens.workspace_token(row, by, now).await;
            assert!(
                matches!(refused, Err(IdentityError::Unavailable(_))),
                "{by:?}: {refused:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_route_gets_a_token_and_an_ingest_gets_none() -> TestResult {
        let dir = tempfile::tempdir()?;
        let keys = dir.path().join("authority");
        std::fs::create_dir(&keys)?;
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700))?;
        let (signer, _) = Signer::load_or_create(&keys, SystemTime::now())?;
        let slot = SignerSlot::default();
        slot.put(Arc::new(signer));
        let tokens = SignerTokens(slot);
        let now = Timestamp::now();
        let sandbox = a_row(Some(ComputeId::from_uuid(Uuid::new_v4())), now);
        let attempt = || TaskAttempt {
            job: JobId::from_uuid(Uuid::new_v4()),
            run: RunId::from_uuid(Uuid::new_v4()),
            task: "model".to_owned(),
            repair_pass: 1,
            attempt: 2,
        };
        let route = RequestedBy::Route {
            attempt: attempt(),
            routes: BTreeSet::new(),
            packages: false,
        };
        let token = tokens.workspace_token(&sandbox, &route, now).await?;
        assert!(token.expires_at > now);

        let ingest = RequestedBy::Ingest {
            attempt: attempt(),
            hosts: BTreeSet::new(),
        };
        let refused = tokens.workspace_token(&sandbox, &ingest, now).await;
        assert!(
            matches!(&refused, Err(IdentityError::Unavailable(why)) if why.contains("ingest")),
            "{refused:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_owner_of_a_row_is_the_one_who_is_asked_about() -> TestResult {
        let w = world().await?;
        let owners = OwnerRights::new(&w.db.store, Arc::new(SystemClock));
        let mut row = a_row(None, Timestamp::now());
        row.key = w.key;
        let by = RequestedBy::Notebook(Uuid::nil());
        assert_eq!(
            owners.may_run(&row, &by).await,
            Err(IdentityError::Refused),
            "nobody of the workspace"
        );
        row.owner = w.asha;
        assert_eq!(owners.may_run(&row, &by).await, Ok(()));
        Ok(())
    }
}
