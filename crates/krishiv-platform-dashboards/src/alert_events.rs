// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' events in `alert_events`, of kind `chart`. An alert has at most one open event for each [`Subject`],
//! which the table's index holds to. Each function runs in the transaction that changes the alert or its state, after
//! that one locked the alert's row, so no open event outlives its alert.

use krishiv_platform_types::{AlertId, PlatformId};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alert_mails;

/// What an event is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Subject {
    /// The condition triggered.
    Condition,
    /// The run-as principal may not run it any more.
    RunAs,
}

impl Subject {
    const ALL: [Self; 2] = [Self::Condition, Self::RunAs];

    const fn word(self) -> &'static str {
        match self {
            Self::Condition => "alert",
            Self::RunAs => "alert_run_as",
        }
    }
}

/// Why an event closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// What it is about has ended.
    Resolved,
    /// Someone changed the alert or turned it off, so nothing is known of it.
    Changed,
}

/// The alert's id as its events and the API have it.
fn text(id: Uuid) -> String {
    AlertId::from_uuid(id).to_string()
}

/// Opens the alert's event of `subject` unless it is open, with the emails that say so. It has no figures: every member
/// reads events, and what an alert observed comes from what its run-as principal may read.
pub(crate) async fn open(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    subject: Subject,
) -> Result<(), sqlx::Error> {
    let opened: Option<i64> = sqlx::query_scalar(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, subject_id, \
                                   figures) \
         SELECT org_id, workspace_id, $4, name, 'chart', now(), $5, $4, '{}' FROM alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .bind(text(id))
    .bind(subject.word())
    .fetch_optional(&mut *conn)
    .await?;
    match opened {
        Some(event) => alert_mails::opened(conn, at, id, event).await,
        None => Ok(()),
    }
}

/// Closes the alert's event of `subject` when it is open, with the emails that say so.
pub(crate) async fn close(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    subject: Subject,
    why: Closed,
) -> Result<(), sqlx::Error> {
    close_of(conn, at, id, &[subject], why).await
}

/// Closes both of the alert's events, because the alert changed.
pub(crate) async fn close_all(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<(), sqlx::Error> {
    close_of(conn, at, id, &Subject::ALL, Closed::Changed).await
}

async fn close_of(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
    subjects: &[Subject],
    why: Closed,
) -> Result<(), sqlx::Error> {
    let kinds: Vec<&str> = subjects.iter().map(|subject| subject.word()).collect();
    let closed: Vec<i64> = sqlx::query_scalar(
        "UPDATE alert_events SET resolved_at = greatest(fired_at, now()) \
         WHERE org_id = $1 AND workspace_id = $2 AND kind = 'chart' AND rule_id = $3 AND subject_kind = ANY($4) \
           AND resolved_at IS NULL \
         RETURNING id",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(text(id))
    .bind(kinds)
    .fetch_all(&mut *conn)
    .await?;
    if closed.is_empty() {
        return Ok(());
    }
    alert_mails::closed(conn, at, &closed, why).await
}

/// Deletes the events of an alert that is deleted, and with them the emails not sent yet.
pub(crate) async fn delete(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND kind = 'chart' AND rule_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(text(id))
    .execute(conn)
    .await?;
    Ok(())
}
