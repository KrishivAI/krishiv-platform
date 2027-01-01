// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute routes' side in `platformd` (CM-T11): [`RoleComputes`], their [`ComputeAccess`], [`install_rules`], the install's rules for a create and an edit until `platformd.toml` has
//! a computes section, and [`SetupComputes`], setup's compute `default`.
//!
//! **Privileges by role and grant, fail closed.** A compute's rights are the router's minimal decision ([`RoleCheck`],
//! `decide`'s rule 4) asked for each verb on the `compute` kind in the compute's workspace: the workspace
//! `admin` holds `USE`, `RUN` and `MANAGE`; `operator` and `viewer` `USE` and `RUN`; a member with no role
//! `USE`. The compute's owner (`owner_principal`, its creator) holds all three. A grant
//! of `RUN` or `MANAGE` on the compute or its workspace, to the caller or a team of theirs, adds that right
//! ([`Held`]). Anyone outside the workspace gets nothing, so the compute is absent to them. A store failure refuses the call (`500`), never grants.
//!
//! **Outside causes**: an open install has no plan, spending cap or quota, and no organization certificate rows
//! (cloud), so those causes never hold; the operations organization is read again at each call.
//!
//! **Replaced when:** the cloud's admin run state and `org_certificates` answer [`ComputeAccess::outside`]; `platformd.toml`'s computes section
//! (sizes, idle maximum, backends) replaces [`install_rules`]. No compute backend runs in `platformd` yet, so a
//! created compute stays `stopped` until the executor is mounted, and a `:start` or `:restart` answers `202` with
//! an operation that stays `running` until then (Fable b3a6c1fb3 nit).

use std::collections::HashSet;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_api::Caller;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_catalog::names;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::compute_api::{
    self, ComputeAccess, ComputeApi, ComputePrincipal, ComputeRules, Privilege,
};
use krishiv_platform_computes::engine::EngineCatalog;
use krishiv_platform_computes::settings::{IdleMaxTooShort, IdleRange, WorkspaceDefaults};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::wake_route::WakeAccess;
use krishiv_platform_identity::setup::SetupCompute;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId, ServicePrincipalId, WorkspaceId,
};
use uuid::Uuid;

use crate::compute_grants::Held;

/// The longest idle timeout an open install allows until `platformd.toml` sets its own: a day *(mine)*.
pub(crate) const IDLE_MAX_SECONDS: u32 = 86_400;

/// The Spark behaviour a new compute is written with (so an engine upgrade never moves it): the engine's own
/// default today, `SparkVersion::V4_3` *(mine)*.
pub(crate) const SPARK_VERSION: &str = "4.3";

/// Setup's compute `default`, identity's [`SetupCompute`] over the compute routes' state:
/// [`ComputeApi::make_default`] in the redeem's transaction. An install that offers no backend the platform
/// starts makes none, and setup goes on.
#[derive(Debug, Clone)]
pub(crate) struct SetupComputes(ComputeApi);

impl SetupComputes {
    /// Over the compute routes' state.
    pub(crate) fn new(api: ComputeApi) -> Self {
        Self(api)
    }
}

impl SetupCompute for SetupComputes {
    fn make<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org_id: Uuid,
        workspace_id: Uuid,
        owner: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            self.0
                .make_default(tx, org_id, workspace_id, owner)
                .await
                .map(|_| ())
        })
    }
}

/// The install's rules for a create and an edit: the install's size list `sizes`, idle up to [`IDLE_MAX_SECONDS`]
/// with the shipped per-profile defaults, the engine settings `engines` resolves (`None`, with no backend configured: any
/// of the right grammar), the one `backend` this install runs, the bounds of `admission` (the settings file's compute limits), and [`SPARK_VERSION`].
///
/// # Errors
/// [`IdleMaxTooShort`] were [`IDLE_MAX_SECONDS`] below the one-minute floor (it is not; the config reader that
/// replaces the constant refuses such a maximum the same way).
pub(crate) fn install_rules(
    backend: &str,
    engines: Option<EngineCatalog>,
    admission: Admission,
    sizes: SizeList,
) -> Result<ComputeRules, IdleMaxTooShort> {
    Ok(ComputeRules {
        sizes,
        idle: IdleRange::up_to(IDLE_MAX_SECONDS)?,
        idle_defaults: WorkspaceDefaults::default(),
        engines,
        backends: vec![backend.to_owned()],
        spark_version: SPARK_VERSION.to_owned(),
        label: krishiv_platform_tenancy::label::new_label,
        admission,
    })
}

/// The compute routes' access (see the module documentation).
#[derive(Debug, Clone)]
pub(crate) struct RoleComputes {
    store: Store,
    check: RoleCheck,
}

impl RoleComputes {
    pub(crate) fn new(store: Store) -> Self {
        Self {
            check: RoleCheck::new(store.clone()),
            store,
        }
    }

    /// Whether the role decision lets `caller` hold `verb` on a compute of `workspace_id`.
    async fn holds(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        verb: &'static str,
    ) -> Result<bool, ApiError> {
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace_id).to_string(),
        )];
        match self
            .check
            .check(caller, verb, "compute", &compute_api::GET, &params)
            .await
        {
            Ok(()) => Ok(true),
            Err(e) if matches!(e.code(), ErrorCode::PermissionDenied | ErrorCode::NotFound) => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// The rights the caller's workspace roles give on every compute of `workspace_id`: empty without `USE`.
    async fn by_role(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Vec<Privilege>, ApiError> {
        if !self.holds(caller, workspace_id, "use").await? {
            return Ok(Vec::new());
        }
        self.beyond_use(caller, workspace_id).await
    }

    /// `USE` held: it, with `RUN` and `MANAGE` when the roles give them.
    async fn beyond_use(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Vec<Privilege>, ApiError> {
        let mut held = vec![Privilege::Use];
        if self.holds(caller, workspace_id, "run").await? {
            held.push(Privilege::Run);
        }
        if self.holds(caller, workspace_id, "manage").await? {
            held.push(Privilege::Manage);
        }
        Ok(held)
    }

    /// Which of `compute_ids` the caller owns, in one statement (a deleted compute has no owner: it is absent).
    async fn owned(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        compute_ids: &[Uuid],
    ) -> Result<Vec<Uuid>, StoreError> {
        let mut tx = self.store.workspace(caller.org_id, workspace_id).await?;
        let owned: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3) \
             AND owner_principal = $4 AND deleted_at IS NULL",
        )
        .bind(caller.org_id)
        .bind(workspace_id)
        .bind(compute_ids)
        .bind(caller.principal_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(StoreError::Database)?;
        tx.commit().await?;
        Ok(owned)
    }
}

fn failure(e: &StoreError) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(krishiv_platform_api::store_cause(e))
}

impl ComputeAccess for RoleComputes {
    fn name_key(&self, name: &str) -> String {
        names::name_key(name)
    }

    fn privileges<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<Vec<Privilege>, ApiError>> {
        // One compute: an owner (with `USE`) holds everything, so `RUN` and `MANAGE` are checked only for a
        // caller who does not own it (Opus 476ad1c18, nit 2).
        Box::pin(async move {
            if !self.holds(caller, workspace_id, "use").await? {
                return Ok(Vec::new());
            }
            let owned = self
                .owned(caller, workspace_id, std::slice::from_ref(&compute_id))
                .await
                .map_err(|e| failure(&e))?;
            if owned.contains(&compute_id) {
                return Ok(vec![Privilege::Use, Privilege::Run, Privilege::Manage]);
            }
            let by_role = self.beyond_use(caller, workspace_id).await?;
            if by_role.contains(&Privilege::Manage) {
                return Ok(by_role);
            }
            let held = Held::read(&self.store, caller, workspace_id)
                .await
                .map_err(|e| failure(&e))?;
            Ok(held.with(&by_role, compute_id))
        })
    }

    /// The roles are read once for the page (three role checks), the owners and the grants in one statement each,
    /// whatever the number of computes (Fable b3a6c1fb3, nit 4).
    fn privileges_of<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        compute_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<Vec<Vec<Privilege>>, ApiError>> {
        Box::pin(async move {
            let by_role = self.by_role(caller, workspace_id).await?;
            if by_role.is_empty() {
                return Ok(vec![Vec::new(); compute_ids.len()]);
            }
            let owned = self
                .owned(caller, workspace_id, compute_ids)
                .await
                .map_err(|e| failure(&e))?;
            let held = if by_role.contains(&Privilege::Manage) {
                None
            } else {
                let read = Held::read(&self.store, caller, workspace_id).await;
                Some(read.map_err(|e| failure(&e))?)
            };
            Ok(compute_ids
                .iter()
                .map(|id| {
                    if owned.contains(id) {
                        vec![Privilege::Use, Privilege::Run, Privilege::Manage]
                    } else if let Some(held) = &held {
                        held.with(&by_role, *id)
                    } else {
                        by_role.clone()
                    }
                })
                .collect())
        })
    }

    fn principal<'a>(
        &'a self,
        org_id: Uuid,
        principal_id: Uuid,
    ) -> BoxFuture<'a, Result<ComputePrincipal, ApiError>> {
        Box::pin(async move {
            let row = read_principal(&self.store, org_id, principal_id)
                .await
                .map_err(|e| failure(&e))?;
            Ok(match row {
                // An agent is a service principal, as in identity's own answers.
                Some((kind, name)) if matches!(kind.as_str(), "service" | "agent") => {
                    ComputePrincipal {
                        kind: "service_principal".to_owned(),
                        id: ServicePrincipalId::from_uuid(principal_id).to_string(),
                        name,
                    }
                }
                Some((_, name)) => ComputePrincipal {
                    kind: "person".to_owned(),
                    id: PersonId::from_uuid(principal_id).to_string(),
                    name,
                },
                // A principal removed since: named by its id, as identity names a removed one.
                None => ComputePrincipal {
                    kind: "person".to_owned(),
                    id: PersonId::from_uuid(principal_id).to_string(),
                    name: PersonId::from_uuid(principal_id).to_string(),
                },
            })
        })
    }

    fn agents<'a>(
        &'a self,
        org_id: Uuid,
        principals: &'a [Uuid],
    ) -> BoxFuture<'a, Result<HashSet<Uuid>, ApiError>> {
        Box::pin(async move {
            read_agents(&self.store, org_id, principals)
                .await
                .map_err(|e| failure(&e))
        })
    }

    fn forget<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            purge_grants(&mut *tx, org_id, workspace_id, compute_id)
                .await
                .map_err(|e| failure(&e))
        })
    }

    fn outside<'a>(&'a self, caller: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async move { outside_of(&self.store, caller.org_id).await })
    }
}

impl WakeAccess for RoleComputes {
    fn outside<'a>(&'a self, compute: &'a ComputeKey) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(outside_of(&self.store, compute.org_id))
    }
}

/// The start gate's outside causes for the organization `org_id`.
async fn outside_of(store: &Store, org_id: Uuid) -> Result<Outside, ApiError> {
    let operations = read_operations(store, org_id)
        .await
        .map_err(|e| failure(&e))?;
    Ok(Outside {
        plan: false,
        spending_cap: false,
        quota: false,
        org_certificate_issued: true,
        in_operations_workspace: operations,
    })
}

/// The principal's kind and name, on the organization's pool.
async fn read_principal(
    store: &Store,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<(String, String)>, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, name FROM principals WHERE id = $1")
            .bind(principal_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(row)
}

/// Which of `principals` are agents of the organization.
async fn read_agents(
    store: &Store,
    org_id: Uuid,
    principals: &[Uuid],
) -> Result<HashSet<Uuid>, StoreError> {
    if principals.is_empty() {
        return Ok(HashSet::new());
    }
    let mut tx = store.organization(org_id).await?;
    let agents: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM agents WHERE org_id = $1 AND id = ANY($2)")
            .bind(org_id)
            .bind(principals)
            .fetch_all(&mut *tx)
            .await
            .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(agents.into_iter().collect())
}

/// Whether the organization is the operations organization.
async fn read_operations(store: &Store, org_id: Uuid) -> Result<bool, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM organizations WHERE id = $1")
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(kind.as_deref() == Some("operations"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::log::Cause;

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = failure(&StoreError::Database(sqlx::Error::RowNotFound));
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("database: no row where one was expected")
        );
    }

    /// An agent is named as the service principal it is, not as a person.
    #[tokio::test]
    async fn an_agent_is_a_service_principal() -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let org = Uuid::new_v4();
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        let mut made = Vec::new();
        for kind in ["agent", "service", "person"] {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 SELECT $1, $2, $3, $3, $3, a, a FROM (SELECT CASE $3 WHEN 'person' THEN 'a@example.com' END AS a) AS of",
            )
            .bind(org)
            .bind(id)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
            made.push((id, kind));
        }
        tx.commit().await?;
        let names = RoleComputes::new(db.store.clone());
        for (id, kind) in made {
            let said = names.principal(org, id).await?;
            let (as_kind, as_id) = if kind == "person" {
                ("person", PersonId::from_uuid(id).to_string())
            } else {
                (
                    "service_principal",
                    ServicePrincipalId::from_uuid(id).to_string(),
                )
            };
            assert_eq!((said.kind.as_str(), said.id), (as_kind, as_id), "{kind}");
            assert_eq!(said.name, kind);
        }
        Ok(())
    }
}
