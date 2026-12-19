// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Auto's loop, idle half (T8 RT2-a1): every minute, one step per
//! compute in mode `auto` whose idle timeout is free, and the removal of decisions past 30 days.
//!
//! **Reads and writes.** The housekeeping's cross-organization transaction only lists the computes (with no holder it
//! reads every organization and writes nothing). Each compute's step runs in its own transaction of the workspace's
//! application role, as a `PATCH` does: it locks the claim row first, then reads the compute, its last idle decision
//! and its interval rows, and writes Auto's value (`auto_values || {"idle_timeout": v}`, so a later release's keys
//! stay) and the decision row together. It does not raise the `generation`: the value in effect is read from the row
//! at each use. Two processes that both run a step serialise on the claim row, and the second finds the first's
//! decision and writes nothing (the 15 minute interval). So the step needs no grant of its own.
//!
//! **Isolation.** A step that fails is logged with the compute and counted
//! (`krishiv_platform_auto_step_errors_total`); the next compute goes on.
//!
//! **Not here** (RT2-a2): the `concurrency` half and its query signals.

use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::json;
use uuid::Uuid;

use crate::auto::{Auto, Knob};
use crate::auto_idle::{self, Interval, Outcome, Reason};
use crate::claims::ComputeKey;
use crate::settings::IdleRange;

/// How often the loop steps.
pub const PERIOD: SignedDuration = SignedDuration::from_secs(60);
/// The least time between two changes of one knob (an install-maximum repair is not held by it).
pub const INTERVAL: SignedDuration = SignedDuration::from_mins(15);
/// How far back the interval rows are read.
pub const LOOKBACK: SignedDuration = SignedDuration::from_hours(7 * 24);
/// How long decisions are kept.
pub const KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);
/// Decisions removed per housekeeping step.
const REMOVED: i64 = 5_000;
/// Computes stepped per fenced housekeeping transaction: the steps run while that transaction waits, so a batch stays
/// well inside its idle limit (the 30 s lease) even when every step waits out [`LOCK_WAIT`] (review of #158, P3 4).
pub const BATCH: i64 = 10;
/// How long a step waits for a lock (the claim row, the compute) before it fails and the next compute goes on.
const LOCK_WAIT: &str = "1s";

/// What one step changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The knob.
    pub knob: Knob,
    /// The value in effect before (for an install-maximum repair, Auto's stored value).
    pub from: u32,
    /// Auto's new value.
    pub to: u32,
    /// Why.
    pub reason: Reason,
}

/// Auto's loop, a piece of the housekeeping.
#[derive(Clone)]
pub struct AutoSteps {
    store: Store,
    idle: IdleRange,
    allowance: SignedDuration,
    metrics: Option<Arc<Metrics>>,
    /// The last compute of the batch before, while a pass is under way.
    after: Arc<Mutex<Option<ComputeKey>>>,
}

impl std::fmt::Debug for AutoSteps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoSteps")
            .field("idle", &self.idle)
            .field("allowance", &self.allowance)
            .finish_non_exhaustive()
    }
}

/// Auto's work: its steps and the removal of old decisions, registered by every process that runs the housekeeping.
/// `allowance` is `S`, the pass policy's `start_timeout`; `idle` the install's range of idle timeouts.
#[must_use]
pub fn auto_work(
    store: &Store,
    idle: IdleRange,
    allowance: SignedDuration,
    metrics: Option<Arc<Metrics>>,
) -> Vec<Arc<dyn Work>> {
    vec![
        Arc::new(AutoSteps::new(store.clone(), idle, allowance, metrics)),
        Arc::new(DecisionsRemoval),
    ]
}

impl AutoSteps {
    /// The loop over `store`.
    #[must_use]
    pub fn new(
        store: Store,
        idle: IdleRange,
        allowance: SignedDuration,
        metrics: Option<Arc<Metrics>>,
    ) -> Self {
        Self {
            store,
            idle,
            allowance,
            metrics,
            after: Arc::new(Mutex::new(None)),
        }
    }

    /// The next [`BATCH`] computes after `after` whose idle timeout Auto may move, across organizations.
    async fn computes(
        tx: &mut CrossOrgTx,
        after: Option<ComputeKey>,
    ) -> Result<Vec<ComputeKey>, StoreError> {
        hold(tx, "", "").await?;
        let rows = sqlx::query!(
            "SELECT org_id, workspace_id, id FROM computes \
             WHERE mode = 'auto' AND deleted_at IS NULL AND idle_timeout IS NOT NULL \
               AND NOT ('idle_timeout' = ANY (pinned)) \
               AND ($1::uuid IS NULL OR (org_id, workspace_id, id) > ($1, $2, $3)) \
             ORDER BY org_id, workspace_id, id LIMIT $4",
            after.map(|k| k.org_id),
            after.map(|k| k.workspace_id),
            after.map(|k| k.compute_id),
            BATCH,
        )
        .fetch_all(&mut **tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| ComputeKey {
                org_id: r.org_id,
                workspace_id: r.workspace_id,
                compute_id: r.id,
            })
            .collect())
    }

    /// One batch of steps; [`Step::More`] while a full batch was read, so the next batch gets a fresh fenced
    /// transaction.
    async fn run_all(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let after = *self.after.lock().unwrap_or_else(PoisonError::into_inner);
        let batch = Self::computes(tx, after).await?;
        let full = i64::try_from(batch.len()).unwrap_or(i64::MAX) >= BATCH;
        *self.after.lock().unwrap_or_else(PoisonError::into_inner) =
            if full { batch.last().copied() } else { None };
        for key in batch {
            match self.step(&key, now).await {
                Ok(Some(d)) => {
                    if let Some(m) = &self.metrics {
                        m.auto_decision(d.knob.as_str(), d.reason.as_str());
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    if let Some(m) = &self.metrics {
                        m.auto_step_failed();
                    }
                    tracing::warn!(
                        compute_id = %key.compute_id,
                        workspace_id = %key.workspace_id,
                        cause = %krishiv_platform_api::store_cause(&e),
                        "auto_step_failed"
                    );
                }
            }
        }
        Ok(if full { Step::More } else { Step::Done })
    }

    /// One compute's step as of `now`: the change it made, if any.
    ///
    /// # Errors
    /// A stored word that does not parse, or the database.
    pub async fn step(
        &self,
        key: &ComputeKey,
        now: Timestamp,
    ) -> Result<Option<Decision>, StoreError> {
        let mut tx = self.store.workspace(key.org_id, key.workspace_id).await?;
        sqlx::query!(
            "SELECT set_config('lock_timeout', $1, true) AS \"set!\"",
            LOCK_WAIT
        )
        .fetch_one(&mut *tx)
        .await?;
        let decided = self.decide(&mut tx, key, now).await?;
        if let Some((d, signals)) = &decided {
            write(&mut tx, key, *d, now, signals).await?;
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(decided.map(|(d, _)| d))
    }

    async fn decide(
        &self,
        tx: &mut TenantTx,
        key: &ComputeKey,
        now: Timestamp,
    ) -> Result<Option<(Decision, serde_json::Value)>, StoreError> {
        // The claim row first, then the compute: the lock order of a `PATCH` and of the pass.
        let claimed = sqlx::query_scalar!(
            "SELECT 1 AS \"one!\" FROM compute_claims \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
            key.org_id,
            key.workspace_id,
            key.compute_id,
        )
        .fetch_optional(&mut **tx)
        .await?;
        if claimed.is_none() {
            return Ok(None);
        }
        let Some(row) = sqlx::query!(
            "SELECT idle_timeout, mode, auto_bounds, pinned, auto_values, \
                    (extract(epoch FROM auto_since) * 1000000)::bigint AS \"since_us!\" \
             FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
            key.org_id,
            key.workspace_id,
            key.compute_id,
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(None);
        };
        let auto = Auto::from_columns(&row.mode, &row.auto_bounds, &row.pinned, &row.auto_values)
            .map_err(|e| StoreError::Refused(format!("computes: {e}")))?;
        let Some(own) = row.idle_timeout.and_then(|s| u32::try_from(s).ok()) else {
            return Ok(None);
        };
        if !auto.moves(Knob::IdleTimeout) {
            return Ok(None);
        }
        let install_max = self.idle.max();
        let Some(in_effect) = auto.idle_timeout(Some(own)) else {
            return Ok(None);
        };
        // What the reads put in effect once Auto's value is `v`: the step writes that value, so a decision always
        // has its effect and the next step does not write it again (review of #158, P3 3).
        let effect = |v: u32| {
            let mut after = auto.clone();
            after.values.idle_timeout = Some(auto_idle::clamp(v, &auto.bounds, own, install_max));
            after.idle_timeout(Some(own)).unwrap_or(in_effect)
        };
        // A value Auto wrote above a lowered install maximum is cut at once, outside the interval. A person's own
        // timeout above it, and their `idle_timeout_min_s` above it, are the upgrade check's to list: the cut stops
        // at the minimum.
        if let Some(stored) = auto.values.idle_timeout
            && stored > install_max
        {
            let to = effect(install_max);
            return Ok((to < in_effect).then(|| {
                (
                    Decision {
                        knob: Knob::IdleTimeout,
                        from: in_effect,
                        to,
                        reason: Reason::InstallMax,
                    },
                    json!({ "from_s": in_effect, "to_s": to, "stored_s": stored, "install_max_s": install_max }),
                )
            }));
        }
        let last = last_change(tx, key, Knob::IdleTimeout).await?;
        if last.is_some_and(|at| now.duration_since(at) < INTERVAL) {
            return Ok(None);
        }
        let reset = time(row.since_us)?;
        let since = [Some(reset), last, now.checked_sub(LOOKBACK).ok()]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(reset);
        let rows = intervals(tx, key, since).await?;
        let outcomes: Vec<Outcome> = auto_idle::stops(
            &rows,
            since,
            SignedDuration::from_secs(i64::from(in_effect)),
            self.allowance,
            now,
        )
        .into_iter()
        .map(|(_, o)| o)
        .collect();
        // A move counts only in its own direction: a return never shortens and unused stops never lengthen (review of
        // #158, P3 2). A return the bounds leave no room for gives way to the unused stops after it (P3 1).
        Ok(auto_idle::wanted(in_effect, &outcomes)
            .into_iter()
            .find_map(|(wanted, reason)| {
                let to = effect(wanted);
                let ahead = match reason {
                    Reason::Returned => to > in_effect,
                    _ => to < in_effect,
                };
                ahead.then(|| {
                    let count = |o: Outcome| outcomes.iter().filter(|x| **x == o).count();
                    (
                        Decision {
                            knob: Knob::IdleTimeout,
                            from: in_effect,
                            to,
                            reason,
                        },
                        json!({
                            "from_s": in_effect,
                            "to_s": to,
                            "stops_returned": count(Outcome::Returned),
                            "stops_unused": count(Outcome::Unused),
                            "stops_pending": count(Outcome::Pending),
                        }),
                    )
                })
            }))
    }
}

fn time(us: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(us)
        .map_err(|e| StoreError::Refused(format!("computes.auto_since: {e}")))
}

/// When Auto last changed `knob` of the compute.
async fn last_change(
    tx: &mut TenantTx,
    key: &ComputeKey,
    knob: Knob,
) -> Result<Option<Timestamp>, StoreError> {
    let us = sqlx::query_scalar!(
        "SELECT (extract(epoch FROM max(decided_at)) * 1000000)::bigint FROM compute_auto_decisions \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND knob = $4",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        knob.as_str(),
    )
    .fetch_one(&mut **tx)
    .await?;
    us.map(time).transpose()
}

/// The compute's interval rows that can bear on a stop after `since`: those still open or ended after it.
async fn intervals(
    tx: &mut TenantTx,
    key: &ComputeKey,
    since: Timestamp,
) -> Result<Vec<Interval>, StoreError> {
    let rows = sqlx::query!(
        "SELECT member_id, (extract(epoch FROM started_at) * 1000000)::bigint AS \"started_us!\", \
                (extract(epoch FROM stopped_at) * 1000000)::bigint AS stopped_us, \
                stop_reason IS NOT DISTINCT FROM 'IdleStop' AS \"idle_stop!\", \
                start_kind IS NOT DISTINCT FROM 'person' AS \"person_start!\", \
                bill_reason = 'replace_overlap' AS \"replace_overlap!\" \
         FROM compute_intervals \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND (stopped_at IS NULL OR stopped_at >= to_timestamp($4::bigint / 1000000.0)) \
         ORDER BY started_at",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        since.as_microsecond(),
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Interval {
                member_id: r.member_id,
                started_at: time(r.started_us)?,
                stopped_at: r.stopped_us.map(time).transpose()?,
                idle_stop: r.idle_stop,
                person_start: r.person_start,
                replace_overlap: r.replace_overlap,
            })
        })
        .collect()
}

/// Auto's value and the decision row, in the step's transaction.
async fn write(
    tx: &mut TenantTx,
    key: &ComputeKey,
    d: Decision,
    now: Timestamp,
    signals: &serde_json::Value,
) -> Result<(), StoreError> {
    let value = json!({ d.knob.as_str(): d.to });
    sqlx::query!(
        "UPDATE computes SET auto_values = auto_values || $4 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        value,
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query!(
        "INSERT INTO compute_auto_decisions \
             (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, to_value, reason, signals) \
         VALUES ($1, $2, $3, $4, to_timestamp($5::bigint / 1000000.0), $6, $7, $8, $9, $10)",
        key.org_id,
        key.workspace_id,
        Uuid::now_v7(),
        key.compute_id,
        now.as_microsecond(),
        d.knob.as_str(),
        i64::from(d.from),
        i64::from(d.to),
        d.reason.as_str(),
        signals,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
        org,
        workspace,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

impl Work for AutoSteps {
    fn name(&self) -> &'static str {
        "computes.auto"
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.run_all(tx, now))
    }
}

/// Removes decisions older than [`KEPT`], one workspace a step, every hour.
#[derive(Debug, Clone, Copy, Default)]
pub struct DecisionsRemoval;

impl DecisionsRemoval {
    async fn step(tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let before = now
            .checked_sub(KEPT)
            .map_err(|e| {
                StoreError::Refused(format!("compute_auto_decisions: {now} - {KEPT}: {e}"))
            })?
            .as_microsecond();
        hold(tx, "", "").await?;
        let Some(holder) = sqlx::query!(
            "SELECT org_id, workspace_id FROM compute_auto_decisions \
             WHERE decided_at < to_timestamp($1::bigint / 1000000.0) LIMIT 1",
            before,
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Step::Done);
        };
        hold(
            tx,
            &holder.org_id.to_string(),
            &holder.workspace_id.to_string(),
        )
        .await?;
        sqlx::query!(
            "DELETE FROM compute_auto_decisions WHERE (org_id, workspace_id, id) IN ( \
                 SELECT org_id, workspace_id, id FROM compute_auto_decisions \
                 WHERE org_id = $1 AND workspace_id = $2 \
                   AND decided_at < to_timestamp($3::bigint / 1000000.0) LIMIT $4)",
            holder.org_id,
            holder.workspace_id,
            before,
            REMOVED,
        )
        .execute(&mut **tx)
        .await?;
        hold(tx, "", "").await?;
        Ok(Step::More)
    }
}

impl Work for DecisionsRemoval {
    fn name(&self) -> &'static str {
        "computes.auto_decisions"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(Self::step(tx, now))
    }
}
