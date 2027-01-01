// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A principal's state change: deactivating, reactivating or removing a principal writes the outbox event
//! `principal.state_changed`, on which the decision cache drops every entry of that principal
//! (`krishiv_platform_access::cache`), and raises the permission version (`workspace_permission_versions`) of
//! **every** workspace of the organization, in the change's transaction, so an
//! answer cached with an older version is not used. The set is the whole organization, not the workspaces the
//! principal is a member of: a service principal holds `RUN` by a grant with no membership row, and anyone may hold
//! a grant through a team.
//!
//! The event's subject is the principal (`subject_type` `principal`), its sequence the principal's `event_seq`
//! raised by one, as `role.changed` of the organization scope takes it; its data names the principal and the new
//! state (`deactivated`, `active` or `removed`). A removal announces before the row is deleted, since the
//! sequence lives on it.
//!
//! **Locks.** The caller holds the principal's row (`FOR NO KEY UPDATE`, which a grant's or a role binding's
//! foreign-key check does not wait on), then [`announce`] takes each workspace's version row in id order. A grant
//! write takes the version row of one workspace only, so the two queue on it and never cross.
//! `workspace_permission_versions` is a workspace table: its policy reads `krishiv.workspace_id`, so the raise sets
//! that setting to each workspace in turn, appends the event with it cleared (the event is the organization's),
//! and puts it back as it was.
//!
//! Deactivating or removing a principal, and taking one out of a team, also settles the shared results of every
//! workspace (`krishiv_platform_store::result_shares::end_left`): what the people who are gone shared ends, and what was
//! shared with nobody else. That runs under the workspace's row, taken before its version row.

use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::result_shares;
use krishiv_platform_store::{StoreError, TenantTx};
use sqlx::PgConnection;
use uuid::Uuid;

/// The new state a [`announce`] call reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// The principal is `deactivated`.
    Deactivated,
    /// The principal is `active` again.
    Reactivated,
    /// The person is `pending` again: reactivated without ever having accepted their invitation.
    Pending,
    /// The principal's row is about to be deleted.
    Removed,
}

impl Change {
    fn word(self) -> &'static str {
        match self {
            Self::Deactivated => "deactivated",
            Self::Reactivated => "active",
            Self::Pending => "pending",
            Self::Removed => "removed",
        }
    }
}

/// Raises the permission version of every workspace of `org_id` by one and appends `principal.state_changed` for
/// `principal`, done by `actor`, in `tx` (see the module doc). The caller holds the principal's row.
///
/// # Errors
/// The database; [`StoreError::Refused`] when the principal's row is gone.
pub(crate) async fn announce(
    tx: &mut TenantTx,
    org_id: Uuid,
    principal: Uuid,
    actor: Uuid,
    change: Change,
) -> Result<(), StoreError> {
    // Who cannot sign in any more shares nothing and reads nothing shared; a removed team takes its members along.
    let members = match change {
        Change::Deactivated | Change::Removed => Memberships::Ended {
            gone: Some(principal),
        },
        Change::Reactivated | Change::Pending => Memberships::Kept,
    };
    raise(tx, org_id, members).await?;
    let data = serde_json::json!({ "principal_id": principal.to_string(), "state": change.word() });
    org_event(
        tx,
        org_id,
        "principal.state_changed",
        principal,
        actor,
        &data,
    )
    .await
}

/// Raises the permission version of every workspace of `org_id` by one, in id order (the lock order),
/// with `krishiv.workspace_id` set to each in turn and put back as it was after.
///
/// # Errors
/// The database.
pub(crate) async fn raise_versions(tx: &mut TenantTx, org_id: Uuid) -> Result<(), StoreError> {
    raise(tx, org_id, Memberships::Kept).await
}

/// [`raise_versions`] after someone left a team, and with it perhaps workspaces: their shared results are settled
/// (see the module doc). The caller has deleted the team's member row.
///
/// # Errors
/// The database.
pub(crate) async fn raise_versions_left(tx: &mut TenantTx, org_id: Uuid) -> Result<(), StoreError> {
    raise(tx, org_id, Memberships::Ended { gone: None }).await
}

/// What a change did to the memberships of the workspaces.
#[derive(Debug, Clone, Copy)]
enum Memberships {
    /// None ended.
    Kept,
    /// Some may have, and all of `gone`'s have, whose rows may still be there.
    Ended { gone: Option<Uuid> },
}

/// [`raise_versions`], and in each workspace the settling of shared results when memberships ended. The workspace's
/// row is held before its version row, the order of `krishiv_platform_store::result_shares`.
async fn raise(tx: &mut TenantTx, org_id: Uuid, members: Memberships) -> Result<(), StoreError> {
    let saved = workspace_setting(tx).await?;
    for workspace in workspaces(tx, org_id).await? {
        set_workspace(tx, &workspace.to_string()).await?;
        if let Memberships::Ended { .. } = members {
            result_shares::hold_workspace(tx, org_id, workspace).await?;
        }
        sqlx::query(
            "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
             ON CONFLICT (org_id, workspace_id) \
             DO UPDATE SET version = workspace_permission_versions.version + 1",
        )
        .bind(org_id)
        .bind(workspace)
        .execute(&mut **tx)
        .await?;
        if let Memberships::Ended { gone } = members {
            result_shares::end_left(tx, (org_id, workspace), gone).await?;
        }
    }
    set_workspace(tx, &saved).await?;
    Ok(())
}

/// Appends the organization's outbox event `kind` with `data`, done by `actor`, its subject the principal
/// `subject` (`subject_type` `principal`) and its sequence the principal's `event_seq` raised by one.
///
/// # Errors
/// The database; [`StoreError::Refused`] when the principal's row is gone.
pub(crate) async fn org_event(
    tx: &mut TenantTx,
    org_id: Uuid,
    kind: &str,
    subject: Uuid,
    actor: Uuid,
    data: &serde_json::Value,
) -> Result<(), StoreError> {
    // The event is the organization's: appended with no workspace set (`outbox::append` would otherwise stamp
    // the transaction's workspace on it), and the setting put back after.
    let saved = workspace_setting(tx).await?;
    set_workspace(tx, "").await?;
    let seq: Option<i64> = sqlx::query_scalar(
        "UPDATE principals SET event_seq = event_seq + 1 WHERE org_id = $1 AND id = $2 RETURNING event_seq",
    )
    .bind(org_id)
    .bind(subject)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(seq) = seq else {
        set_workspace(tx, &saved).await?;
        return Err(StoreError::Refused(format!(
            "{kind}: no principal {subject}"
        )));
    };
    let actor = serde_json::json!({ "principal_id": actor.to_string() });
    let appended = outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            workspace_id: None,
            subject_type: "principal".to_owned(),
            subject_id: subject,
            seq,
            actor: actor.to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await;
    set_workspace(tx, &saved).await?;
    appended
}

/// Deletes the grants principal `$2` of organization `$1` holds in the transaction's workspace, raises the version of
/// each object they were on (a share dialog's `If-Match` read before is stale after it) and answers their count.
pub(crate) const GRANTS_DELETE: &str = "WITH gone AS (DELETE FROM grants WHERE org_id = $1 AND grantee_id = $2 \
                           RETURNING workspace_id, object_type, object_id), \
                  raised AS (UPDATE grant_versions v SET version = v.version + 1 \
                             FROM (SELECT DISTINCT workspace_id, object_type, object_id FROM gone) g \
                             WHERE v.org_id = $1 AND v.workspace_id = g.workspace_id \
                               AND v.object_type = g.object_type AND v.object_id = g.object_id \
                             RETURNING 1) \
             SELECT count(*) FROM gone";

/// The organization's workspaces, a deleted one included, in id order (the lock order).
///
/// # Errors
/// The database.
pub(crate) async fn workspaces(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid,)> =
        sqlx::query_as("SELECT id FROM workspaces WHERE org_id = $1 ORDER BY id")
            .bind(org_id)
            .fetch_all(&mut *conn)
            .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// The workspaces of [`workspaces`] that are deleted and not yet purged (`deleted`), or the live ones. A deleted
/// workspace answers no route until it is restored, so what a principal holds or owns there is nothing an admin can
/// move or remove, and must not hold up a change.
///
/// # Errors
/// The database.
pub(crate) async fn workspaces_by_state(
    conn: &mut PgConnection,
    org_id: Uuid,
    deleted: bool,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM workspaces WHERE org_id = $1 AND (deleted_at IS NOT NULL) = $2 ORDER BY id",
    )
    .bind(org_id)
    .bind(deleted)
    .fetch_all(&mut *conn)
    .await
}

/// `krishiv.workspace_id` as the transaction has it (empty when unset).
///
/// # Errors
/// The database.
pub(crate) async fn workspace_setting(conn: &mut PgConnection) -> Result<String, sqlx::Error> {
    let (value,): (Option<String>,) =
        sqlx::query_as("SELECT current_setting('krishiv.workspace_id', true)")
            .fetch_one(&mut *conn)
            .await?;
    Ok(value.unwrap_or_default())
}

/// Sets `krishiv.workspace_id` for the rest of the transaction.
///
/// # Errors
/// The database.
pub(crate) async fn set_workspace(
    conn: &mut PgConnection,
    workspace: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('krishiv.workspace_id', $1, true)")
        .bind(workspace)
        .execute(&mut *conn)
        .await
        .map(|_| ())
}
