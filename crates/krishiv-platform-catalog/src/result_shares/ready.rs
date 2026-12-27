// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one commit that opens a share, and the ones that end it instead.

use jiff::Timestamp;
use krishiv_platform_store::result_shares::{EndReason, share_workspace, sharing_enabled};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::people::active_members;
use super::source::Sharer;

/// What a finished copy holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Copied {
    pub(super) columns: Value,
    pub(super) pages: u32,
    pub(super) rows: u64,
    pub(super) bytes: u64,
}

/// How the opening went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opened {
    /// The people can read it, this many.
    Ready(usize),
    /// It ended instead.
    Ended(EndReason),
    /// Something else had ended it already.
    Gone,
}

/// Opens the share if it may still be read: under the workspace's shared lock, so no switch-off, deactivation or
/// erasure can fall between these checks and the commit.
pub(super) async fn open(
    conn: &mut PgConnection,
    sharer: Sharer,
    share: Uuid,
    copied: &Copied,
    now: Timestamp,
) -> Result<Opened, sqlx::Error> {
    let Sharer {
        org_id,
        workspace_id,
        principal,
    } = sharer;
    let active = share_workspace(conn, org_id, workspace_id).await?;
    let enabled = sharing_enabled(conn).await?;
    let ends_at: Option<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM ends_at) * 1000000)::bigint FROM result_shares \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'copying' FOR UPDATE",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(ends_at) = ends_at else {
        return Ok(Opened::Gone);
    };
    let mut people: Vec<Uuid> = sqlx::query_scalar(
        "SELECT principal FROM result_share_people WHERE org_id = $1 AND workspace_id = $2 AND share_id = $3",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .fetch_all(&mut *conn)
    .await?;
    let mut asked = people.clone();
    asked.push(principal);
    let members = active_members(conn, workspace_id, &asked).await?;
    people.retain(|id| members.contains(id));

    let stop = if !active {
        Some(EndReason::WorkspaceClosed)
    } else if !enabled {
        Some(EndReason::SwitchedOff)
    } else if !members.contains(&principal) {
        Some(EndReason::SharerGone)
    } else if now.as_microsecond() >= ends_at {
        Some(EndReason::Expired)
    } else if people.is_empty() {
        Some(EndReason::NobodyLeft)
    } else {
        None
    };
    if let Some(reason) = stop {
        close(conn, sharer, share, ("ended", reason.word()), now).await?;
        return Ok(Opened::Ended(reason));
    }
    sqlx::query(
        "DELETE FROM result_share_people WHERE org_id = $1 AND workspace_id = $2 AND share_id = $3 \
           AND principal <> ALL($4)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(&people)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE result_shares SET state = 'ready', columns = $4, pages = $5, row_count = $6, bytes = $7 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(&copied.columns)
    .bind(i32::try_from(copied.pages).unwrap_or(i32::MAX))
    .bind(i64::try_from(copied.rows).unwrap_or(i64::MAX))
    .bind(i64::try_from(copied.bytes).unwrap_or(i64::MAX))
    .execute(conn)
    .await?;
    Ok(Opened::Ready(people.len()))
}

/// Closes a share that is still `copying`, as `state` (`failed` or `ended`) for `reason`. Whether it was.
pub(super) async fn close(
    conn: &mut PgConnection,
    sharer: Sharer,
    share: Uuid,
    (state, reason): (&str, &str),
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE result_shares SET state = $4, end_reason = $5, ended_at = to_timestamp($6::bigint / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'copying'",
    )
    .bind(sharer.org_id)
    .bind(sharer.workspace_id)
    .bind(share)
    .bind(state)
    .bind(reason)
    .bind(now.as_microsecond())
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}
