// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! May work run as a principal? [`RunAsCheck`] is the access module's answer to [`krishiv_platform_api::run_as`],
//! which says what the three questions mean; this module says what is read for them.
//!
//! **`USE` on a service principal** is a row of `org_grants` (`service_principal`, its id, `USE`), written at
//! `/org/grants` ([`crate::org_grant_routes`]), for the caller or a team of it. `MANAGE` counts as `USE`, as it covers
//! the other verbs elsewhere. No role counts: an organization admin, or an admin of the workspace, who wants work to
//! run as a service principal is granted `USE` like anyone else (an organization admin can grant it, which leaves a
//! record).
//!
//! **The compute's owner** is asked of a [`ComputeOwner`], in the same transaction: an owner may `RUN` without a grant,
//! and this module reads no table of the computes module.
//!
//! **Managed principals.** No principal has a `managed_by` yet. Today the only managed kind is `agent`, which is
//! refused by its kind; the column's check joins the check of its kind and state when the column exists.

use std::pin::Pin;
use std::sync::Arc;

use krishiv_platform_api::run_as::{RunAs, RunAsFuture, RunAsKind, RunAsRefused};
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::check::workspace_node;
use crate::decision::{Kind, Node, Outcome, Verb};
use crate::read::read_in;

/// The future of [`ComputeOwner::owner`].
pub type OwnerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Uuid>, StoreError>> + Send + 'a>>;

/// Who owns a compute, answered by whoever may read the computes tables.
pub trait ComputeOwner: Send + Sync {
    /// The owner of `compute` in the transaction's workspace; `None` when there is no such compute, or it is deleted.
    /// Holds the compute's row until the transaction ends, so the decision is made on the owner it keeps.
    fn owner<'a>(&'a self, tx: &'a mut TenantTx, compute: Uuid) -> OwnerFuture<'a>;
}

/// The run-as decision over the store (see the module doc).
#[derive(Clone)]
pub struct RunAsCheck {
    computes: Arc<dyn ComputeOwner>,
}

impl std::fmt::Debug for RunAsCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunAsCheck").finish_non_exhaustive()
    }
}

/// A principal as these questions see it.
struct Standing {
    kind: String,
    state: String,
}

impl Standing {
    /// The kind work may run as, or why not.
    fn kind(&self) -> Result<RunAsKind, RunAsRefused> {
        let kind = match self.kind.as_str() {
            "person" => RunAsKind::Person,
            "service" => RunAsKind::ServicePrincipal,
            "agent" => return Err(RunAsRefused::NotAllowed("agent")),
            "team" => return Err(RunAsRefused::NotAllowed("team")),
            other => {
                return Err(StoreError::Schema(format!("principal kind {other:?}")).into());
            }
        };
        if self.state == "active" {
            Ok(kind)
        } else {
            Err(RunAsRefused::NotAllowed("not_active"))
        }
    }
}

impl RunAsCheck {
    /// The check that asks `computes` for a compute's owner.
    #[must_use]
    pub fn new(computes: Arc<dyn ComputeOwner>) -> Self {
        Self { computes }
    }

    /// [`RunAs::at_save`]: the principal's row is held before anything else is read, so what is read after it is not
    /// older than a delete that went first.
    async fn may_use(
        tx: &mut TenantTx,
        user: Uuid,
        principal: Uuid,
    ) -> Result<RunAsKind, RunAsRefused> {
        let named = held(tx, principal).await?;
        if user == principal {
            return named.kind();
        }
        held(tx, user).await?.kind()?;
        if named.kind()? == RunAsKind::Person {
            return Err(RunAsRefused::NotAllowed("another_person"));
        }
        if !holds_use(tx, user, principal).await? {
            return Err(RunAsRefused::NotAllowed("no_use"));
        }
        Ok(RunAsKind::ServicePrincipal)
    }

    async fn dispatch(
        &self,
        tx: &mut TenantTx,
        set_by: Uuid,
        principal: Uuid,
        compute: Uuid,
    ) -> Result<(), RunAsRefused> {
        Self::may_use(tx, set_by, principal).await?;
        if set_by != principal {
            in_workspace(tx, set_by).await?;
        }
        self.goes_on(tx, principal, Some(compute)).await
    }

    async fn goes_on(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
        compute: Option<Uuid>,
    ) -> Result<(), RunAsRefused> {
        let workspace = in_workspace(tx, principal).await?;
        let Some(compute) = compute else {
            return Ok(());
        };
        let Some(owner) = self.computes.owner(tx, compute).await? else {
            return Err(RunAsRefused::NotAllowed("no_compute"));
        };
        let path = [
            workspace_node(workspace),
            Node {
                kind: Kind::Compute,
                id: compute.to_string(),
                owner: Some(owner),
            },
        ];
        let read = read_in(tx, workspace, principal, &[&path]).await?;
        match read.decide(workspace, &path, Verb::Run).outcome {
            Outcome::Allowed => Ok(()),
            _ => Err(RunAsRefused::NotAllowed("no_run")),
        }
    }
}

impl RunAs for RunAsCheck {
    fn at_save<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Uuid,
        principal: Uuid,
    ) -> RunAsFuture<'a, RunAsKind> {
        Box::pin(Self::may_use(tx, caller, principal))
    }

    fn at_dispatch<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        set_by: Uuid,
        principal: Uuid,
        compute: Uuid,
    ) -> RunAsFuture<'a, ()> {
        Box::pin(self.dispatch(tx, set_by, principal, compute))
    }

    fn still<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        principal: Uuid,
        compute: Option<Uuid>,
    ) -> RunAsFuture<'a, ()> {
        Box::pin(self.goes_on(tx, principal, compute))
    }
}

/// The principal, its row held until the transaction ends: `FOR KEY SHARE`, which a delete waits for and a change of
/// its state does not (each dispatch asks for the state again).
async fn held(tx: &mut TenantTx, principal: Uuid) -> Result<Standing, RunAsRefused> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, state FROM principals WHERE id = $1 FOR KEY SHARE")
            .bind(principal)
            .fetch_optional(&mut **tx)
            .await
            .map_err(StoreError::Database)?;
    let (kind, state) = row.ok_or(RunAsRefused::NotAllowed("unknown"))?;
    Ok(Standing { kind, state })
}

/// Whether `user`, or a team of it, holds `USE` or `MANAGE` on the service principal.
async fn holds_use(tx: &mut TenantTx, user: Uuid, principal: Uuid) -> Result<bool, StoreError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM org_grants WHERE object_type = 'service_principal' AND object_id = $2 \
           AND verb IN ('USE', 'MANAGE') AND kind = '' AND (grantee_id = $1 OR grantee_id IN \
             (SELECT team_id FROM team_members WHERE principal_id = $1)))",
    )
    .bind(user)
    .bind(principal.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(StoreError::Database)
}

/// The transaction's workspace, when it is live and `principal` is active there: a person is a member of it. A service
/// principal has no membership; what it may do in the workspace is its grants.
async fn in_workspace(tx: &mut TenantTx, principal: Uuid) -> Result<Uuid, RunAsRefused> {
    let kind = held(tx, principal).await?.kind()?;
    let (workspace, live, member): (Option<Uuid>, bool, bool) = sqlx::query_as(
        "SELECT at.id, \
           EXISTS (SELECT 1 FROM workspaces w WHERE w.id = at.id AND w.deleted_at IS NULL), \
           EXISTS (SELECT 1 FROM workspace_members m WHERE m.workspace_id = at.id AND m.principal_id = $1) \
         FROM (SELECT nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS id) at",
    )
    .bind(principal)
    .fetch_one(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    let Some(workspace) = workspace else {
        return Err(StoreError::Schema(
            "a run-as question was asked outside a workspace's transaction".to_owned(),
        )
        .into());
    };
    if !live {
        return Err(RunAsRefused::NotAllowed("no_workspace"));
    }
    if kind == RunAsKind::Person && !member {
        return Err(RunAsRefused::NotAllowed("not_a_member"));
    }
    Ok(workspace)
}
