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
use std::sync::{Arc, Mutex, PoisonError};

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
/// Computes stepped per fenced housekeeping transaction: the steps run while that transaction waits, so a batch stays
/// well inside its idle limit (the 30 s lease) even when every step waits out [`LOCK_WAIT`] (review of #158, P3 4).
/// A step can wait for two locks (the claim row, then the compute in its `UPDATE`), so a batch waits at most about
/// 20 s.
pub const BATCH: i64 = 10;
/// How long a step waits for a lock (the claim row, the compute) before it fails and the next compute goes on.
const LOCK_WAIT: &str = "1s";

/// What one step changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// The knob.
    pub knob: Knob,
    /// The value in effect before, also for an install-maximum repair (Auto's stored value is in `signals`).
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
    /// The last compute of the batch before, while a pass is under way.
    after: Arc<Mutex<Option<ComputeKey>>>,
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
            enforced: false,
            after: Arc::new(Mutex::new(None)),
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

    /// The next [`BATCH`] computes in mode `auto` after `after`, across organizations, by workspace.
    async fn computes(
        tx: &mut CrossOrgTx,
        after: Option<ComputeKey>,
    ) -> Result<Vec<(ComputeKey, String)>, StoreError> {
        hold(tx, "", "").await?;
        let rows = sqlx::query!(
            "SELECT org_id, workspace_id, id, backend FROM computes \
             WHERE mode = 'auto' AND deleted_at IS NULL \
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
            .map(|r| {
                (
                    ComputeKey {
                        org_id: r.org_id,
                        workspace_id: r.workspace_id,
                        compute_id: r.id,
                    },
                    r.backend,
                )
            })
            .collect())
    }

    /// One batch of steps; [`Step::More`] while a full batch was read, so the next batch gets a fresh fenced
    /// transaction.
    async fn run_all(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let mut windows = Windows::new();
        let after = *self.after.lock().unwrap_or_else(PoisonError::into_inner);
        let batch = Self::computes(tx, after).await?;
        let full = i64::try_from(batch.len()).unwrap_or(i64::MAX) >= BATCH;
        *self.after.lock().unwrap_or_else(PoisonError::into_inner) = if full {
            batch.last().map(|(k, _)| *k)
        } else {
            None
        };
        for (key, backend) in batch {
            match self.step(&key, now).await {
                Ok(Some(d)) => self.decided(d),
                Ok(None) => {}
                Err(e) => self.failed(&key, &e),
            }
            // A backend that does not enforce `concurrency` yet: held with no transaction, so the inert half costs the
            // database nothing per compute and minute (review of #161, P3 2). Every automatic compute is counted here,
            // also one with `concurrency` pinned or no limit set, which the step itself would leave alone.
            if !self.in_force(&backend) {
                if let Some(m) = &self.metrics {
                    m.auto_held(Hold::Pending.as_str());
                }
                continue;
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
        Ok(if full { Step::More } else { Step::Done })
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
        lock_wait(&mut tx).await?;
        if !lock_claim(&mut tx, key).await? {
            tx.rollback().await?;
            return Ok(ConcurrencyStep::Nothing);
        }
        let outcome = match self.gate(&mut tx, key).await? {
            Gate::Open {
                c,
                own,
                bounds,
                since,
            } => {
                let last = last_change(&mut tx, key, Knob::Concurrency).await?;
                // A person's change of the limits, bounds, pin or mode starts the evidence again (`auto_since`): the
                // window must lie wholly after it, so no step rests on signals of the setting before (review of
                // #161, P3 1). After Auto's own change the interval is longer than the window.
                if last.is_some_and(|at| now.duration_since(at) < INTERVAL)
                    || now.duration_since(since) < auto_concurrency::WINDOW
                {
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
            "SELECT backend, limits, mode, auto_bounds, pinned, auto_values, \
                    (extract(epoch FROM auto_since) * 1000000)::bigint AS \"since_us!\" \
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
            since: time(row.since_us, "computes.auto_since")?,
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
        lock_wait(&mut tx).await?;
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
        let reset = time(row.since_us, "computes.auto_since")?;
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

/// Where a `concurrency` step stands.
#[derive(Debug)]
enum Gate {
    /// Auto does not move it: mode, pin, or no limit in effect.
    Nothing,
    /// Auto would move it, but the limit is not in force.
    Pending,
    /// Auto moves it from `c`, the value in effect; its evidence starts at `since` (`computes.auto_since`).
    Open {
        c: u32,
        own: Option<u32>,
        bounds: Bounds,
        since: Timestamp,
    },
}

/// Sets the transaction's [`LOCK_WAIT`].
async fn lock_wait(tx: &mut TenantTx) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('lock_timeout', $1, true) AS \"set!\"",
        LOCK_WAIT
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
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
    // `usage`: the engine's own end, no result-cache replay, and a `wall_ns` that is not 0 (a replay's). A null
    // `wall_ns` is a row with no usage columns (an engine before them): it is a real query, so it counts toward the
    // five-query minimum and its queue wait, a null spill counting as 0 (review of #161, P3 4).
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
    // Live queries of every current member, a draining one included: while two members overlap (a restart, a
    // switch) their queries are summed against one limit. One member runs one engine process today, so the sum is
    // the compute's load; a compute of several engine processes needs this read again (review of #161, P3 5). A
    // live row whose query already has its history row is left out: it lingers after the end (P3 3).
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
           AND (l.state = 'queued' OR (l.state = 'running' AND l.started_at IS NOT NULL)) \
           AND NOT EXISTS (SELECT 1 FROM query_history h \
               WHERE h.org_id = l.org_id AND h.workspace_id = l.workspace_id AND h.query_id = l.query_id \
                 AND h.session_id = l.session_id AND h.compute_id = l.compute_id)",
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
            ended_at: time(r.ended_us, "query_history.ended_at")?,
            started_at: r
                .started_us
                .map(|us| time(us, "query_history.started_at"))
                .transpose()?,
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
            submitted_at: time(r.submitted_us, "query_live.submitted_at")?,
            started_at: r
                .started_us
                .map(|us| time(us, "query_live.started_at"))
                .transpose()?,
        });
    }
    Ok(by_compute
        .into_iter()
        .map(|(id, (e, l))| (id, Window::of(&e, &l, now)))
        .collect())
}

/// The time `us` microseconds after the epoch; `what` names the column in the error.
fn time(us: i64, what: &str) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(us).map_err(|e| StoreError::Refused(format!("{what}: {e}")))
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
    us.map(|us| time(us, "compute_auto_decisions.decided_at"))
        .transpose()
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
                started_at: time(r.started_us, "compute_intervals.started_at")?,
                stopped_at: r
                    .stopped_us
                    .map(|us| time(us, "compute_intervals.stopped_at"))
                    .transpose()?,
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
