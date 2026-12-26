// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `session.changed` (`computes.md` section 10): the event of a session that opened on a compute's member, or ended,
//! appended in the transaction that changes its `session_grants` row. `platformd` opens and renews the rows.
//!
//! A session is `opened` once and `closed` once, with one [`Ended`]: each function here writes only a row that is not
//! closed. The event's subject is the row's own `id`, not the engine's session id, and `seq` is the row's `version`.
//! The data holds ids only; `client` is null, because the open does not say what the client is.

use serde_json::json;
use uuid::Uuid;

use crate::outbox::{self, NewEvent};
use crate::{CrossOrgTx, StoreError, TenantTx};

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Its member reported the close.
    Client,
    /// Its grant was not renewed for as long as one is kept.
    Expired,
    /// The person closed it with the session's `:close`.
    ClosedBy(Uuid),
    /// Its member stopped or failed.
    MemberGone,
}

impl Ended {
    /// The word of the event's `reason`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Expired => "expired",
            Self::ClosedBy(_) => "closed_by",
            Self::MemberGone => "member_gone",
        }
    }
}

/// A session's row as an event names it: `id`, `version`, `compute_id`, `member_id`, `session_id`, `principal_id` and
/// the time of the change.
type Changed = (Uuid, i64, Uuid, Uuid, String, Uuid, String);

/// What [`Changed`] reads of the row `g` and its member `m`.
macro_rules! changed {
    () => {
        "g.id, g.version, m.compute_id, g.member_id, g.session_id, g.principal_id, \
         to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    };
}

fn event(workspace_id: Uuid, row: Changed, ended: Option<Ended>) -> NewEvent {
    let (id, seq, compute, member, session, person, at) = row;
    let actor = match ended {
        None => json!({ "principal_id": person.to_string() }),
        Some(Ended::ClosedBy(by)) => json!({ "principal_id": by.to_string() }),
        Some(Ended::Client | Ended::Expired | Ended::MemberGone) => json!({ "system": "computes" }),
    };
    NewEvent {
        id: Uuid::now_v7(),
        kind: "session.changed".to_owned(),
        workspace_id: Some(workspace_id),
        subject_type: "session".to_owned(),
        subject_id: id,
        seq,
        actor: actor.to_string(),
        data: json!({
            "compute_id": compute.to_string(),
            "member_id": member.to_string(),
            "session_id": session,
            "person_id": person.to_string(),
            "client": null,
            "state": if ended.is_some() { "closed" } else { "opened" },
            "reason": ended.map(Ended::as_str),
            "at": at,
        })
        .to_string(),
        schema: 1,
    }
}

/// Says that the session `session_id` of `member_id` opened, when this transaction opened it: `opened_at` is then
/// the transaction's own time. A new grant for a session that is open already says nothing.
///
/// # Errors
/// The database.
pub async fn say_opened(
    tx: &mut TenantTx,
    (org_id, workspace_id, member_id): (Uuid, Uuid, Uuid),
    session_id: &str,
) -> Result<(), StoreError> {
    let row: Option<Changed> = sqlx::query_as(concat!(
        "SELECT ",
        changed!(),
        " FROM session_grants g JOIN compute_members m ON m.org_id = g.org_id AND m.workspace_id = g.workspace_id \
         AND m.id = g.member_id WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.member_id = $3 \
         AND g.session_id = $4 AND g.opened_at = now()"
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(member_id)
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(row) = row {
        outbox::append(tx, &event(workspace_id, row, None)).await?;
    }
    Ok(())
}

/// Ends the open session `session_id` of `member_id`; whether there was one.
///
/// # Errors
/// The database.
pub async fn close(
    tx: &mut TenantTx,
    (org_id, workspace_id, member_id): (Uuid, Uuid, Uuid),
    session_id: &str,
    ended: Ended,
) -> Result<bool, StoreError> {
    let row: Option<Changed> = sqlx::query_as(concat!(
        "UPDATE session_grants g SET closed_at = now(), version = g.version + 1 FROM compute_members m \
         WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.member_id = $3 AND g.session_id = $4 \
         AND g.closed_at IS NULL AND m.org_id = g.org_id AND m.workspace_id = g.workspace_id AND m.id = g.member_id \
         RETURNING ",
        changed!()
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(member_id)
    .bind(session_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    outbox::append(tx, &event(workspace_id, row, Some(ended))).await?;
    Ok(true)
}

/// Removes the row of the session `session_id` when its grant was not renewed for `kept_secs`, so that the id is free
/// for another session; says that the session expired unless it had ended.
///
/// # Errors
/// The database.
pub async fn remove_expired(
    tx: &mut TenantTx,
    (org_id, workspace_id, member_id): (Uuid, Uuid, Uuid),
    session_id: &str,
    kept_secs: f64,
) -> Result<(), StoreError> {
    let row: Option<(bool, Uuid, i64, Uuid, String, Uuid, String)> = sqlx::query_as(
        "DELETE FROM session_grants g USING compute_members m WHERE g.org_id = $1 AND g.workspace_id = $2 \
         AND g.member_id = $3 AND g.session_id = $4 AND g.renewed_at <= now() - make_interval(secs => $5) \
         AND m.org_id = g.org_id AND m.workspace_id = g.workspace_id AND m.id = g.member_id \
         RETURNING g.closed_at IS NULL, g.id, g.version + 1, m.compute_id, g.session_id, g.principal_id, \
         to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(member_id)
    .bind(session_id)
    .bind(kept_secs)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((true, id, seq, compute, session, person, at)) = row {
        let row = (id, seq, compute, member_id, session, person, at);
        outbox::append(tx, &event(workspace_id, row, Some(Ended::Expired))).await?;
    }
    Ok(())
}

/// Ends every open session of a member that stopped or failed; how many. `tx` holds the member's organization and
/// workspace.
///
/// # Errors
/// The database.
pub async fn close_member(
    tx: &mut CrossOrgTx,
    (org_id, workspace_id, member_id): (Uuid, Uuid, Uuid),
) -> Result<usize, StoreError> {
    let rows: Vec<Changed> = sqlx::query_as(concat!(
        "UPDATE session_grants g SET closed_at = now(), version = g.version + 1 FROM compute_members m \
         WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.member_id = $3 AND g.closed_at IS NULL \
         AND m.org_id = g.org_id AND m.workspace_id = g.workspace_id AND m.id = g.member_id \
         RETURNING ",
        changed!()
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(member_id)
    .fetch_all(&mut **tx)
    .await?;
    say_ended(tx, workspace_id, rows, Ended::MemberGone).await
}

/// Says that the open sessions of a workspace whose grants were last renewed before `before` (microseconds since
/// 1970) expired, and marks them closed; the sweep then deletes their rows. `tx` holds the workspace.
pub(crate) async fn expire(
    tx: &mut CrossOrgTx,
    (org_id, workspace_id): (Uuid, Uuid),
    before: i64,
) -> Result<usize, StoreError> {
    let rows: Vec<Changed> = sqlx::query_as(concat!(
        "UPDATE session_grants g SET closed_at = now(), version = g.version + 1 FROM compute_members m \
         WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.renewed_at < to_timestamp($3::bigint / 1000000.0) \
         AND g.closed_at IS NULL AND m.org_id = g.org_id AND m.workspace_id = g.workspace_id AND m.id = g.member_id \
         RETURNING ",
        changed!()
    ))
    .bind(org_id)
    .bind(workspace_id)
    .bind(before)
    .fetch_all(&mut **tx)
    .await?;
    say_ended(tx, workspace_id, rows, Ended::Expired).await
}

async fn say_ended(
    tx: &mut CrossOrgTx,
    workspace_id: Uuid,
    rows: Vec<Changed>,
    ended: Ended,
) -> Result<usize, StoreError> {
    let count = rows.len();
    for row in rows {
        outbox::append_holder(tx, &event(workspace_id, row, Some(ended))).await?;
    }
    if count > 0 {
        outbox::wake_relay(tx).await?;
    }
    Ok(count)
}
