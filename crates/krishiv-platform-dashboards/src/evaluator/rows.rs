// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the evaluator reads and writes. Every time is the database's.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::statement_read::ReadRows;
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{CrossOrgTx, StoreError, TenantTx};
use krishiv_platform_types::{ComputeId, PersonId, PlatformId, ServicePrincipalId};
use uuid::Uuid;

use super::{KRISHIV_ALERT_QUERY_INVALID, KRISHIV_ALERT_RUN_AS_REFUSED};
use crate::alert::Alert;
use crate::alert_events::{self, Closed, Subject};
use crate::alert_store::AlertCopy;
use crate::judge::{self, Finding, Rows, Standing, State};

/// The workspaces that a pass starts alerts in, and those it collects in; more than these wait for the next pass.
const WORKSPACES: i64 = 1000;
/// The evaluations kept of an alert.
const KEPT: i64 = 1000;
/// The longest error class the table takes.
const CLASS_CHARS: usize = 128;

/// An evaluation under way.
pub(super) struct Claim {
    pub(super) alert_id: Uuid,
    pub(super) statement_id: Uuid,
    /// The alert is not the one that the statement was started for, or is off or deleted.
    pub(super) stale: bool,
    /// It is past its 15 minutes.
    pub(super) late: bool,
}

/// An alert that is due, with the due time that was read, in microseconds since the epoch.
pub(super) struct Due {
    pub(super) alert_id: Uuid,
    at_micros: i64,
}

/// An enabled alert. Its row is locked against a save until the transaction ends.
pub(super) struct Enabled {
    pub(super) version: i64,
    pub(super) run_as: Uuid,
    /// `None` when the stored documents do not read.
    pub(super) copy: Option<AlertCopy>,
}

/// Why a due alert runs nothing.
pub(super) struct Refusal {
    pub(super) version: i64,
    pub(super) principal: Uuid,
    pub(super) class: &'static str,
    /// The compute on which the run-as principal was denied, for the audit record.
    pub(super) denied: Option<Uuid>,
    /// The audit record's reason.
    pub(super) reason: &'static str,
}

/// How an evaluation's statement ended.
pub(super) enum Ended {
    Rows(ReadRows),
    Failed(String),
}

/// The workspaces with an alert that is due and not being evaluated, the longest due first.
pub(super) async fn due_workspaces(tx: &mut CrossOrgTx) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT org_id, workspace_id FROM alert_states \
         WHERE started_at IS NULL AND next_due_at <= now() \
         GROUP BY org_id, workspace_id ORDER BY min(next_due_at) LIMIT $1",
    )
    .bind(WORKSPACES)
    .fetch_all(&mut **tx)
    .await?)
}

/// The workspaces with an evaluation under way. In a random order: one whose statements give no answer stays in the
/// list, and by age it would be before the others at every pass.
pub(super) async fn running_workspaces(
    tx: &mut CrossOrgTx,
) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT org_id, workspace_id FROM alert_states WHERE started_at IS NOT NULL \
         GROUP BY org_id, workspace_id ORDER BY random() LIMIT $1",
    )
    .bind(WORKSPACES)
    .fetch_all(&mut **tx)
    .await?)
}

/// The alerts of the install that fire.
pub(super) async fn firing(tx: &mut CrossOrgTx) -> Result<u64, StoreError> {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM alert_states WHERE firing")
        .fetch_one(&mut **tx)
        .await?;
    Ok(count.unsigned_abs())
}

/// The workspace's evaluations under way, oldest first.
pub(super) async fn claims(tx: &mut TenantTx, at: (Uuid, Uuid)) -> Result<Vec<Claim>, StoreError> {
    let rows: Vec<(Uuid, Uuid, bool, bool)> = sqlx::query_as(
        "SELECT s.alert_id, s.statement_id, \
                a.version <> s.alert_version OR NOT a.enabled OR a.deleted_at IS NOT NULL, \
                s.started_at < now() - interval '15 minutes' \
         FROM alert_states s \
         JOIN alerts a ON a.org_id = s.org_id AND a.workspace_id = s.workspace_id AND a.id = s.alert_id \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.statement_id IS NOT NULL ORDER BY s.started_at",
    )
    .bind(at.0)
    .bind(at.1)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(alert_id, statement_id, stale, late)| Claim {
            alert_id,
            statement_id,
            stale,
            late,
        })
        .collect())
}

/// At most `limit` alerts that are due and not being evaluated, the longest due first.
pub(super) async fn due(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    limit: i64,
) -> Result<Vec<Due>, StoreError> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT alert_id, (extract(epoch FROM next_due_at) * 1000000)::bigint FROM alert_states \
         WHERE org_id = $1 AND workspace_id = $2 AND statement_id IS NULL AND next_due_at <= now() \
         ORDER BY next_due_at, alert_id LIMIT $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(alert_id, at_micros)| Due {
            alert_id,
            at_micros,
        })
        .collect())
}

/// The alert when it is on, its row locked `FOR SHARE`.
pub(super) async fn enabled(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<Enabled>, StoreError> {
    let row: Option<(i64, Uuid, String, String)> = sqlx::query_as(
        "SELECT version, run_as, document::text, query_document::text FROM alerts \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND enabled AND deleted_at IS NULL FOR SHARE",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(version, run_as, document, query)| Enabled {
        version,
        run_as,
        copy: copy(version, &document, &query),
    }))
}

fn copy(version: i64, document: &str, query: &str) -> Option<AlertCopy> {
    Some(AlertCopy {
        document: serde_json::from_str(document).ok()?,
        query: serde_json::from_str(query).ok()?,
        version: u64::try_from(version).ok()?,
    })
}

/// Claims the alert for a statement (its id and the alert's version) and sets when it is due again. Returns how
/// long after its due time that is, or `None` when another pass was first or the workspace has `most` evaluations under
/// way.
pub(super) async fn claim(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    due: &Due,
    (statement, version): (Uuid, i64),
    every_minutes: u32,
    most: i64,
) -> Result<Option<Duration>, StoreError> {
    // Until the transaction ends, no other pass counts the workspace's evaluations: a pass that outlived its lease can
    // overlap the next one. A statement of its own, so the count below sees what the one before committed.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('alert_evaluations:' || $1::text, 0))",
    )
    .bind(at.1)
    .execute(&mut **tx)
    .await?;
    let late: Option<i64> = sqlx::query_scalar(
        "UPDATE alert_states SET statement_id = $4, started_at = now(), alert_version = $5, \
                next_due_at = now() + $6 * interval '1 minute' \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 \
           AND statement_id IS NULL AND next_due_at <= now() \
           AND (SELECT count(*) FROM alert_states r \
                WHERE r.org_id = $1 AND r.workspace_id = $2 AND r.statement_id IS NOT NULL) < $7 \
         RETURNING (extract(epoch FROM now()) * 1000000)::bigint - $8",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(due.alert_id)
    .bind(statement)
    .bind(version)
    .bind(i64::from(every_minutes))
    .bind(most)
    .bind(due.at_micros)
    .fetch_optional(&mut **tx)
    .await?;
    if late.is_some() {
        // Its run-as principal may run it.
        alert_events::close(tx, at, due.alert_id, Subject::RunAs, Closed::Resolved).await?;
    }
    Ok(late.map(|micros| Duration::from_micros(u64::try_from(micros).unwrap_or(0))))
}

/// Frees the alert from this claim.
pub(super) async fn clear(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    claim: &Claim,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE alert_states SET statement_id = NULL, started_at = NULL, alert_version = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 AND statement_id = $4",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(claim.alert_id)
    .bind(claim.statement_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Where an alert stands, with the transaction's time.
struct Now {
    standing: Standing,
    micros: i64,
    /// The alert's version that the claim is of.
    version: Option<i64>,
}

/// `state`, `state_since`, `holds_since`, `firing`, the transaction's time and `alert_version`.
type StandingRow = (String, i64, Option<i64>, bool, i64, Option<i64>);

/// The alert's state, locked, when the row still has this claim's statement, or none and the due time that was read.
async fn standing(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    alert: Uuid,
    statement: Option<Uuid>,
    due_micros: Option<i64>,
) -> Result<Option<Now>, StoreError> {
    let row: Option<StandingRow> = sqlx::query_as(
        "SELECT state, (extract(epoch FROM state_since) * 1000000)::bigint, \
                (extract(epoch FROM holds_since) * 1000000)::bigint, firing, \
                (extract(epoch FROM now()) * 1000000)::bigint, alert_version \
         FROM alert_states WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 \
           AND statement_id IS NOT DISTINCT FROM $4 \
           AND ($5::bigint IS NULL OR next_due_at = timestamptz 'epoch' + $5 * interval '1 microsecond') \
         FOR UPDATE",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(statement)
    .bind(due_micros)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(
        |(state, state_since, holds_since, firing, micros, version)| {
            let state = State::of_word(&state)
                .ok_or_else(|| StoreError::Schema("an alert's state is not known".to_owned()))?;
            Ok(Now {
                standing: Standing {
                    state,
                    state_since,
                    holds_since,
                    firing,
                },
                micros,
                version,
            })
        },
    )
    .transpose()
}

/// One evaluation to keep.
struct Evaluation<'a> {
    version: i64,
    state: State,
    observed: Option<f64>,
    class: Option<&'a str>,
}

/// Writes the evaluation and the state after it, and frees the alert. The evaluation started when the claim did,
/// or now when there is none.
async fn keep(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    alert: Uuid,
    evaluation: &Evaluation<'_>,
    after: Standing,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, observed, \
                                        statement_id, error_class, started_at, ended_at) \
         SELECT org_id, workspace_id, alert_id, $4, $5, $6, $7, statement_id, $8, COALESCE(started_at, now()), now() \
         FROM alert_states WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(Uuid::now_v7())
    .bind(evaluation.version)
    .bind(evaluation.state.word())
    .bind(evaluation.observed)
    .bind(evaluation.class)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE alert_states SET state = $4, state_since = timestamptz 'epoch' + $5 * interval '1 microsecond', \
                holds_since = timestamptz 'epoch' + $6 * interval '1 microsecond', firing = $7, \
                last_evaluated_at = now(), statement_id = NULL, started_at = NULL, alert_version = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(after.state.word())
    .bind(after.state_since)
    .bind(after.holds_since)
    .bind(after.firing)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM alert_evaluations WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 \
           AND (started_at, id) <= (SELECT started_at, id FROM alert_evaluations \
                WHERE org_id = $1 AND workspace_id = $2 AND alert_id = $3 \
                ORDER BY started_at DESC, id DESC OFFSET $4 LIMIT 1)",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(alert)
    .bind(KEPT)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records how the claim's statement ended, or only frees the alert when it has changed since the claim.
/// Returns the state after an evaluation that was kept.
pub(super) async fn record(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    claim: &Claim,
    ended: Ended,
) -> Result<Option<State>, StoreError> {
    let alert = enabled(tx, at, claim.alert_id).await?;
    let Some(now) = standing(tx, at, claim.alert_id, Some(claim.statement_id), None).await? else {
        return Ok(None);
    };
    let Some(alert) = alert.filter(|alert| Some(alert.version) == now.version) else {
        clear(tx, at, claim).await?;
        return Ok(None);
    };
    let document = alert.copy.as_ref().map(|copy| &copy.document);
    let (after, observed, class) = judged(now.standing, document, ended, now.micros);
    let evaluation = Evaluation {
        version: alert.version,
        state: after.state,
        observed,
        class: class.as_deref(),
    };
    keep(tx, at, claim.alert_id, &evaluation, after).await?;
    if after.state == State::Triggered {
        alert_events::open(tx, at, claim.alert_id, Subject::Condition).await?;
    } else if !after.firing {
        alert_events::close(tx, at, claim.alert_id, Subject::Condition, Closed::Resolved).await?;
    }
    Ok(Some(after.state))
}

/// Where the alert stands after this end, the number compared and an error's class.
fn judged(
    standing: Standing,
    alert: Option<&Alert>,
    ended: Ended,
    now: i64,
) -> (Standing, Option<f64>, Option<String>) {
    let (alert, rows) = match (alert, ended) {
        (Some(alert), Ended::Rows(rows)) => (alert, rows),
        (None, Ended::Rows(_)) => {
            let class = KRISHIV_ALERT_QUERY_INVALID.to_owned();
            return (standing.failed(now), None, Some(class));
        }
        (_, Ended::Failed(class)) => {
            let class = class.chars().take(CLASS_CHARS).collect();
            return (standing.failed(now), None, Some(class));
        }
    };
    let found = judge::read(
        &alert.condition,
        Rows {
            columns: &rows.columns,
            rows: &rows.rows,
            whole: rows.whole,
        },
    );
    let observed = match &found {
        Ok(Finding::Holds { observed } | Finding::Not { observed }) => *observed,
        Ok(Finding::NoData) | Err(_) => None,
    };
    let class = found.as_ref().err().map(|e| e.class().to_owned());
    (standing.after(alert, found, now), observed, class)
}

/// Records that a due alert may not run and sets when it is asked about again. `false`, with nothing written, when
/// the alert was changed or handled since its due time was read.
pub(super) async fn refuse(
    tx: &mut TenantTx,
    at: (Uuid, Uuid),
    due: &Due,
    refusal: &Refusal,
) -> Result<bool, StoreError> {
    let alert = enabled(tx, at, due.alert_id).await?;
    if alert.is_none_or(|alert| alert.version != refusal.version) {
        return Ok(false);
    }
    let Some(now) = standing(tx, at, due.alert_id, None, Some(due.at_micros)).await? else {
        return Ok(false);
    };
    let after = now.standing.failed(now.micros);
    let evaluation = Evaluation {
        version: refusal.version,
        state: after.state,
        observed: None,
        class: Some(refusal.class),
    };
    keep(tx, at, due.alert_id, &evaluation, after).await?;
    if refusal.class == KRISHIV_ALERT_RUN_AS_REFUSED {
        alert_events::open(tx, at, due.alert_id, Subject::RunAs).await?;
    }
    // The period from the stored document, which may be one that does not read.
    sqlx::query(
        "UPDATE alert_states s \
         SET next_due_at = now() + interval '1 minute' * LEAST(GREATEST( \
                CASE WHEN jsonb_typeof(a.document->'every_minutes') = 'number' \
                     THEN (a.document->>'every_minutes')::numeric ELSE 60 END, 1), 1440)::int \
         FROM alerts a WHERE a.org_id = s.org_id AND a.workspace_id = s.workspace_id AND a.id = s.alert_id \
           AND s.org_id = $1 AND s.workspace_id = $2 AND s.alert_id = $3",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(due.alert_id)
    .execute(&mut **tx)
    .await?;
    if let Some(compute) = refusal.denied {
        count_refusal(tx, at.0, refusal, compute).await?;
    }
    Ok(true)
}

/// Counts the denied run like any other, with its audit record while the minute's limit has room.
async fn count_refusal(
    tx: &mut TenantTx,
    org: Uuid,
    refusal: &Refusal,
    compute: Uuid,
) -> Result<(), StoreError> {
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM principals WHERE org_id = $1 AND id = $2")
            .bind(org)
            .bind(refusal.principal)
            .fetch_optional(&mut **tx)
            .await?;
    let service = || ServicePrincipalId::from_uuid(refusal.principal).to_string();
    let (principal, kind) = match kind.as_deref() {
        Some("service") => (service(), PrincipalKind::Service),
        Some("agent") => (service(), PrincipalKind::Agent),
        _ => (
            PersonId::from_uuid(refusal.principal).to_string(),
            PrincipalKind::Person,
        ),
    };
    let compute = ComputeId::from_uuid(compute).to_string();
    let denial = Denial::Data {
        principal_id: &principal,
        action: RUN_ACTION,
        object_id: &compute,
        reason_class: KRISHIV_ALERT_RUN_AS_REFUSED,
    };
    let id = Uuid::now_v7();
    let now = Timestamp::now().as_second();
    let minute = Timestamp::from_second(now - now.rem_euclid(60))
        .map_err(|_| StoreError::Schema("a denial's minute is out of range".to_owned()))?;
    if count_denial(tx, &denial, minute, id).await? == Verdict::CountOnly {
        return Ok(());
    }
    let outcome = Outcome::Denied {
        chain: None,
        reason_class: Some(refusal.reason),
    };
    let mut record = AuditRecord::new(id, RecordTable::Workspace, RUN_ACTION, outcome);
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    record.object = Some(Object {
        kind: "compute",
        id: Some(&compute),
        name: None,
    });
    record.privilege = Some("RUN");
    record.compute_id = Some(&compute);
    audit::write_record(tx, &record).await?;
    Ok(())
}

/// The action of running a statement, as the audit log has it for a caller's own.
const RUN_ACTION: &str = "compute.run";
