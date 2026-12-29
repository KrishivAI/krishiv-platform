// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The evaluator of the alert rules (OP-1 piece 5): one housekeeping task every 60 s. The loop's cross-organization
//! transaction only finds the workspaces with rules; each is read and written in its own workspace transaction. A
//! pass holds a `FOR SHARE` lock on the rules it looks at, so a delete or a disable waits for it or makes it skip the
//! rule. It never runs a query on a compute. A step takes a few workspaces, so that a pass over many of them renews
//! the housekeeping lease between steps and ends.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::alerts::{Kind, compute_of};
use crate::figures::own_words;

const NAME: &str = "records.alert_rules";
const PERIOD: SignedDuration = SignedDuration::from_secs(60);
/// How far back a single record still opens an event.
const LOOK_BACK_US: i64 = 3_600_000_000;
/// The workspaces one step evaluates.
const BATCH: u32 = 8;
/// How long a closed event is kept.
const KEEP_US: i64 = 30 * 86_400_000_000;

/// A workspace whose rules could not be evaluated.
#[derive(Debug)]
pub struct AlertFailure<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// Why.
    pub error: &'a StoreError,
}

/// The task.
pub struct AlertChecks {
    store: Store,
    on_failure: Arc<dyn Fn(&AlertFailure<'_>) + Send + Sync>,
    batch: u32,
    /// The last workspace of the running pass.
    after: Mutex<Option<(Uuid, Uuid)>>,
}

impl fmt::Debug for AlertChecks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlertChecks").finish_non_exhaustive()
    }
}

impl AlertChecks {
    /// The task over `store`; a workspace that fails is given to `on_failure` and the others are still evaluated.
    #[must_use]
    pub fn new(store: Store, on_failure: Arc<dyn Fn(&AlertFailure<'_>) + Send + Sync>) -> Self {
        Self {
            store,
            on_failure,
            batch: BATCH,
            after: Mutex::new(None),
        }
    }

    /// The same task taking `batch` workspaces a step (at least one).
    #[must_use]
    pub fn batch(mut self, batch: u32) -> Self {
        self.batch = batch.max(1);
        self
    }

    fn after(&self) -> Option<(Uuid, Uuid)> {
        *self.after.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_after(&self, after: Option<(Uuid, Uuid)>) {
        *self.after.lock().unwrap_or_else(PoisonError::into_inner) = after;
    }
}

impl Work for AlertChecks {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn begin(&self) {
        self.set_after(None);
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let (org, ws) = self.after().unzip();
            // Disabled rules count too: `evaluate` also removes a workspace's old closed events.
            let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT DISTINCT org_id, workspace_id FROM alert_rules \
                 WHERE $1::uuid IS NULL OR (org_id, workspace_id) > ($1, $2) \
                 ORDER BY org_id, workspace_id LIMIT $3",
            )
            .bind(org)
            .bind(ws)
            .bind(i64::from(self.batch))
            .fetch_all(&mut **tx)
            .await?;
            let full = workspaces.len() == self.batch as usize;
            self.set_after(workspaces.last().copied());
            for (org_id, workspace_id) in workspaces {
                if let Err(error) = evaluate(&self.store, org_id, workspace_id, now).await {
                    (self.on_failure)(&AlertFailure {
                        org_id,
                        workspace_id,
                        error: &error,
                    });
                }
            }
            Ok(if full { Step::More } else { Step::Done })
        })
    }
}

/// One enabled rule, locked by the pass's transaction.
#[derive(sqlx::FromRow)]
struct Rule {
    id: String,
    name: String,
    kind: String,
    params: sqlx::types::Json<Map<String, Value>>,
    for_seconds: i32,
}

/// The keys and the times one rule is evaluated with.
struct At<'r> {
    org: Uuid,
    ws: Uuid,
    rule: &'r Rule,
    now: i64,
    /// Nothing before this is looked at: the rule was armed then.
    armed: i64,
}

impl At<'_> {
    fn int(&self, name: &str) -> i64 {
        self.rule
            .params
            .get(name)
            .and_then(Value::as_i64)
            .unwrap_or(0)
    }

    /// The `compute` parameter as the id the query tables hold. `None` is a rule without one. A value that does not
    /// parse is the nil id, which no compute has: such a rule matches nothing rather than every compute.
    fn compute(&self) -> Option<Uuid> {
        self.rule
            .params
            .get("compute")
            .map(|v| v.as_str().and_then(compute_of).unwrap_or(Uuid::nil()))
    }

    /// The first time a window of `minutes` looks at.
    fn since(&self) -> i64 {
        self.armed
            .max(self.now.saturating_sub(self.int("minutes") * 60_000_000))
    }
}

/// Evaluates every enabled rule of one workspace as of `now`, and removes its old closed events.
///
/// # Errors
/// The database.
pub async fn evaluate(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    now: Timestamp,
) -> Result<(), StoreError> {
    let now = now.as_microsecond();
    let mut tx = store.workspace(org_id, workspace_id).await?;
    // Ordered, so two passes lock the rules and write their states in one order.
    let rules: Vec<Rule> = sqlx::query_as(
        "SELECT id, name, kind, params, for_seconds FROM alert_rules \
         WHERE org_id = $1 AND workspace_id = $2 AND enabled ORDER BY id FOR SHARE",
    )
    .bind(org_id)
    .bind(workspace_id)
    .fetch_all(&mut *tx)
    .await?;
    // A savepoint for each rule: one that fails does not undo the others, and the first failure is answered.
    let mut failed = None;
    for rule in &rules {
        sqlx::query("SAVEPOINT alert_rule")
            .execute(&mut *tx)
            .await?;
        if let Err(error) = one(&mut tx, (org_id, workspace_id), rule, now).await {
            sqlx::query("ROLLBACK TO SAVEPOINT alert_rule")
                .execute(&mut *tx)
                .await?;
            failed.get_or_insert(error);
        }
        sqlx::query("RELEASE SAVEPOINT alert_rule")
            .execute(&mut *tx)
            .await?;
    }
    // The chart evaluator removes the events of kind `chart`.
    sqlx::query(
        "DELETE FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND kind <> 'chart' \
         AND resolved_at < to_timestamp($3::bigint / 1000000.0)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(now.saturating_sub(KEEP_US))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    failed.map_or(Ok(()), Err)
}

/// Evaluates one rule inside the pass's transaction.
async fn one(
    tx: &mut TenantTx,
    (org_id, workspace_id): (Uuid, Uuid),
    rule: &Rule,
    now: i64,
) -> Result<(), StoreError> {
    let Some(kind) = Kind::parse(&rule.kind) else {
        return Ok(());
    };
    let armed: Option<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM armed_at) * 1000000)::bigint FROM alert_rule_state \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3 FOR UPDATE",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(&rule.id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(armed) = armed else {
        return Ok(());
    };
    let at = At {
        org: org_id,
        ws: workspace_id,
        rule,
        now,
        armed,
    };
    let fired = match kind {
        Kind::QueryLong => query_long(tx, &at).await?,
        Kind::QueryFailures | Kind::QueueWait => window(tx, &at, kind).await?,
        Kind::ComputeStopped => compute_stopped(tx, &at).await?,
        Kind::AccessRefused => access_refused(tx, &at).await?,
        // Jobs' runs are not evaluated: such a rule cannot be written yet.
        Kind::RunFailed | Kind::RunLong => return Ok(()),
    };
    sqlx::query(
        "UPDATE alert_rule_state SET \
             last_evaluated_at = greatest(last_evaluated_at, to_timestamp($4::bigint / 1000000.0)), \
             last_fired_at = CASE WHEN $5 THEN greatest(last_fired_at, to_timestamp($4::bigint / 1000000.0)) \
                                  ELSE last_fired_at END \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(&rule.id)
    .bind(now)
    .bind(fired)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Opens an event unless the guard's index already has one, and says whether it did.
async fn open(
    tx: &mut TenantTx,
    at: &At<'_>,
    subject_kind: &str,
    subject_id: &str,
    figures: Value,
) -> Result<bool, StoreError> {
    let done = sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
             subject_id, figures) \
         VALUES ($1, $2, $3, $4, $5, to_timestamp($6::bigint / 1000000.0), $7, $8, $9) ON CONFLICT DO NOTHING",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(&at.rule.name)
    .bind(&at.rule.kind)
    .bind(at.now)
    .bind(subject_kind)
    .bind(subject_id)
    .bind(sqlx::types::Json(figures))
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Closes the rule's open events whose subject is not in `keep`.
async fn close_others(tx: &mut TenantTx, at: &At<'_>, keep: &[String]) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE alert_events SET resolved_at = greatest(fired_at, to_timestamp($4::bigint / 1000000.0)) \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3 AND kind <> 'chart' AND resolved_at IS NULL \
         AND subject_id <> ALL($5)",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(at.now)
    .bind(keep)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Running queries over the limit open an event; one that began and ended between two passes opens and closes at
/// once; an event closes when its query no longer runs.
async fn query_long(tx: &mut TenantTx, at: &At<'_>) -> Result<bool, StoreError> {
    let limit = at.int("seconds") * 1_000_000;
    let compute = at.compute().map(|c| c.to_string());
    let running = sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
             subject_id, figures) \
         SELECT $1, $2, $3, $4, 'query_long', to_timestamp($5::bigint / 1000000.0), 'query', \
             compute_id || '/' || session_id || '/' || query_id, \
             jsonb_build_object('compute_id', compute_id, 'session_id', session_id, 'query_id', query_id, \
                 'seconds', floor($5::bigint / 1000000.0 - extract(epoch FROM started_at))::bigint) \
         FROM query_live \
         WHERE org_id = $1 AND workspace_id = $2 AND state = 'running' \
             AND started_at < to_timestamp(($5::bigint - $6::bigint) / 1000000.0) \
             AND ($7::text IS NULL OR compute_id = $7) \
         ON CONFLICT DO NOTHING",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(&at.rule.name)
    .bind(at.now)
    .bind(limit)
    .bind(&compute)
    .execute(&mut **tx)
    .await?;
    let ended = sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, resolved_at, \
             subject_kind, subject_id, figures) \
         SELECT $1, $2, $3, $4, 'query_long', to_timestamp($5::bigint / 1000000.0), \
             to_timestamp($5::bigint / 1000000.0), 'query', compute_id || '/' || session_id || '/' || query_id, \
             jsonb_build_object('compute_id', compute_id, 'session_id', session_id, 'query_id', query_id, \
                 'seconds', floor(extract(epoch FROM ended_at - started_at))::bigint) \
         FROM query_history \
         WHERE org_id = $1 AND workspace_id = $2 \
             AND ended_at >= to_timestamp($6::bigint / 1000000.0) \
             AND extract(epoch FROM ended_at - started_at) * 1000000 > $7::bigint \
             AND ($8::text IS NULL OR compute_id = $8) \
         ON CONFLICT DO NOTHING",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(&at.rule.name)
    .bind(at.now)
    .bind(at.armed.max(at.now.saturating_sub(LOOK_BACK_US)))
    .bind(limit)
    .bind(&compute)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE alert_events e SET resolved_at = greatest(e.fired_at, to_timestamp($4::bigint / 1000000.0)) \
         WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.rule_id = $3 AND e.kind = 'query_long' \
         AND e.resolved_at IS NULL AND NOT EXISTS (SELECT 1 FROM query_live q \
             WHERE q.org_id = $1 AND q.workspace_id = $2 AND q.state = 'running' \
             AND q.compute_id || '/' || q.session_id || '/' || q.query_id = e.subject_id)",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(at.now)
    .execute(&mut **tx)
    .await?;
    Ok(running.rows_affected() + ended.rows_affected() > 0)
}

/// The two window kinds: an event opens when the condition has held for `for_seconds` and closes when it no longer
/// holds.
async fn window(tx: &mut TenantTx, at: &At<'_>, kind: Kind) -> Result<bool, StoreError> {
    let compute = at.compute().map(|c| c.to_string());
    let (holds, figures) = if kind == Kind::QueryFailures {
        // Every failure counts against the limit; the figures also name those that are not the query's own.
        let (total, failed, not_own): (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE h.state = 'failed'), \
                 count(*) FILTER (WHERE h.state = 'failed' AND d.cause <> ALL($5)) \
             FROM query_history h LEFT JOIN query_diagnoses d \
                 ON d.org_id = h.org_id AND d.workspace_id = h.workspace_id AND d.compute_id = h.compute_id \
                 AND d.session_id = h.session_id AND d.query_id = h.query_id AND d.ended_at = h.ended_at \
                 AND d.history_order = h.insert_order \
             WHERE h.org_id = $1 AND h.workspace_id = $2 \
             AND h.ended_at >= to_timestamp($3::bigint / 1000000.0) \
             AND h.ended_at <= to_timestamp($4::bigint / 1000000.0)",
        )
        .bind(at.org)
        .bind(at.ws)
        .bind(at.since())
        .bind(at.now)
        .bind(own_words())
        .fetch_one(&mut **tx)
        .await?;
        (
            total >= at.int("min_count") && failed * 100 > at.int("percent") * total,
            json!({ "queries": total, "failed": failed, "failed_not_own": not_own }),
        )
    } else {
        let (waited, queries): (Option<i64>, i64) = sqlx::query_as(
            "SELECT percentile_disc(0.95) WITHIN GROUP (ORDER BY queued_ns), count(queued_ns) \
             FROM query_history WHERE org_id = $1 AND workspace_id = $2 \
             AND ended_at >= to_timestamp($3::bigint / 1000000.0) \
             AND ended_at <= to_timestamp($4::bigint / 1000000.0) \
             AND ($5::text IS NULL OR compute_id = $5)",
        )
        .bind(at.org)
        .bind(at.ws)
        .bind(at.since())
        .bind(at.now)
        .bind(&compute)
        .fetch_one(&mut **tx)
        .await?;
        let waited = waited.unwrap_or(0);
        (
            waited > at.int("seconds") * 1_000_000_000,
            json!({ "queries": queries, "p95_queued_ms": waited / 1_000_000 }),
        )
    };
    let held_since: Option<i64> = sqlx::query_scalar(
        "UPDATE alert_rule_state SET holds_since = CASE WHEN $4 THEN \
             coalesce(holds_since, to_timestamp($5::bigint / 1000000.0)) END \
         WHERE org_id = $1 AND workspace_id = $2 AND rule_id = $3 \
         RETURNING (extract(epoch FROM holds_since) * 1000000)::bigint",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(holds)
    .bind(at.now)
    .fetch_one(&mut **tx)
    .await?;
    let (subject_kind, subject_id) = match &compute {
        Some(compute) => ("compute", compute.clone()),
        None => ("workspace", at.ws.to_string()),
    };
    if !holds {
        close_others(tx, at, &[]).await?;
        return Ok(false);
    }
    // A change of the `compute` parameter leaves an event of the subject before.
    close_others(tx, at, std::slice::from_ref(&subject_id)).await?;
    let for_us = i64::from(at.rule.for_seconds) * 1_000_000;
    if held_since.is_none_or(|since| at.now - since < for_us) {
        return Ok(false);
    }
    open(tx, at, subject_kind, &subject_id, figures).await
}

/// Each stop of a compute for one of the rule's reasons is one event, opened and closed at once.
async fn compute_stopped(tx: &mut TenantTx, at: &At<'_>) -> Result<bool, StoreError> {
    let reasons: Vec<&str> = at
        .rule
        .params
        .get("reasons")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let done = sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, resolved_at, \
             subject_kind, subject_id, figures) \
         SELECT $1, $2, $3, $4, 'compute_stopped', to_timestamp($5::bigint / 1000000.0), \
             to_timestamp($5::bigint / 1000000.0), 'compute_event', id::text, \
             jsonb_build_object('compute_id', compute_id::text, 'compute_name', compute_name, 'reason', reason) \
         FROM compute_events \
         WHERE org_id = $1 AND workspace_id = $2 AND member_id IS NULL AND reason = ANY($6) \
             AND at >= to_timestamp($7::bigint / 1000000.0) AND ($8::uuid IS NULL OR compute_id = $8) \
         ON CONFLICT DO NOTHING",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(&at.rule.id)
    .bind(&at.rule.name)
    .bind(at.now)
    .bind(reasons)
    .bind(at.armed.max(at.now.saturating_sub(LOOK_BACK_US)))
    .bind(at.compute())
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Each principal with `count` refusals or more in the window has one open event.
async fn access_refused(tx: &mut TenantTx, at: &At<'_>) -> Result<bool, StoreError> {
    let principal_kind = at.rule.params.get("principal_kind").and_then(Value::as_str);
    let over: Vec<(String, i64)> = sqlx::query_as(
        "SELECT principal_id, sum(coalesce(repeat_count, 1))::bigint FROM audit_records \
         WHERE org_id = $1 AND workspace_id = $2 AND outcome = 'denied' \
             AND at >= to_timestamp($3::bigint / 1000000.0) AND at <= to_timestamp($4::bigint / 1000000.0) \
             AND principal_id IS NOT NULL AND ($5::text IS NULL OR principal_kind = $5) \
         GROUP BY principal_id HAVING sum(coalesce(repeat_count, 1)) >= $6 ORDER BY principal_id",
    )
    .bind(at.org)
    .bind(at.ws)
    .bind(at.since())
    .bind(at.now)
    .bind(principal_kind)
    .bind(at.int("count"))
    .fetch_all(&mut **tx)
    .await?;
    let keep: Vec<String> = over
        .iter()
        .map(|(principal, _)| principal.clone())
        .collect();
    close_others(tx, at, &keep).await?;
    let mut fired = false;
    for (principal, refused) in over {
        fired |= open(
            tx,
            at,
            "principal",
            &principal,
            json!({ "refused": refused }),
        )
        .await?;
    }
    Ok(fired)
}
