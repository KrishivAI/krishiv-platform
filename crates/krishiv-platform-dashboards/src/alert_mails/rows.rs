// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of `alert_mails`.

use std::time::Duration;

use krishiv_platform_store::{CrossOrgTx, StoreError, TenantTx};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::alert_events::Closed;

/// What an email says of its event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub(super) enum Change {
    Opened,
    Resolved,
    Changed,
}

/// An email that this copy claimed.
#[derive(Debug, sqlx::FromRow)]
pub(super) struct Taken {
    pub(super) event: i64,
    pub(super) person: Uuid,
    pub(super) change: Change,
    pub(super) alert: Uuid,
    /// How often it was tried, with this time.
    pub(super) attempts: i32,
    /// It was written more than a day ago.
    pub(super) old: bool,
}

/// What a letter needs.
#[derive(Debug, sqlx::FromRow)]
pub(super) struct Facts {
    pub(super) to: String,
    pub(super) alert: String,
    /// The event is of the run-as principal, not of the condition.
    pub(super) about_run_as: bool,
    /// When it opened or closed.
    pub(super) at: String,
    pub(super) workspace: String,
}

/// What came of an email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Sent,
    Skipped(&'static str),
    Failed(&'static str),
    /// It is tried again after the pause.
    Again(&'static str, Duration),
    /// It was not tried; it is after the pause.
    Waits(&'static str, Duration),
}

impl Outcome {
    /// The metric's word.
    pub(super) const fn word(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Skipped(_) => "skipped",
            Self::Failed(_) => "failed",
            Self::Again(..) | Self::Waits(..) => "retried",
        }
    }
}

/// Writes the emails of the event `event` of `alert`, which has just opened: one to each of the alert's people.
pub(crate) async fn opened(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    alert: Uuid,
    event: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO alert_mails (org_id, workspace_id, event_id, principal_id, change, alert_id) \
         SELECT org_id, workspace_id, $4, principal_id, 'opened', alert_id FROM alert_recipients \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(event)
    .execute(conn)
    .await?;
    Ok(())
}

/// Writes the emails of `events`, which have just closed: one to each person who was or will be told that it opened,
/// due no sooner than that email is. The openings are locked, so that what comes of one now is not missed.
pub(crate) async fn closed(
    conn: &mut PgConnection,
    at: (Uuid, Uuid),
    events: &[i64],
    why: Closed,
) -> Result<(), sqlx::Error> {
    let change = match why {
        Closed::Resolved => Change::Resolved,
        Closed::Changed => Change::Changed,
    };
    sqlx::query(
        "INSERT INTO alert_mails (org_id, workspace_id, event_id, principal_id, change, alert_id, next_at) \
         SELECT org_id, workspace_id, event_id, principal_id, $4, alert_id, \
                CASE WHEN state = 'pending' THEN greatest(next_at, now()) ELSE now() END \
         FROM alert_mails \
         WHERE org_id = $1 AND workspace_id = $2 AND event_id = ANY($3) AND change = 'opened' \
           AND state IN ('pending', 'sent') \
         ORDER BY event_id, principal_id FOR UPDATE",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(events)
    .bind(change)
    .execute(conn)
    .await?;
    Ok(())
}

/// At most `limit` workspaces with an email that is due, the longest due first, and at most `of_an_org` of one
/// organization: its mail server may be slow.
pub(super) async fn due_workspaces(
    tx: &mut CrossOrgTx,
    limit: i64,
    of_an_org: i64,
) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT org_id, workspace_id FROM ( \
             SELECT org_id, workspace_id, min(next_at) AS due, \
                    row_number() OVER (PARTITION BY org_id ORDER BY min(next_at)) AS place \
             FROM alert_mails WHERE state = 'pending' AND next_at <= now() GROUP BY org_id, workspace_id) w \
         WHERE place <= $2 ORDER BY due LIMIT $1",
    )
    .bind(limit)
    .bind(of_an_org)
    .fetch_all(&mut **tx)
    .await?)
}

/// Whether the person of the email `m` has an email `n` with `$condition` about another event of the same alert and the
/// same subject, one that is `$event` (newer `>`, older `<`) than `m`'s.
macro_rules! other_event {
    ($event:literal, $condition:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM alert_mails n \
                 JOIN alert_events ne ON ne.org_id = n.org_id AND ne.workspace_id = n.workspace_id \
                                     AND ne.id = n.event_id \
                 JOIN alert_events me ON me.org_id = m.org_id AND me.workspace_id = m.workspace_id \
                                     AND me.id = m.event_id AND me.subject_kind = ne.subject_kind \
                 WHERE n.org_id = m.org_id AND n.workspace_id = m.workspace_id AND n.principal_id = m.principal_id \
                   AND n.alert_id = m.alert_id AND n.event_id ",
            $event,
            " m.event_id AND ",
            $condition,
            ")"
        )
    };
}

/// Lets one copy at a time settle and claim the workspace's emails, until the transaction ends. A claim that another
/// copy has not committed yet cannot be seen, and an email of a newer event would go out beside an older one's.
pub(super) async fn one_copy(tx: &mut TenantTx, workspace: Uuid) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('alert_mails:' || $1::text, 0))")
        .bind(workspace)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Ends the due emails that are not to be sent, and answers how many it skipped and failed: one that a newer event of
/// the alert has overtaken, since what it says is not so any more; a closing whose opening the person did not get; and
/// one whose last of `attempts` attempts ended with the copy that made it.
pub(super) async fn settle(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    attempts: i32,
) -> Result<(u64, u64), StoreError> {
    let failed = sqlx::query(
        "UPDATE alert_mails SET state = 'failed', reason = 'interrupted', lease = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND state = 'pending' AND next_at <= now() AND attempts >= $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(attempts)
    .execute(&mut **tx)
    .await?;
    let overtaken = sqlx::query(concat!(
        "UPDATE alert_mails m SET state = 'skipped', reason = 'overtaken', lease = NULL \
         WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.state = 'pending' AND m.next_at <= now() AND ",
        other_event!(">", "n.change = 'opened' AND n.state IN ('pending', 'sent')")
    ))
    .bind(at.0)
    .bind(at.1)
    .execute(&mut **tx)
    .await?;
    let skipped = sqlx::query(
        "UPDATE alert_mails m SET state = 'skipped', reason = 'not_opened', lease = NULL \
         WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.state = 'pending' AND m.next_at <= now() \
           AND m.change <> 'opened' \
           AND EXISTS (SELECT 1 FROM alert_mails o \
                       WHERE o.org_id = m.org_id AND o.workspace_id = m.workspace_id AND o.event_id = m.event_id \
                         AND o.principal_id = m.principal_id AND o.change = 'opened' \
                         AND o.state IN ('failed', 'skipped'))",
    )
    .bind(at.0)
    .bind(at.1)
    .execute(&mut **tx)
    .await?;
    Ok((
        overtaken.rows_affected() + skipped.rows_affected(),
        failed.rows_affected(),
    ))
}

/// Claims at most `limit` due emails for the time `lasts`, the longest due first. A closing waits for its opening, and
/// an email waits while one of an older event is being sent, so the last one that arrives is the newest.
pub(super) async fn claim(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    lease: Uuid,
    lasts: Duration,
    limit: i64,
) -> Result<Vec<Taken>, StoreError> {
    let mut taken: Vec<Taken> = sqlx::query_as(concat!(
        "WITH due AS ( \
             SELECT m.event_id, m.principal_id, m.change FROM alert_mails m \
             WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.state = 'pending' AND m.next_at <= now() \
               AND (m.change = 'opened' OR NOT EXISTS ( \
                   SELECT 1 FROM alert_mails o \
                   WHERE o.org_id = m.org_id AND o.workspace_id = m.workspace_id AND o.event_id = m.event_id \
                     AND o.principal_id = m.principal_id AND o.change = 'opened' AND o.state = 'pending')) \
               AND NOT ",
        other_event!("<", "n.state = 'pending' AND n.lease IS NOT NULL AND n.next_at > now()"),
        " ORDER BY m.next_at, m.event_id, m.principal_id LIMIT $3 FOR UPDATE SKIP LOCKED) \
         UPDATE alert_mails m \
         SET attempts = attempts + 1, lease = $4, next_at = now() + make_interval(secs => $5) FROM due \
         WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.event_id = due.event_id \
           AND m.principal_id = due.principal_id AND m.change = due.change \
         RETURNING m.event_id AS event, m.principal_id AS person, m.change, m.alert_id AS alert, m.attempts, \
                   m.created_at < now() - interval '1 day' AS old"
    ))
    .bind(at.0)
    .bind(at.1)
    .bind(limit)
    .bind(lease)
    .bind(lasts.as_secs_f64())
    .fetch_all(&mut **tx)
    .await?;
    taken.sort_by_key(|mail| (mail.event, mail.person));
    Ok(taken)
}

/// Gives back what `lease` holds and was not begun: due at once, and not a used attempt.
pub(super) async fn release(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    lease: Uuid,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE alert_mails SET attempts = attempts - 1, lease = NULL, next_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND lease = $3 AND state = 'pending'",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(lease)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What the letter needs, when the person may still get it: the alert names them, and they are an active person of the
/// workspace, which is active too.
pub(super) async fn facts(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    mail: &Taken,
) -> Result<Option<Facts>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT p.email AS \"to\", e.rule_name AS alert, e.subject_kind = 'alert_run_as' AS about_run_as, \
                to_char((CASE WHEN $6 THEN e.fired_at ELSE coalesce(e.resolved_at, e.fired_at) END) \
                        AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI \"UTC\"') AS at, \
                w.name AS workspace \
         FROM alert_events e \
         JOIN alert_recipients r ON r.org_id = e.org_id AND r.workspace_id = e.workspace_id AND r.alert_id = $4 \
                                AND r.principal_id = $5 \
         JOIN principals p ON p.org_id = r.org_id AND p.id = r.principal_id AND p.kind = 'person' \
                          AND p.state = 'active' \
         JOIN workspaces w ON w.org_id = e.org_id AND w.id = e.workspace_id AND w.state = 'active' \
                          AND w.deleted_at IS NULL \
         JOIN organizations o ON o.id = e.org_id AND o.state = 'active' AND o.deleted_at IS NULL \
         WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.id = $3 \
           AND EXISTS (SELECT 1 FROM workspace_memberships_of($2, $5))",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(mail.event)
    .bind(mail.alert)
    .bind(mail.person)
    .bind(mail.change == Change::Opened)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Writes what came of an email, while `lease` still holds it; whether it did. The closing that waits for an opening is
/// due when that one is, or at once when that one has ended.
pub(super) async fn end(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    mail: &Taken,
    lease: Uuid,
    outcome: Outcome,
) -> Result<bool, StoreError> {
    let (state, reason, pause, tried) = match outcome {
        Outcome::Sent => ("sent", None, Duration::ZERO, true),
        Outcome::Skipped(reason) => ("skipped", Some(reason), Duration::ZERO, true),
        Outcome::Failed(reason) => ("failed", Some(reason), Duration::ZERO, true),
        Outcome::Again(reason, pause) => ("pending", Some(reason), pause, true),
        Outcome::Waits(reason, pause) => ("pending", Some(reason), pause, false),
    };
    let ended = sqlx::query(
        "UPDATE alert_mails SET state = $7, reason = $8, lease = NULL, next_at = now() + make_interval(secs => $9), \
                attempts = CASE WHEN $10 THEN attempts ELSE attempts - 1 END \
         WHERE org_id = $1 AND workspace_id = $2 AND event_id = $3 AND principal_id = $4 AND change = $5 \
           AND lease = $6 AND state = 'pending'",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(mail.event)
    .bind(mail.person)
    .bind(mail.change)
    .bind(lease)
    .bind(state)
    .bind(reason)
    .bind(pause.as_secs_f64())
    .bind(tried)
    .execute(&mut **tx)
    .await?;
    let kept = ended.rows_affected() == 1;
    if kept && mail.change == Change::Opened {
        sqlx::query(
            "UPDATE alert_mails SET next_at = now() + make_interval(secs => $5) \
             WHERE org_id = $1 AND workspace_id = $2 AND event_id = $3 AND principal_id = $4 \
               AND change <> 'opened' AND state = 'pending'",
        )
        .bind(at.0)
        .bind(at.1)
        .bind(mail.event)
        .bind(mail.person)
        .bind(pause.as_secs_f64())
        .execute(&mut **tx)
        .await?;
    }
    Ok(kept)
}
