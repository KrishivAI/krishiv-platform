// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What ends shared results (`result_shares`) from outside the share service: the workspace's switch going off, a
//! membership ending (of the sharer, or of the last person a result is shared with), and the workspace closing. The
//! service itself is `krishiv_platform_catalog::result_shares`.
//!
//! What ended stays ended: someone who comes back to the workspace, or a workspace that is restored, finds no share
//! of before.
//!
//! **Locks**, always in this order: the `workspaces` row, `workspace_settings`, `workspace_permission_versions`,
//! `result_shares`. A copy becomes `ready` under [`share_workspace`]; whatever ends shares takes [`hold_workspace`]
//! first. So an end either finds the share ready and ends it, or commits before the copy looks and the copy sees it.

use sqlx::PgConnection;
use uuid::Uuid;

/// The key of the workspace's switch for shared results; its value is a boolean.
pub const SHARING_KEY: &str = "results.sharing_enabled";

/// [`SHARING_KEY`] where a workspace has not set it.
pub const DEFAULT_SHARING: bool = true;

/// The key of the most rows a person may take out of a result; its value is a count, or `null` for no limit.
pub const MAX_ROWS_KEY: &str = "results.download_max_rows";

/// Why a share ended, as its `end_reason` keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// The sharer or an administrator ended it.
    Ended,
    /// Its time was over.
    Expired,
    /// The workspace's switch went off.
    SwitchedOff,
    /// The sharer was deactivated or removed, or left the workspace.
    SharerGone,
    /// Nobody it was shared with is an active member any more.
    NobodyLeft,
    /// The workspace is being deleted.
    WorkspaceClosed,
}

impl EndReason {
    /// The word stored in `end_reason`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Expired => "expired",
            Self::SwitchedOff => "switched_off",
            Self::SharerGone => "sharer_gone",
            Self::NobodyLeft => "nobody_left",
            Self::WorkspaceClosed => "workspace_closed",
        }
    }
}

/// Whether the transaction's workspace lets its people share results.
///
/// # Errors
/// The database failed, or the stored value is not a boolean.
pub async fn sharing_enabled(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    let set: Option<Option<bool>> = sqlx::query_scalar(
        "SELECT (value::jsonb #>> '{}')::boolean FROM workspace_settings WHERE key = $1",
    )
    .bind(SHARING_KEY)
    .fetch_optional(conn)
    .await?;
    Ok(set.flatten().unwrap_or(DEFAULT_SHARING))
}

/// The most rows a person may take out of a result in the transaction's workspace; `None` for no limit.
///
/// # Errors
/// The database failed, or the stored value is not a count.
pub async fn max_rows(conn: &mut PgConnection) -> Result<Option<i64>, sqlx::Error> {
    let set: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT (value::jsonb #>> '{}')::bigint FROM workspace_settings WHERE key = $1",
    )
    .bind(MAX_ROWS_KEY)
    .fetch_optional(conn)
    .await?;
    Ok(set.flatten())
}

/// Holds the workspace's row against every [`hold_workspace`] until the transaction ends; whether the workspace is
/// there and `active`.
///
/// # Errors
/// The database failed.
pub async fn share_workspace(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM workspaces WHERE org_id = $1 AND id = $2 FOR SHARE")
            .bind(org_id)
            .bind(workspace_id)
            .fetch_optional(conn)
            .await?;
    Ok(state.as_deref() == Some("active"))
}

/// Holds the workspace's row alone until the transaction ends, before anything that ends shares. `NO KEY`, so the
/// foreign-key checks of other tables' inserts do not wait on it; [`share_workspace`] does.
///
/// # Errors
/// The database failed.
pub async fn hold_workspace(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE")
        .bind(org_id)
        .bind(workspace_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Ends every share of the workspace that is being copied or can be read, or only those `sharer` made; how many.
/// The caller holds the workspace ([`hold_workspace`]) and has it as the transaction's. The sweep removes the files.
///
/// # Errors
/// The database failed.
pub async fn end_live(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    sharer: Option<Uuid>,
    reason: EndReason,
) -> Result<u64, sqlx::Error> {
    // `clock_timestamp`: the transaction may have begun before a share it waited for was made.
    let ended = sqlx::query(
        "UPDATE result_shares SET state = 'ended', end_reason = $4, ended_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND state IN ('copying', 'ready') \
           AND ($3::uuid IS NULL OR sharer = $3)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(sharer)
    .bind(reason.word())
    .execute(conn)
    .await?;
    Ok(ended.rows_affected())
}

/// Settles the workspace's live shares after memberships ended: those whose sharer is no active member any more end,
/// people who are none leave the lists of the others, and a share with nobody left on its list ends too. The lists of
/// shares that are over stay as they were. The rule is the one the share service asks when a result is shared: a
/// person, active, and a member of the workspace directly or through a team.
///
/// `gone` counts as no member whatever its rows still say: a removal settles before it deletes the principal. The
/// caller has written the change, holds the workspace ([`hold_workspace`]) and has it as the transaction's.
///
/// # Errors
/// The database failed.
pub async fn end_left(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    gone: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    const SHARERS: &str = "UPDATE result_shares s \
         SET state = 'ended', end_reason = $4, ended_at = clock_timestamp() \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('copying', 'ready') AND NOT EXISTS ( \
           SELECT 1 FROM principals p WHERE p.org_id = s.org_id AND p.id = s.sharer AND p.id IS DISTINCT FROM $3 \
             AND p.kind = 'person' AND p.state = 'active' \
             AND EXISTS (SELECT 1 FROM workspace_memberships_of(s.workspace_id, p.id)))";
    const PEOPLE: &str = "DELETE FROM result_share_people r USING result_shares s \
         WHERE r.org_id = $1 AND r.workspace_id = $2 \
           AND (s.org_id, s.workspace_id, s.id) = (r.org_id, r.workspace_id, r.share_id) \
           AND s.state IN ('copying', 'ready') AND NOT EXISTS ( \
             SELECT 1 FROM principals p WHERE p.org_id = r.org_id AND p.id = r.principal \
               AND p.id IS DISTINCT FROM $3 AND p.kind = 'person' AND p.state = 'active' \
               AND EXISTS (SELECT 1 FROM workspace_memberships_of(r.workspace_id, p.id)))";
    const EMPTY: &str = "UPDATE result_shares s \
         SET state = 'ended', end_reason = $3, ended_at = clock_timestamp() \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('copying', 'ready') AND NOT EXISTS ( \
           SELECT 1 FROM result_share_people r \
           WHERE (r.org_id, r.workspace_id, r.share_id) = (s.org_id, s.workspace_id, s.id))";
    sqlx::query(SHARERS)
        .bind(org_id)
        .bind(workspace_id)
        .bind(gone)
        .bind(EndReason::SharerGone.word())
        .execute(&mut *conn)
        .await?;
    sqlx::query(PEOPLE)
        .bind(org_id)
        .bind(workspace_id)
        .bind(gone)
        .execute(&mut *conn)
        .await?;
    sqlx::query(EMPTY)
        .bind(org_id)
        .bind(workspace_id)
        .bind(EndReason::NobodyLeft.word())
        .execute(conn)
        .await?;
    Ok(())
}
