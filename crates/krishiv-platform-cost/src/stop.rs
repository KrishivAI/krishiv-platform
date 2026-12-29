// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! When a budget stops the running queries of its scope: the row of `budget_stops`, its events and what the status
//! says of it. This crate only decides; the statements are cancelled by a work of the computes crate that reads the
//! row.
//!
//! The row follows the level and not the alerts: it goes when the budget is no longer over its amount. Two
//! evaluations at least [`CONFIRM`] apart must find it over, so an hour that is put right at once stops nothing. A
//! confirmed row holds for [`HOLDS`], so an evaluation that no longer runs ends the cancels too.
//!
//! Every function here expects the budget's row to be locked: `budgets` is always locked before `budget_stops`.

use jiff::Timestamp;
use jiff::civil::Date;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{BudgetId, ComputeId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::budgets::BudgetScope;
use crate::evaluate::Spending;
use crate::watch::{HOUR, Held, Key, date, decode};

/// The time between the first evaluation that finds a budget over and the one that confirms it.
const CONFIRM: &str = "4 minutes";
/// How long a confirmed row cancels without another evaluation.
const HOLDS: &str = "11 minutes";

/// Why a stop ended, as its event says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The budget is no longer over its amount, or that cannot be worked out.
    NotOver,
    /// Its month is over.
    Month,
    /// What it counts is gone.
    Scope,
    /// Somebody changed the budget.
    Changed,
    /// Somebody deleted the budget.
    Deleted,
}

impl Ended {
    const fn word(self) -> &'static str {
        match self {
            Self::NotOver => "not_over",
            Self::Month => "month_ended",
            Self::Scope => "scope_deleted",
            Self::Changed => "budget_changed",
            Self::Deleted => "budget_deleted",
        }
    }
}

/// Writes, confirms, extends or ends the stop of a budget after an evaluation of `month`, the month of now. Answers
/// how many events it appended.
pub(crate) async fn decide(
    tx: &mut TenantTx,
    key: Key,
    held: &mut Held,
    month: Date,
    spending: Option<Spending>,
) -> Result<usize, StoreError> {
    let system = json!({ "system": "cost.budget_evaluate" });
    let kept: Option<String> = sqlx::query_scalar(
        "SELECT month::text FROM budget_stops WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .fetch_optional(&mut **tx)
    .await?;
    let mut sent = 0;
    if let Some(kept) = &kept
        && date(kept)? != month
    {
        sent += usize::from(end(tx, key, held, &system, Ended::Month).await?);
    }
    let over = spending.filter(|s| held.cancels && s.spent >= amount(held));
    let ended = match over {
        None => Some(Ended::NotOver),
        Some(_) if !scope_is_there(tx, key, held).await? => Some(Ended::Scope),
        Some(_) => None,
    };
    if let Some(why) = ended {
        sent += usize::from(end(tx, key, held, &system, why).await?);
        return Ok(sent);
    }
    let spent = over.map_or(0, |s| s.spent / HOUR);
    // The times are the database's: `now()` is the start of this transaction for both the row and the comparison.
    let confirmed: Option<bool> = sqlx::query_scalar(
        "WITH before AS (SELECT confirmed_at FROM budget_stops \
                         WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3) \
         INSERT INTO budget_stops AS s \
             (org_id, workspace_id, budget_id, month, spent, amount, include_jobs, dimension, value) \
         VALUES ($1, $2, $3, $4::text::date, $5, $6, $7, $8, $9) \
         ON CONFLICT (org_id, workspace_id, budget_id) DO UPDATE SET \
             spent = excluded.spent, \
             confirmed_at = CASE WHEN now() >= s.over_since + $10::text::interval \
                                 THEN coalesce(s.confirmed_at, now()) END, \
             valid_until = CASE WHEN now() >= s.over_since + $10::text::interval \
                                THEN now() + $11::text::interval END \
         RETURNING s.confirmed_at IS NOT NULL \
                   AND NOT EXISTS (SELECT 1 FROM before WHERE before.confirmed_at IS NOT NULL)",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(month.to_string())
    .bind(i64::try_from(spent).map_err(decode)?)
    .bind(held.amount)
    .bind(held.include_jobs)
    .bind(&held.dimension)
    .bind(&held.value)
    .bind(CONFIRM)
    .bind(HOLDS)
    .fetch_one(&mut **tx)
    .await?;
    if confirmed == Some(true) {
        let unit = held.unit_words();
        let text = format!(
            "{spent} of {} {unit} are used in {}. Running console and agent queries are being stopped. Queries of \
             notebooks and other clients are not.",
            held.amount,
            month.strftime("%Y-%m"),
        );
        let title = format!("Budget {} is used up: it stops queries", held.name);
        let mut data = about(key, held, month, i64::try_from(spent).map_err(decode)?)?;
        data["title"] = title.into();
        data["text"] = text.into();
        append(tx, key, held, "budget.stop_started", &system, &data).await?;
        sent += 1;
    }
    Ok(sent)
}

/// Deletes the stop of a budget, if it has one, and appends its event with the counts. One that was never confirmed
/// has stopped nothing and goes without an event. Answers whether it sent one.
pub(crate) async fn end(
    tx: &mut TenantTx,
    key: Key,
    held: &mut Held,
    actor: &Value,
    why: Ended,
) -> Result<bool, StoreError> {
    let row = sqlx::query(
        "DELETE FROM budget_stops WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 \
         RETURNING month::text AS month, spent, confirmed_at IS NOT NULL AS confirmed, \
                   (extract(epoch FROM confirmed_at) * 1000000)::bigint AS confirmed_us, \
                   cancelled, failed, not_cancellable, \
                   (extract(epoch FROM last_cancel_at) * 1000000)::bigint AS last_cancel_us",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(false) };
    if !row.try_get::<bool, _>("confirmed")? {
        return Ok(false);
    }
    let month = date(&row.try_get::<String, _>("month")?)?;
    let cancelled: i64 = row.try_get("cancelled")?;
    let mut data = about(key, held, month, row.try_get("spent")?)?;
    data["title"] = format!("Budget {} no longer stops queries", held.name).into();
    data["text"] = format!(
        "It stopped {cancelled} {} in {}.",
        if cancelled == 1 { "query" } else { "queries" },
        month.strftime("%Y-%m")
    )
    .into();
    data["reason"] = why.word().into();
    data["stopping_since"] = json!(at(row.try_get("confirmed_us")?)?.map(|t| t.to_string()));
    data["cancelled"] = cancelled.into();
    data["failed"] = row.try_get::<i64, _>("failed")?.into();
    data["not_cancellable"] = row.try_get::<i64, _>("not_cancellable")?.into();
    data["last_cancel_at"] = json!(at(row.try_get("last_cancel_us")?)?.map(|t| t.to_string()));
    append(tx, key, held, "budget.stop_ended", actor, &data).await?;
    Ok(true)
}

/// What the status of a budget says of its stop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Standing {
    /// Since when it stops queries; `None` while it does not.
    pub since: Option<Timestamp>,
    /// The statements that it stopped.
    pub cancelled: i64,
    /// The cancels that got no answer.
    pub failed: i64,
    /// The statements that it leaves alone.
    pub not_cancellable: i64,
    /// Its last cancel.
    pub last_cancel_at: Option<Timestamp>,
    /// The running queries of the scope that the platform did not submit.
    pub without_statement: i64,
    /// The computes of the scope whose running queries do not say what they have used.
    pub no_progress: Vec<String>,
}

/// The stop of a budget in `month`: its row, or else the last one that ended in that month. A row past its
/// `valid_until` stops nothing any more: it keeps its counts and has no `since`.
pub(crate) async fn standing(
    tx: &mut TenantTx,
    key: Key,
    held: &Held,
    month: Date,
) -> Result<Standing, StoreError> {
    let row = sqlx::query(
        "SELECT (extract(epoch FROM CASE WHEN valid_until > now() THEN confirmed_at END) * 1000000)::bigint AS since, \
                cancelled, failed, not_cancellable, \
                (extract(epoch FROM last_cancel_at) * 1000000)::bigint AS last \
         FROM budget_stops \
         WHERE org_id = $1 AND workspace_id = $2 AND budget_id = $3 AND month = $4::text::date \
           AND confirmed_at IS NOT NULL",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(key.id)
    .bind(month.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    let row = if row.is_some() {
        row
    } else {
        sqlx::query(
            "SELECT NULL::bigint AS since, (data->>'cancelled')::bigint AS cancelled, \
                    (data->>'failed')::bigint AS failed, (data->>'not_cancellable')::bigint AS not_cancellable, \
                    (extract(epoch FROM (data->>'last_cancel_at')::timestamptz) * 1000000)::bigint AS last \
             FROM outbox \
             WHERE org_id = $1 AND workspace_id = $2 AND subject_type = 'budget' AND subject_id = $3 \
               AND type = 'budget.stop_ended' AND data->>'month' = $4 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .bind(month.strftime("%Y-%m").to_string())
        .fetch_optional(&mut **tx)
        .await?
    };
    let mut standing = match row {
        None => Standing::default(),
        Some(row) => Standing {
            since: at(row.try_get("since")?)?,
            cancelled: row.try_get("cancelled")?,
            failed: row.try_get("failed")?,
            not_cancellable: row.try_get("not_cancellable")?,
            last_cancel_at: at(row.try_get("last")?)?,
            ..Standing::default()
        },
    };
    if held.cancels {
        running(tx, key, held, &mut standing).await?;
    }
    Ok(standing)
}

/// The running queries of a budget's scope that it cannot stop, and the computes that do not say what theirs use.
///
/// No compute belongs to a team yet, so a team's budget finds none here; the cancel work has the same rule.
async fn running(
    tx: &mut TenantTx,
    key: Key,
    held: &Held,
    standing: &mut Standing,
) -> Result<(), StoreError> {
    let (without, silent): (i64, Vec<String>) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE NOT EXISTS ( \
                    SELECT 1 FROM console_statements s \
                    WHERE s.org_id = q.org_id AND s.workspace_id = q.workspace_id \
                      AND s.operation_id::text = q.query_id AND s.session_id::text = q.session_id \
                      AND s.compute_id::text = q.compute_id)), \
                coalesce(array_agg(DISTINCT q.compute_id ORDER BY q.compute_id) FILTER ( \
                    WHERE q.progress IS NULL AND q.started_at < now() - interval '1 minute'), '{}') \
         FROM query_live q \
         WHERE q.org_id = $1 AND q.workspace_id = $2 AND q.state = 'running' \
           AND ($3 = 'workspace' OR ($3 = 'compute' AND q.compute_id = $4))",
    )
    .bind(key.org)
    .bind(key.workspace)
    .bind(&held.dimension)
    .bind(&held.value)
    .fetch_one(&mut **tx)
    .await?;
    standing.without_statement = without;
    standing.no_progress = silent
        .into_iter()
        // The records keep a compute as its UUID's text; a name that is none is shown as it is.
        .map(|id| match id.parse::<Uuid>() {
            Ok(uuid) => ComputeId::from_uuid(uuid).to_string(),
            Err(_) => id,
        })
        .collect();
    Ok(())
}

/// The amount on the scale of [`Spending`].
pub(crate) fn amount(held: &Held) -> u64 {
    held.amount.unsigned_abs().saturating_mul(HOUR)
}

/// Whether the team or compute that a budget counts is still there. A budget of a tag never stops anything.
pub(crate) async fn scope_is_there(
    tx: &mut TenantTx,
    key: Key,
    held: &Held,
) -> Result<bool, StoreError> {
    let found = match held.dimension.as_str() {
        "workspace" => true,
        "team" => {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'team')",
            )
            .bind(key.org)
            .bind(held.value.parse::<Uuid>().map_err(decode)?)
            .fetch_one(&mut **tx)
            .await?
        }
        "compute" => {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM computes \
                                WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL)",
            )
            .bind(key.org)
            .bind(key.workspace)
            .bind(held.value.parse::<Uuid>().map_err(decode)?)
            .fetch_one(&mut **tx)
            .await?
        }
        _ => false,
    };
    Ok(found)
}

/// What both events carry: all that the sender needs, since it cannot read a budget. No person and no query.
fn about(key: Key, held: &Held, month: Date, spent: i64) -> Result<Value, StoreError> {
    let budget = BudgetId::from_uuid(key.id).to_string();
    Ok(json!({
        "budget_id": budget,
        "destination_ids": held.destinations,
        "link": format!("/w/{}/budgets/{budget}", WorkspaceId::from_uuid(key.workspace)),
        "name": held.name,
        "scope": BudgetScope::stored(&held.dimension, &held.value)?,
        "unit": held.unit,
        "amount": held.amount,
        "month": month.strftime("%Y-%m").to_string(),
        "spent": spent,
        "include_jobs": held.include_jobs,
    }))
}

async fn append(
    tx: &mut TenantTx,
    key: Key,
    held: &mut Held,
    kind: &str,
    actor: &Value,
    data: &Value,
) -> Result<(), StoreError> {
    held.next_event(tx, key).await?;
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: kind.to_owned(),
            workspace_id: Some(key.workspace),
            subject_type: "budget".to_owned(),
            subject_id: key.id,
            seq: held.event_seq,
            actor: actor.to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

fn at(microseconds: Option<i64>) -> Result<Option<Timestamp>, StoreError> {
    microseconds
        .map(|us| Timestamp::from_microsecond(us).map_err(decode))
        .transpose()
}
