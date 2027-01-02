// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whom an alert writes to (table `alert_recipients`): people of the workspace, chosen in the alert, no free address.
//!
//! A row is a choice, not a right. Someone who leaves the workspace or is deactivated keeps the row, is not shown and
//! gets no email ([`alert_mails`](crate::alert_mails) looks again before each), and both come back when they do.

use std::collections::BTreeSet;

use sqlx::PgConnection;
use uuid::Uuid;

use crate::alert_store::AlertError;

/// The most people an alert writes to.
pub const MAX_RECIPIENTS: usize = 20;

/// Has the alert write to `person` when that is an active person of the workspace, and to nobody otherwise: a service
/// principal has no address.
pub(crate) async fn default_for(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    alert: Uuid,
    person: Uuid,
) -> Result<(), sqlx::Error> {
    let people = eligible(conn, at, &[person]).await?;
    replace(conn, at, alert, &people).await?;
    Ok(())
}

/// Has the alert write to `people` and nobody else; whether that is a change. The caller holds the alert's row.
///
/// # Errors
/// [`AlertError::TooManyRecipients`], [`AlertError::RecipientTwice`] and [`AlertError::NoRecipient`] for one who is no
/// active person of the workspace; the database's.
pub async fn set(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    alert: Uuid,
    people: &[Uuid],
) -> Result<bool, AlertError> {
    if people.len() > MAX_RECIPIENTS {
        return Err(AlertError::TooManyRecipients);
    }
    if people.iter().collect::<BTreeSet<_>>().len() < people.len() {
        return Err(AlertError::RecipientTwice);
    }
    if eligible(conn, at, people).await?.len() < people.len() {
        return Err(AlertError::NoRecipient);
    }
    Ok(replace(conn, at, alert, people).await?)
}

/// Those of `people` who are active people of the workspace, as members or through a team.
async fn eligible(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    people: &[Uuid],
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT p.id FROM principals p \
         WHERE p.org_id = $1 AND p.id = ANY($3) AND p.kind = 'person' AND p.state = 'active' \
           AND EXISTS (SELECT 1 FROM workspace_memberships_of($2, p.id))",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(people)
    .fetch_all(conn)
    .await
}

async fn replace(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    alert: Uuid,
    people: &[Uuid],
) -> Result<bool, sqlx::Error> {
    let gone = sqlx::query(
        "DELETE FROM alert_recipients \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 AND principal_id <> ALL($4)",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(people)
    .execute(&mut *conn)
    .await?;
    let new = sqlx::query(
        "INSERT INTO alert_recipients (org_id, workspace_id, alert_id, principal_id) \
         SELECT $1, $2, $3, p FROM unnest($4::uuid[]) AS p ON CONFLICT DO NOTHING",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(people)
    .execute(&mut *conn)
    .await?;
    Ok(gone.rows_affected() + new.rows_affected() > 0)
}
