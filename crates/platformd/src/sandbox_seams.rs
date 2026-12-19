// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the sandbox manager asks the rest of the platform: [`OwnerRights`], whether the owner of a sandbox may still
//! have it, and [`StoredSettings`], the workspace's settings it starts with.
//!
//! **Fail closed.** A question the store cannot answer is "not decided" and never "yes": a new sandbox does not
//! start, and a running one keeps the files it has until they expire.

// The manager that takes both is not built yet: it needs the signer of the workspace tokens.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the sandbox manager's wiring follows")
)]

use std::fmt;
use std::sync::Arc;

use krishiv_platform_access::decide::{RoleCheck, Standing};
use krishiv_platform_api::sandboxes::{RequestedBy, SandboxKey};
use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_computes::compute_api::{ComputeAccess, Privilege};
use krishiv_platform_sandbox_backend::Profile;
use krishiv_platform_sandboxes::identity::Owners;
use krishiv_platform_sandboxes::network::WorkspaceNetwork;
use krishiv_platform_sandboxes::row::Row;
use krishiv_platform_sandboxes::seams::{
    IdentityError, SeamFuture, Settings, SettingsUnavailable, WorkspaceSettings,
};
use krishiv_platform_sandboxes::store::SessionLimits;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_tenancy::sandbox_settings::{SandboxSettingsError, sandbox_settings};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ComputeId, OrgId, PlatformId, WorkspaceId};
use uuid::Uuid;

use crate::computes_mount::RoleComputes;

/// How many sessions may live at once: of one principal in the organization, and of one workspace.
const SESSIONS: SessionLimits = SessionLimits {
    owner: 5,
    workspace: 100,
};

/// The rights of the owner of a sandbox, read from the store each time.
///
/// The owner must be active and still in the workspace. The owner of a session that has a compute must also still hold
/// `USE` on it, the compute it has **now**: a right lost on an earlier one ends nothing.
pub(crate) struct OwnerRights {
    check: RoleCheck,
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
    pub(crate) fn new(store: &Store) -> Self {
        Self {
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
        match self.check.standing(&caller, workspace).await {
            Ok(Standing::Member | Standing::Admin) => {}
            Ok(Standing::Gone) => return Err(IdentityError::Refused),
            Err(error) => return Err(undecided(&store_cause(&error))),
        }
        let (Profile::Session, Some(compute)) = (profile, compute) else {
            return Ok(());
        };
        let held = self
            .computes
            .privileges(&caller, workspace, compute.as_uuid())
            .await
            .map_err(|error| match error.cause() {
                Some(cause) => undecided(cause),
                None => undecided(&Cause::new("the rights on the compute cannot be read")),
            })?;
        if held.contains(&Privilege::Use) {
            Ok(())
        } else {
            Err(IdentityError::Refused)
        }
    }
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::time::Duration;

    use krishiv_platform_computes::compute_api::ComputePrincipal;
    use krishiv_platform_computes::start::Outside;
    use krishiv_platform_sandbox_backend::{AllowedHost, Isolation};
    use krishiv_platform_store::queue::housekeeping::BoxFuture;
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::{ApiError, ErrorCode, SandboxId};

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
            let owners = OwnerRights::new(&w.db.store);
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
        let mut owners = OwnerRights::new(&w.db.store);
        // `USE` on the compute of the nil id only.
        owners.computes = Arc::new(Computes(|compute| {
            Ok(if compute.is_nil() {
                vec![Privilege::Use]
            } else {
                Vec::new()
            })
        }));
        let [kept, lost] = [Uuid::nil(), Uuid::max()].map(|id| Some(ComputeId::from_uuid(id)));
        for (profile, compute, may) in [
            (Profile::Session, kept, Ok(())),
            (Profile::Session, lost, Err(IdentityError::Refused)),
            (Profile::Session, None, Ok(())),
            (Profile::Task, lost, Ok(())),
        ] {
            let got = owners.decide(&w.key, w.asha, profile, compute).await;
            assert_eq!(got, may, "{profile:?} {compute:?}");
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

    #[tokio::test]
    async fn a_store_that_does_not_answer_decides_nothing() -> TestResult {
        let w = world().await?;
        let owners = OwnerRights::new(&w.db.store);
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
}
