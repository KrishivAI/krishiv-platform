// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Auto's loop (T8 RT2-a1, RT2-a2): every minute, one step per knob of each
//! compute in mode `auto`, and the removal of decisions past 30 days.
//!
//! **Reads and writes.** The housekeeping's cross-organization transaction only lists the computes (with no holder it
//! reads every organization and writes nothing). Each compute's step runs in its own transaction of the workspace's
//! application role, as a `PATCH` does: it locks the claim row first, then reads the compute, its last idle decision
//! and its interval rows, and writes Auto's value (`auto_values || {"idle_timeout": v}`, so a later release's keys
//! stay) and the decision row together. It does not raise the `generation`: the value in effect is read from the row
//! at each use. Two processes that both run a step serialise on the claim row, and the second finds the first's
//! decision and writes nothing (the 15 minute interval). So the step needs no grant of its own.
//!
//! **`concurrency`** ([`crate::auto_concurrency`]) moves only while its enforcement is in force: a decision with no
//! effect would be wrong. No limit is written to a member yet (K2-E3), so every set limit is `pending` and the step
//! counts the hold (`krishiv_platform_auto_held_total{reason="pending"}`) and reads nothing. Once in force, its signals
//! are read once per workspace and run, outside the claim lock, from the workspace's `query_history` (the last five
//! minutes) and the `query_live` rows of current members; the step then locks the claim row, reads the compute again
//! and decides on the signals of its own queries.
//!
//! **Isolation.** A step that fails is logged with the compute and counted
//! (`krishiv_platform_auto_step_errors_total`); the next compute goes on.

use std::collections::HashMap;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::json;
use uuid::Uuid;

use crate::auto::{Auto, Bounds, Knob, Reason};
use crate::auto_concurrency::{self, Ended, Live, Move, Window};
use crate::auto_idle::{self, Interval, Outcome};
use crate::claims::ComputeKey;
use crate::compute_api::{Enforcement, LimitEnforcement};
use crate::settings::{IdleRange, Limits};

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

/// A held `concurrency` change: counted, never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The limit is not in force yet.
    Pending,
    /// A raise held by spill in the window.
    Spill,
    /// A raise held by an out-of-memory abort in the window.
    Oom,
}

impl Hold {
    /// The metric's `reason` word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Spill => "spill",
            Self::Oom => "oom",
        }
    }
}

/// What one `concurrency` step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyStep {
    /// Auto changed the value.
    Changed(Decision),
    /// A change was held.
    Held(Hold),
    /// Nothing to do.
    Nothing,
}

/// The signals of one workspace's computes, read once per run.
pub type Windows = HashMap<(Uuid, Uuid), HashMap<Uuid, Window>>;

/// Auto's loop, a piece of the housekeeping.
#[derive(Clone)]
pub struct AutoSteps {
    store: Store,
    idle: IdleRange,
    allowance: SignedDuration,
    metrics: Option<Arc<Metrics>>,
    enforced: bool,
}

impl std::fmt::Debug for AutoSteps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoSteps")
            .field("idle", &self.idle)
            .field("allowance", &self.allowance)
            .field("enforced", &self.enforced)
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
    pub const fn new(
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
            enforced: false,
        }
    }

    /// Treats every compute's `concurrency` as in force, whatever its enforcement says: for tests of the rule's path
    /// through the store, until K2-E3 writes the limit to the members and [`LimitEnforcement`] answers so.
    #[must_use]
    pub const fn assume_concurrency_enforced(mut self) -> Self {
        self.enforced = true;
        self
    }

    /// Whether a `concurrency` set on a compute of `backend` is in force.
    fn in_force(&self, backend: &str) -> bool {
        let set = Limits {
            concurrency: Some(1),
            ..Limits::default()
        };
        self.enforced
            || matches!(
                LimitEnforcement::of(&set, backend).concurrency,
                Some(Enforcement::Locked | Enforcement::SessionDefault)
            )
    }

    /// The computes in mode `auto`, across organizations, by workspace.
    async fn computes(tx: &mut CrossOrgTx) -> Result<Vec<ComputeKey>, StoreError> {
        hold(tx, "", "").await?;
        let rows = sqlx::query!(
            "SELECT org_id, workspace_id, id FROM computes \
             WHERE mode = 'auto' AND deleted_at IS NULL \
             ORDER BY org_id, workspace_id, id",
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

    async fn run_all(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let mut windows = Windows::new();
        for key in Self::computes(tx).await? {
            match self.step(&key, now).await {
                Ok(Some(d)) => self.decided(d),
                Ok(None) => {}
                Err(e) => self.failed(&key, &e),
            }
            match self.concurrency_step(&key, now, &mut windows).await {
                Ok(ConcurrencyStep::Changed(d)) => self.decided(d),
                Ok(ConcurrencyStep::Held(h)) => {
                    if let Some(m) = &self.metrics {
                        m.auto_held(h.as_str());
                    }
                }
                Ok(ConcurrencyStep::Nothing) => {}
                Err(e) => self.failed(&key, &e),
            }
        }
        Ok(Step::Done)
    }

    fn decided(&self, d: Decision) {
        if let Some(m) = &self.metrics {
            m.auto_decision(d.knob.as_str(), d.reason.as_str());
        }
    }

    fn failed(&self, key: &ComputeKey, e: &StoreError) {
        if let Some(m) = &self.metrics {
            m.auto_step_failed();
        }
        tracing::warn!(
            compute_id = %key.compute_id,
            workspace_id = %key.workspace_id,
            cause = %krishiv_platform_api::store_cause(e),
            "auto_step_failed"
        );
    }

    /// One compute's `concurrency` step as of `now`. `windows` holds the signals of the workspaces read in this run:
    /// a workspace's are read at its first compute whose limit is in force, outside the claim lock.
    ///
    /// # Errors
    /// A stored word or limit that does not parse, or the database.
    pub async fn concurrency_step(
        &self,
        key: &ComputeKey,
        now: Timestamp,
        windows: &mut Windows,
    ) -> Result<ConcurrencyStep, StoreError> {
        let ws = (key.org_id, key.workspace_id);
        let mut tx = self.store.workspace(key.org_id, key.workspace_id).await?;
        let gate = self.gate(&mut tx, key).await?;
        if !matches!(gate, Gate::Open { .. }) {
            tx.rollback().await?;
            return Ok(match gate {
                Gate::Pending => ConcurrencyStep::Held(Hold::Pending),
                _ => ConcurrencyStep::Nothing,
            });
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = windows.entry(ws) {
            slot.insert(workspace_windows(&mut tx, key, now).await?);
        }
        tx.rollback().await?;

        let mut tx = self.store.workspace(key.org_id, key.workspace_id).await?;
        if !lock_claim(&mut tx, key).await? {
            tx.rollback().await?;
            return Ok(ConcurrencyStep::Nothing);
        }
        let outcome = match self.gate(&mut tx, key).await? {
            Gate::Open { c, own, bounds } => {
                let last = last_change(&mut tx, key, Knob::Concurrency).await?;
                if last.is_some_and(|at| now.duration_since(at) < INTERVAL) {
                    ConcurrencyStep::Nothing
                } else {
                    let empty = Window::default();
                    let w = windows
                        .get(&ws)
                        .and_then(|m| m.get(&key.compute_id))
                        .unwrap_or(&empty);
                    match auto_concurrency::wanted(c, &bounds, own, w) {
                        Move::To(to, reason) => {
                            let d = Decision {
                                knob: Knob::Concurrency,
                                from: c,
                                to,
                                reason,
                            };
                            let mut signals = w.signals(c);
                            if let Some(o) = signals.as_object_mut() {
                                o.insert("from".into(), c.into());
                                o.insert("to".into(), to.into());
                            }
                            write(&mut tx, key, d, now, &signals).await?;
                            tx.commit().await?;
                            return Ok(ConcurrencyStep::Changed(d));
                        }
                        Move::Held(Reason::Oom) => ConcurrencyStep::Held(Hold::Oom),
                        Move::Held(_) => ConcurrencyStep::Held(Hold::Spill),
                        Move::Stay => ConcurrencyStep::Nothing,
                    }
                }
            }
            Gate::Pending => ConcurrencyStep::Held(Hold::Pending),
            Gate::Nothing => ConcurrencyStep::Nothing,
        };
        tx.rollback().await?;
        Ok(outcome)
    }

    /// Whether Auto may move the compute's `concurrency` now, and from where.
    async fn gate(&self, tx: &mut TenantTx, key: &ComputeKey) -> Result<Gate, StoreError> {
        let Some(row) = sqlx::query!(
            "SELECT backend, limits, mode, auto_bounds, pinned, auto_values \
             FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
            key.org_id,
            key.workspace_id,
            key.compute_id,
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Gate::Nothing);
        };
        let auto = Auto::from_columns(&row.mode, &row.auto_bounds, &row.pinned, &row.auto_values)
            .map_err(|e| StoreError::Refused(format!("computes: {e}")))?;
        if !auto.moves(Knob::Concurrency) {
            return Ok(Gate::Nothing);
        }
        let own = Limits::from_json(&row.limits)
            .map_err(|e| StoreError::Refused(format!("computes.limits: {e}")))?;
        let Some(c) = auto.limits(own).concurrency else {
            return Ok(Gate::Nothing);
        };
        if !self.in_force(&row.backend) {
            return Ok(Gate::Pending);
        }
        Ok(Gate::Open {
            c,
            own: own.concurrency,
            bounds: auto.bounds,
        })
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
        let decision = self.decide(&mut tx, key, now).await?;
        if let Some(d) = decision {
            write(&mut tx, key, d, now, &signals_of(d)).await?;
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(decision)
    }

    async fn decide(
        &self,
        tx: &mut TenantTx,
        key: &ComputeKey,
        now: Timestamp,
    ) -> Result<Option<Decision>, StoreError> {
        if !lock_claim(tx, key).await? {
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
        // A value Auto wrote above a lowered install maximum is cut at once, outside the interval. A person's own
        // timeout above it is the upgrade check's to list.
        if let Some(stored) = auto.values.idle_timeout
            && stored > install_max
        {
            return Ok(Some(Decision {
                knob: Knob::IdleTimeout,
                from: stored,
                to: install_max,
                reason: Reason::InstallMax,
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
        let Some(in_effect) = auto.idle_timeout(Some(own)) else {
            return Ok(None);
        };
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
        let Some((wanted, reason)) = auto_idle::wanted(in_effect, &outcomes) else {
            return Ok(None);
        };
        let to = auto_idle::clamp(wanted, &auto.bounds, own, install_max);
        Ok((to != in_effect).then_some(Decision {
            knob: Knob::IdleTimeout,
            from: in_effect,
            to,
            reason,
        }))
    }
}

/// Where a `concurrency` step stands.
#[derive(Debug)]
enum Gate {
    /// Auto does not move it: mode, pin, or no limit in effect.
    Nothing,
    /// Auto would move it, but the limit is not in force.
    Pending,
    /// Auto moves it from `c`, the value in effect.
    Open {
        c: u32,
        own: Option<u32>,
        bounds: Bounds,
    },
}

/// Locks the compute's claim row, first: the lock order of a `PATCH` and of the pass. False when there is none.
async fn lock_claim(tx: &mut TenantTx, key: &ComputeKey) -> Result<bool, StoreError> {
    let claimed = sqlx::query_scalar!(
        "SELECT 1 AS \"one!\" FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(claimed.is_some())
}

/// The `concurrency` signals of every compute of `key`'s workspace as of `now`: its queries that ended in
/// the last five minutes, and the queued and running ones of each compute's current members (with a submit time, and
/// for a running one a start). A row whose compute id is no UUID belongs to no compute here and is left out.
async fn workspace_windows(
    tx: &mut TenantTx,
    key: &ComputeKey,
    now: Timestamp,
) -> Result<HashMap<Uuid, Window>, StoreError> {
    let from = now
        .checked_sub(auto_concurrency::WINDOW)
        .map_err(|e| StoreError::Refused(format!("auto: {now} - window: {e}")))?
        .as_microsecond();
    let to = now.as_microsecond();
    let ended = sqlx::query!(
        "SELECT compute_id, session_id, query_id, \
                (extract(epoch FROM ended_at) * 1000000)::bigint AS \"ended_us!\", \
                (extract(epoch FROM started_at) * 1000000)::bigint AS started_us, \
                queued_ns, spill_bytes, peak_memory_bytes, \
                error_class IS NOT DISTINCT FROM $5 AS \"oom!\", \
                (ended_by = 'engine' AND NOT result_cache_hit AND wall_ns IS DISTINCT FROM 0) AS \"usage!\" \
         FROM query_history \
         WHERE org_id = $1 AND workspace_id = $2 \
           AND ended_at >= to_timestamp($3::bigint / 1000000.0) AND ended_at <= to_timestamp($4::bigint / 1000000.0)",
        key.org_id,
        key.workspace_id,
        from,
        to,
        auto_concurrency::OOM_CLASS,
    )
    .fetch_all(&mut **tx)
    .await?;
    let live = sqlx::query!(
        "SELECT l.compute_id, l.session_id, l.query_id, \
                (extract(epoch FROM l.submitted_at) * 1000000)::bigint AS \"submitted_us!\", \
                CASE WHEN l.state = 'running' THEN (extract(epoch FROM l.started_at) * 1000000)::bigint END \
                    AS started_us \
         FROM query_live l \
         JOIN compute_members m ON m.org_id = l.org_id AND m.workspace_id = l.workspace_id \
             AND m.compute_id::text = l.compute_id AND m.id::text = l.member_id \
         WHERE l.org_id = $1 AND l.workspace_id = $2 \
           AND m.state IN ('pending', 'queued', 'starting', 'running', 'draining') \
           AND l.submitted_at IS NOT NULL AND l.submitted_at <= to_timestamp($3::bigint / 1000000.0) \
           AND (l.state = 'queued' OR (l.state = 'running' AND l.started_at IS NOT NULL))",
        key.org_id,
        key.workspace_id,
        to,
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut by_compute: HashMap<Uuid, (Vec<Ended>, Vec<Live>)> = HashMap::new();
    for r in ended {
        let Ok(id) = Uuid::parse_str(&r.compute_id) else {
            continue;
        };
        by_compute.entry(id).or_default().0.push(Ended {
            session_id: r.session_id,
            query_id: r.query_id,
            ended_at: time(r.ended_us)?,
            started_at: r.started_us.map(time).transpose()?,
            queued_ns: r.queued_ns,
            spill_bytes: r.spill_bytes,
            peak_memory_bytes: r.peak_memory_bytes,
            oom: r.oom,
            usage: r.usage,
        });
    }
    for r in live {
        let Ok(id) = Uuid::parse_str(&r.compute_id) else {
            continue;
        };
        by_compute.entry(id).or_default().1.push(Live {
            session_id: r.session_id,
            query_id: r.query_id,
            submitted_at: time(r.submitted_us)?,
            started_at: r.started_us.map(time).transpose()?,
        });
    }
    Ok(by_compute
        .into_iter()
        .map(|(id, (e, l))| (id, Window::of(&e, &l, now)))
        .collect())
}

/// The decision's aggregates: the move only, no query, statement or principal.
fn signals_of(d: Decision) -> serde_json::Value {
    json!({ "from_s": d.from, "to_s": d.to })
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
