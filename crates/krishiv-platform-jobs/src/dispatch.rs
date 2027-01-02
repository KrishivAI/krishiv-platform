// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dispatch's pass: claims the ready task attempts of every organization under a
//! lease.
//!
//! [`Dispatch::pass`] reads the ready attempts as the cross-organization role with no holder set, live runs before
//! backfills and then by ready time, and claims them in one transaction per holder (organization and workspace). That
//! transaction locks the runs, then their attempts, each with its whole predicate repeated (`SKIP LOCKED`), so an
//! attempt another copy took, or whose run was cancelled in between, is left alone.
//!
//! **What holds an attempt back.** It stays `pending` with a wait reason, and a run that has not started goes
//! `waiting` with the same reason and what holds it:
//! - `overlap`: its run was inserted behind an active run of the job, and an older run of the job is still active;
//! - `concurrency`: the workspace runs as many attempts as it may. One copy at a time claims for a workspace (an
//!   advisory lock of the transaction), so the count is exact;
//! - the reason [`ComputePlacement`] gives when no compute can take the run now.
//!
//! An attempt of a run whose job was deleted has no definition to run: it ends `cancelled`, and its run with it when
//! nothing else of the run is left (`job_deleted`).
//!
//! A retry whose earlier attempt's engine session is not confirmed closed is not ready, and is not marked, unless a
//! repair accepted that the earlier statement may still finish.
//!
//! **Bounds.** A pass claims at most [`MAX_PER_ORG`] attempts of one organization and never more than the copy's free
//! executor slots. Those left over are not marked: the next pass takes them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::placement::{
    ComputePlacement, Placement, PlacementRequest, PlacementWait,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{ApiError, PlatformId, RunId};
use serde_json::json;
use sqlx::Row as _;
use uuid::Uuid;

use crate::metrics::{RunEnd, seconds};
use crate::model::{AttemptState, RunState, TaskKind, WaitReason};
use crate::outcome;
use crate::scheduler::{
    self, ACTIVE, Actor, AttemptKey, Holder, LEASE, attempt_key, stored, work_open,
};

/// Most attempts of one organization a pass claims.
pub const MAX_PER_ORG: usize = 50;
/// Most attempts of one workspace that run at once, by default.
pub const WORKSPACE_RUNNING: i64 = 100;
/// Most attempts one copy executes at once, by default.
pub const EXECUTOR_SLOTS: usize = 200;
/// Ready attempts read at a time; a pass reads on until none is left or its slots are used.
const PAGE: i64 = 200;

/// What holds an attempt over the workspace's cap, as `runs.wait_holder` says it.
const WORKSPACE_CAP: &str = "workspace";

/// Whether an earlier attempt of `a`'s task has an engine session or a sandbox whose end is not confirmed: `a` is not
/// ready until it is, so nothing of the earlier attempt can still run next to it. A person who repairs the run may give up
/// this wait ([`crate::api::RepairRun::accept_unfinished`]).
const SESSION_OPEN: &str = concat!(
    "EXISTS (SELECT 1 FROM task_attempts p \
      WHERE p.org_id = a.org_id AND p.workspace_id = a.workspace_id AND p.run_id = a.run_id \
        AND p.task_key = a.task_key AND (p.repair_pass, p.attempt) < (a.repair_pass, a.attempt) \
        AND p.close_waived_at IS NULL AND ",
    work_open!("p"),
    ")"
);

/// Whether an attempt of an earlier run of `a`'s job has ended and its sandbox is not confirmed gone: `a` waits for it,
/// so two runs of a job do not run side by side after the first one has ended. A repair queues its run anew, behind
/// `a`'s; what the passes before it left open is waited for all the same. Backfills neither wait nor are waited for.
const SANDBOX_OPEN: &str = "EXISTS (SELECT 1 FROM runs me \
      JOIN task_attempts p ON p.org_id = me.org_id AND p.workspace_id = me.workspace_id \
      JOIN runs o ON o.org_id = p.org_id AND o.workspace_id = p.workspace_id AND o.id = p.run_id \
      WHERE me.org_id = a.org_id AND me.workspace_id = a.workspace_id AND me.id = a.run_id \
        AND p.session_closed_at IS NULL AND p.executor_ref IS NOT NULL AND p.task_kind IN ('python', 'container') \
        AND p.state NOT IN ('pending', 'waiting', 'running') AND p.close_waived_at IS NULL \
        AND o.job_id = me.job_id AND o.id <> me.id \
        AND ((o.queued_at, o.id) < (me.queued_at, me.id) OR p.repair_pass < o.repair_pass) \
        AND o.trigger_kind <> 'backfill' AND me.trigger_kind <> 'backfill')";

/// The oldest active run of the job before run `r`, when `r` waits behind active runs (the Trigger's mark).
fn held_by() -> String {
    format!(
        "(SELECT o.id FROM runs o \
          WHERE r.overlap_outcome = 'queued' AND r.state IN ('queued', 'waiting') \
            AND o.org_id = r.org_id AND o.workspace_id = r.workspace_id AND o.job_id = r.job_id \
            AND o.trigger_kind <> 'backfill' AND o.state IN {ACTIVE} AND (o.queued_at, o.id) < (r.queued_at, r.id) \
          ORDER BY o.queued_at, o.id LIMIT 1)"
    )
}

/// One copy's Dispatch.
#[derive(Debug, Clone, Copy)]
pub struct Dispatch<'a> {
    /// The store.
    pub store: &'a Store,
    /// This copy, the `lease_owner` of its claims.
    pub copy: Uuid,
    /// The task kinds this copy has an executor for; attempts of another kind are left to a copy that has one.
    pub kinds: &'a [TaskKind],
    /// Chooses each run's compute.
    pub placement: &'a dyn ComputePlacement,
    /// Most attempts of one workspace that run at once.
    pub workspace_running: i64,
    /// Counts how long attempts waited and the runs that end.
    pub metrics: &'a Metrics,
}

/// An attempt this copy holds: what its executor starts with. Every write the executor makes is fenced by the copy
/// and `lease_epoch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// The organization and workspace.
    pub holder: Holder,
    /// The attempt.
    pub attempt: AttemptKey,
    /// The fence of this claim.
    pub lease_epoch: i64,
    /// What the task runs.
    pub kind: TaskKind,
    /// The job version the run executes.
    pub job_version_id: Uuid,
    /// The run's compute.
    pub compute_id: Uuid,
    /// The engine session to open, under this id and once; only for a kind that sends statements.
    pub engine_session_id: Option<Uuid>,
}

/// Why a claim was not made.
#[derive(Debug)]
pub enum Failure {
    /// The database, or a stored value this release cannot read.
    Store(StoreError),
    /// The placement question had no answer for this run.
    Placement {
        /// The run.
        run_id: Uuid,
        /// The answer.
        error: ApiError,
    },
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The attempts this copy now holds, in the order claimed.
    pub claimed: Vec<Claim>,
    /// What failed, by holder; those attempts stay ready and the next pass tries them again.
    pub failed: Vec<(Holder, Failure)>,
    /// The search itself failed and ended the pass. Earlier pages may have been claimed: `claimed` still holds them.
    pub search_failed: Option<StoreError>,
}

/// A place in the ready attempts' order.
#[derive(Debug, Clone)]
struct Cursor {
    rank: i32,
    ready_us: i64,
    attempt: AttemptKey,
}

/// A ready attempt as the search saw it.
#[derive(Debug)]
struct Candidate {
    /// 0 for a live run, 1 for a backfill.
    rank: i32,
    holder: Holder,
    attempt: AttemptKey,
    run_as: Uuid,
    /// The run's compute, once an attempt of it was claimed.
    compute_id: Option<Uuid>,
    /// The job version's choice; `None` when the version is gone.
    compute: Option<String>,
    /// What the run waits on, as the last pass wrote it.
    held: bool,
}

/// Why a run has no [`Place`].
#[derive(Debug)]
enum Unplaced {
    /// Not now: the reason and what holds it.
    Wait(WaitReason, String),
    /// The run-as identity is refused it, and the run ends: which rule, and what refused it.
    Refused(outcome::Refusal, String),
}

/// Where a run executes: its compute, and the rule that chose it when that is decided now.
#[derive(Debug, Clone, Copy)]
struct Place {
    compute_id: Uuid,
    rule: Option<i16>,
}

/// A run under its lock.
#[derive(Debug)]
struct Locked {
    state: RunState,
    compute_id: Option<Uuid>,
    held_by: Option<Uuid>,
}

/// One holder's transaction.
#[derive(Debug, Default)]
struct HolderPass {
    claimed: Vec<Claim>,
    /// How long each of `claimed` waited since it was due.
    waited: Vec<Duration>,
    /// The runs that ended.
    run_ends: Vec<RunEnd>,
    /// The workspace is at its cap.
    capped: bool,
}

impl Dispatch<'_> {
    /// Claims the attempts ready at `now` (the database's time, never this copy's own clock), at most `free_slots`. It returns no `Result`: a claim is committed holder
    /// by holder, and those made before an error must still reach their executors.
    pub async fn pass(&self, now: Timestamp, free_slots: usize) -> Pass {
        let mut done = Pass::default();
        let mut per_org: HashMap<Uuid, usize> = HashMap::new();
        let mut capped: Vec<Uuid> = Vec::new();
        let mut after: Option<Cursor> = None;
        while done.claimed.len() < free_slots {
            let full: Vec<Uuid> = per_org
                .iter()
                .filter(|(_, n)| **n >= MAX_PER_ORG)
                .map(|(org, _)| *org)
                .collect();
            let (page, last) = match self.ready(now, after.as_ref(), &full, &capped).await {
                Ok(Some(found)) => found,
                Ok(None) => break,
                Err(error) => {
                    done.search_failed = Some(error);
                    break;
                }
            };
            after = Some(last);
            // In the order of each holder's first attempt, so the oldest work gets the slots first; every
            // holder's live work before any backfill.
            let mut groups: Vec<(i32, Holder)> = Vec::new();
            let mut by_group: BTreeMap<(i32, Holder), Vec<Candidate>> = BTreeMap::new();
            for candidate in page {
                let group = (candidate.rank, candidate.holder);
                let of = by_group.entry(group).or_default();
                if of.is_empty() {
                    groups.push(group);
                }
                of.push(candidate);
            }
            for group in groups {
                let holder = group.1;
                let used = per_org.entry(holder.org_id).or_default();
                let budget = (MAX_PER_ORG - *used).min(free_slots - done.claimed.len());
                let candidates = by_group.remove(&group).unwrap_or_default();
                if budget == 0 {
                    continue;
                }
                let places = self.places(&holder, &candidates, &mut done.failed).await;
                match self.claim(&holder, &candidates, &places, now, budget).await {
                    Ok(made) => {
                        for waited in &made.waited {
                            self.metrics.job_attempt_started(*waited);
                        }
                        for end in &made.run_ends {
                            end.count(self.metrics);
                        }
                        *used += made.claimed.len();
                        if made.capped && !capped.contains(&holder.workspace_id) {
                            capped.push(holder.workspace_id);
                        }
                        done.claimed.extend(made.claimed);
                    }
                    Err(error) => done.failed.push((holder, Failure::Store(error))),
                }
            }
        }
        done
    }

    /// One page of the attempts ready at `now` in every organization but `full`, and where it ended; `None` past the
    /// last. Attempts of the workspaces `capped` that carry their wait reason already are left out, so a long queue
    /// behind the cap is marked once and not walked again.
    async fn ready(
        &self,
        now: Timestamp,
        after: Option<&Cursor>,
        full: &[Uuid],
        capped: &[Uuid],
    ) -> Result<Option<(Vec<Candidate>, Cursor)>, StoreError> {
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.as_str()).collect();
        let held_by = held_by();
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT * FROM ( \
                SELECT a.org_id, a.workspace_id, a.run_id, a.task_key, a.repair_pass, a.attempt, \
                       CASE r.priority WHEN 'live' THEN 0 ELSE 1 END AS rank, \
                       (extract(epoch FROM coalesce(a.not_before, r.queued_at)) * 1000000)::bigint AS ready_us, \
                       r.run_as_principal, r.compute_id, v.definition->>'compute' AS compute, v.id IS NULL AS no_version, \
                       {held_by} IS NOT NULL AS held \
                FROM task_attempts a \
                JOIN runs r ON r.org_id = a.org_id AND r.workspace_id = a.workspace_id AND r.id = a.run_id \
                LEFT JOIN job_versions v ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id \
                                        AND v.id = r.job_version_id \
                WHERE a.state = 'pending' AND (a.not_before IS NULL OR a.not_before <= to_timestamp($1::bigint / 1000000.0)) \
                  AND a.task_kind = ANY($2) AND r.state IN ('queued', 'waiting', 'running') \
                  AND r.cancel_requested_at IS NULL AND a.org_id <> ALL($3) \
                  AND NOT {SESSION_OPEN} AND NOT {SANDBOX_OPEN} \
                  AND NOT (a.workspace_id = ANY($4) AND a.wait_reason IS NOT DISTINCT FROM 'concurrency')) ready \
             WHERE (rank, ready_us, run_id, task_key, repair_pass, attempt) > ($5, $6, $7, $8, $9, $10) \
             ORDER BY rank, ready_us, run_id, task_key, repair_pass, attempt LIMIT $11"
        )))
        .bind(now.as_microsecond())
        .bind(kinds)
        .bind(full)
        .bind(capped)
        .bind(after.map_or(-1, |c| c.rank))
        .bind(after.map_or(0, |c| c.ready_us))
        .bind(after.map_or(Uuid::nil(), |c| c.attempt.run_id))
        .bind(after.map_or("", |c| c.attempt.task_key.as_str()))
        .bind(after.map_or(0, |c| stored(c.attempt.repair_pass)))
        .bind(after.map_or(0, |c| stored(c.attempt.attempt)))
        .bind(PAGE)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut last = None;
        let mut page = Vec::with_capacity(rows.len());
        for row in rows {
            let attempt = attempt_key(&row)?;
            last = Some(Cursor {
                rank: row.try_get("rank")?,
                ready_us: row.try_get("ready_us")?,
                attempt: attempt.clone(),
            });
            let no_version: bool = row.try_get("no_version")?;
            let compute: Option<String> = row.try_get("compute")?;
            page.push(Candidate {
                rank: row.try_get("rank")?,
                holder: Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                },
                attempt,
                run_as: row.try_get("run_as_principal")?,
                compute_id: row.try_get("compute_id")?,
                // A definition that does not name one means `auto`, as `JobDefinition` reads it.
                compute: (!no_version).then(|| compute.unwrap_or_else(|| "auto".to_owned())),
                held: row.try_get("held")?,
            });
        }
        Ok(last.map(|last| (page, last)))
    }

    /// The place of each run of `candidates` that is not held: asked before the claim's transaction, so no lock is
    /// held while another module answers.
    async fn places(
        &self,
        holder: &Holder,
        candidates: &[Candidate],
        failed: &mut Vec<(Holder, Failure)>,
    ) -> HashMap<Uuid, Result<Place, Unplaced>> {
        let mut places = HashMap::new();
        let mut asked = HashSet::new();
        for candidate in candidates {
            let run_id = candidate.attempt.run_id;
            if candidate.held || !asked.insert(run_id) {
                continue;
            }
            if let Some(compute_id) = candidate.compute_id {
                places.insert(
                    run_id,
                    Ok(Place {
                        compute_id,
                        rule: None,
                    }),
                );
                continue;
            }
            // Its job was deleted: the claim's transaction ends it.
            let Some(compute) = candidate.compute.clone() else {
                continue;
            };
            let request = PlacementRequest {
                org_id: holder.org_id,
                workspace_id: holder.workspace_id,
                run_id,
                run_as: candidate.run_as,
                compute,
            };
            match self.placement.place(&request).await {
                Ok(Placement::On { compute_id, rule }) => {
                    places.insert(
                        run_id,
                        Ok(Place {
                            compute_id,
                            rule: Some(rule),
                        }),
                    );
                }
                Ok(Placement::Wait { reason, holder }) => {
                    let reason = match reason {
                        PlacementWait::Quota => WaitReason::Quota,
                        PlacementWait::Machine => WaitReason::Machine,
                        PlacementWait::SmallJobGroupFull => WaitReason::SmallJobGroupFull,
                        PlacementWait::ComputeRefused => WaitReason::ComputeRefused,
                    };
                    places.insert(run_id, Err(Unplaced::Wait(reason, holder)));
                }
                Ok(Placement::NotAllowed { holder }) => {
                    let why = outcome::Refusal::RunAs;
                    places.insert(run_id, Err(Unplaced::Refused(why, holder)));
                }
                Ok(Placement::OverPolicy { holder }) => {
                    let why = outcome::Refusal::ComputePolicy;
                    places.insert(run_id, Err(Unplaced::Refused(why, holder)));
                }
                Err(error) => failed.push((*holder, Failure::Placement { run_id, error })),
            }
        }
        places
    }

    /// Claims up to `budget` of one holder's `candidates` in one transaction, and marks the ones that wait.
    async fn claim(
        &self,
        holder: &Holder,
        candidates: &[Candidate],
        places: &HashMap<Uuid, Result<Place, Unplaced>>,
        now: Timestamp,
        budget: usize,
    ) -> Result<HolderPass, StoreError> {
        let mut made = HolderPass::default();
        let mut tx = holder.begin(self.store).await?;
        // One copy at a time counts and claims in a workspace, else two copies would each fill the same free places.
        let alone: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('jobs_dispatch:' || $1::text, 0))",
        )
        .bind(holder.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        if !alone {
            tx.rollback().await?;
            return Ok(made);
        }
        let mut runs = lock_runs(&mut tx, holder, candidates).await?;
        let ready = lock_attempts(&mut tx, holder, &runs, now).await?;
        let mut running: i64 =
            sqlx::query_scalar(
                "SELECT count(*) FROM task_attempts WHERE org_id = $1 AND workspace_id = $2 AND state = 'running' AND task_kind NOT IN ('run_job', 'pipeline_refresh')",
            )
            .bind(holder.org_id)
            .bind(holder.workspace_id)
            .fetch_one(&mut *tx)
                .await?;
        let mut ended = HashSet::new();
        for candidate in candidates {
            if made.claimed.len() == budget {
                break;
            }
            let key = &candidate.attempt;
            let (Some(run), Some((kind, version))) = (runs.get_mut(&key.run_id), ready.get(key))
            else {
                continue;
            };
            if candidate.compute.is_none() {
                if ended.insert(key.run_id) {
                    let end = outcome::end_deleted(&mut tx, holder, ACTOR, key.run_id).await?;
                    made.run_ends.extend(end);
                }
                continue;
            }
            // Ahead of what would make it wait: no wait ends a refusal. A run that has a compute keeps it.
            if run.compute_id.is_none()
                && let Some(Err(Unplaced::Refused(why, by))) = places.get(&key.run_id)
            {
                if ended.insert(key.run_id) {
                    let end =
                        outcome::end_refused(&mut tx, holder, ACTOR, key.run_id, *why, by).await?;
                    made.run_ends.extend(end);
                }
                continue;
            }
            if let Some(older) = run.held_by {
                let by = RunId::from_uuid(older).to_string();
                wait(&mut tx, holder, key, run, WaitReason::Overlap, &by).await?;
                continue;
            }
            // The tasks of the run that a `run_job` task waits for count themselves.
            let counts = !kind.only_waits();
            if counts && running >= self.workspace_running {
                made.capped = true;
                let reason = WaitReason::Concurrency;
                wait(&mut tx, holder, key, run, reason, WORKSPACE_CAP).await?;
                continue;
            }
            // A run another copy placed since the search keeps that place.
            let place = match (run.compute_id, places.get(&key.run_id)) {
                (Some(compute_id), _) => Place {
                    compute_id,
                    rule: None,
                },
                (None, Some(Ok(place))) => *place,
                (None, Some(Err(Unplaced::Wait(reason, by)))) => {
                    wait(&mut tx, holder, key, run, *reason, by).await?;
                    continue;
                }
                // Ended above.
                (None, Some(Err(Unplaced::Refused(..)))) => continue,
                // Held when the search read it, or its question failed: the next pass asks.
                (None, None) => continue,
            };
            start_run(&mut tx, holder, key.run_id, run, place).await?;
            let claim = Claim {
                holder: *holder,
                attempt: key.clone(),
                lease_epoch: 0,
                kind: *kind,
                job_version_id: *version,
                compute_id: place.compute_id,
                engine_session_id: matches!(kind, TaskKind::Sql).then(Uuid::new_v4),
            };
            let (claim, waited) = lease(&mut tx, self.copy, claim).await?;
            made.claimed.push(claim);
            made.waited.push(waited);
            running += i64::from(counts);
        }
        tx.commit().await?;
        Ok(made)
    }
}

/// Locks the candidates' runs that can still start, by id (the one lock order: runs, then attempts). A run locked by
/// someone else is left to the next pass.
async fn lock_runs(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    candidates: &[Candidate],
) -> Result<HashMap<Uuid, Locked>, StoreError> {
    let ids: Vec<Uuid> = candidates.iter().map(|c| c.attempt.run_id).collect();
    let held_by = held_by();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT r.id, r.state, r.compute_id, {held_by} AS held_by FROM runs r \
         WHERE r.org_id = $2 AND r.workspace_id = $3 AND r.id = ANY($1) AND r.state IN ('queued', 'waiting', 'running') AND r.cancel_requested_at IS NULL \
         ORDER BY r.id FOR UPDATE OF r SKIP LOCKED"
    )))
    .bind(ids)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut runs = HashMap::with_capacity(rows.len());
    for row in rows {
        let state: String = row.try_get("state")?;
        let Some(state) = RunState::parse(&state) else {
            continue;
        };
        runs.insert(
            row.try_get("id")?,
            Locked {
                state,
                compute_id: row.try_get("compute_id")?,
                held_by: row.try_get("held_by")?,
            },
        );
    }
    Ok(runs)
}

/// Locks the attempts of `runs` that are still ready, with their kind and job version.
async fn lock_attempts(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    runs: &HashMap<Uuid, Locked>,
    now: Timestamp,
) -> Result<HashMap<AttemptKey, (TaskKind, Uuid)>, StoreError> {
    let ids: Vec<Uuid> = runs.keys().copied().collect();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT a.run_id, a.task_key, a.repair_pass, a.attempt, a.task_kind, a.job_version_id FROM task_attempts a \
         WHERE a.org_id = $3 AND a.workspace_id = $4 AND a.run_id = ANY($1) AND a.state = 'pending' \
           AND (a.not_before IS NULL OR a.not_before <= to_timestamp($2::bigint / 1000000.0)) \
           AND NOT {SESSION_OPEN} AND NOT {SANDBOX_OPEN} \
         ORDER BY a.run_id, a.task_key, a.repair_pass, a.attempt FOR UPDATE OF a SKIP LOCKED"
    )))
    .bind(ids)
    .bind(now.as_microsecond())
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut ready = HashMap::with_capacity(rows.len());
    for row in rows {
        // The search asked for known kinds only.
        if let Some(kind) = TaskKind::parse(&row.try_get::<String, _>("task_kind")?) {
            ready.insert(attempt_key(&row)?, (kind, row.try_get("job_version_id")?));
        }
    }
    Ok(ready)
}

/// Marks an attempt that cannot start now, and its run when none of it has started. A mark already there is not
/// written again, so a long wait costs no write per pass.
async fn wait(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    key: &AttemptKey,
    run: &mut Locked,
    reason: WaitReason,
    by: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE task_attempts SET wait_reason = $5 \
         WHERE run_id = $1 AND task_key = $2 AND repair_pass = $3 AND attempt = $4 \
           AND org_id = $6 AND workspace_id = $7 AND wait_reason IS DISTINCT FROM $5",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(reason.as_str())
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    if run.state == RunState::Running {
        return Ok(());
    }
    sqlx::query(
        "UPDATE runs SET state = $2, wait_reason = $3, wait_holder = $4 \
         WHERE org_id = $5 AND workspace_id = $6 AND id = $1 \
           AND (state, wait_reason, wait_holder) IS DISTINCT FROM ($2, $3, $4)",
    )
    .bind(key.run_id)
    .bind(RunState::Waiting.as_str())
    .bind(reason.as_str())
    .bind(by)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    if run.state == RunState::Queued {
        run.state = RunState::Waiting;
        let detail = json!({
            "state": RunState::Waiting.as_str(),
            "wait_reason": reason.as_str(),
            "wait_holder": by,
        });
        event(tx, holder, key.run_id, "run.state", detail).await?;
    }
    Ok(())
}

/// Moves a run to `running` with its compute, when its first attempt is claimed.
async fn start_run(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    id: Uuid,
    run: &mut Locked,
    place: Place,
) -> Result<(), StoreError> {
    if run.state == RunState::Running && run.compute_id.is_some() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE runs SET state = $2, wait_reason = NULL, wait_holder = NULL, compute_id = $3, \
                         compute_rule = coalesce($4, compute_rule), started_at = coalesce(started_at, now()) \
         WHERE org_id = $5 AND workspace_id = $6 AND id = $1",
    )
    .bind(id)
    .bind(RunState::Running.as_str())
    .bind(place.compute_id)
    .bind(place.rule)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    let started = run.state != RunState::Running;
    run.state = RunState::Running;
    run.compute_id = Some(place.compute_id);
    if started {
        event(
            tx,
            holder,
            id,
            "run.state",
            json!({ "state": RunState::Running.as_str() }),
        )
        .await?;
    }
    Ok(())
}

/// Writes the lease of `claim`, and answers it with its epoch and how long the attempt waited since it was due. The
/// expiry is the statement's time, not the transaction's start.
async fn lease(
    tx: &mut CrossOrgTx,
    copy: Uuid,
    claim: Claim,
) -> Result<(Claim, Duration), StoreError> {
    let key = &claim.attempt;
    // An attempt written with its run was due when the run was: at its fire time, when it has one. A backfill
    // run's fire time is the start of its step, not when it was due.
    let row = sqlx::query(
        "UPDATE task_attempts SET state = $5, wait_reason = NULL, lease_owner = $6, lease_epoch = lease_epoch + 1, \
                                  lease_expires_at = clock_timestamp() + make_interval(secs => $7), \
                                  compute_id = $8, engine_session_id = $9, started_at = now() \
         WHERE org_id = $10 AND workspace_id = $11 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
           AND attempt = $4 \
         RETURNING lease_epoch, (SELECT extract(epoch FROM clock_timestamp() - \
                CASE WHEN task_attempts.repair_pass = 0 AND task_attempts.attempt = 1 \
                          AND task_attempts.not_before = r.queued_at AND r.trigger_kind <> 'backfill' \
                     THEN coalesce(r.fire_time, r.queued_at) \
                     ELSE coalesce(task_attempts.not_before, r.queued_at) END)::float8 \
            FROM runs r WHERE r.org_id = task_attempts.org_id AND r.workspace_id = task_attempts.workspace_id \
                          AND r.id = task_attempts.run_id) AS waited",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(AttemptState::Running.as_str())
    .bind(copy)
    .bind(LEASE.as_secs_f64())
    .bind(claim.compute_id)
    .bind(claim.engine_session_id)
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    let detail = json!({
        "state": AttemptState::Running.as_str(),
        "task_key": key.task_key,
        "repair_pass": key.repair_pass,
        "attempt": key.attempt,
    });
    event(tx, &claim.holder, key.run_id, "task_attempt.state", detail).await?;
    let claim = Claim {
        lease_epoch: row.try_get("lease_epoch")?,
        ..claim
    };
    // Negative only when the caller's clock is ahead of the database's.
    Ok((claim, seconds(row.try_get("waited")?).unwrap_or_default()))
}

/// The timeline's actor.
const ACTOR: Actor = Actor::Loop("jobs.dispatch");

/// A timeline row and outbox event of this loop (see [`scheduler::event`]).
async fn event(
    tx: &mut CrossOrgTx,
    holder: &Holder,
    run: Uuid,
    kind: &'static str,
    detail: serde_json::Value,
) -> Result<(), StoreError> {
    scheduler::event(tx, holder, ACTOR, run, kind, detail).await
}
