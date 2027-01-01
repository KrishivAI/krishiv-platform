// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The outcome of an attempt and its run-level half. The caller holds the run's lock (`lock_run`) and the attempt's, so two attempts that end at once are
//! written one after the other and the second sees the first.
//!
//! **After the outcome,** in the same transaction:
//! 1. the attempt's retry, when one is owed ([`after_attempt`]); a retry waits for its backoff and, in Dispatch, for
//!    the close of the earlier attempt's engine session;
//! 2. an attempt for every task of the pass whose `after` tasks are all final (`due`): `pending`, or at once
//!    `upstream_failed` or `excluded`;
//! 3. the run's end, when no attempt is left.
//!
//! **How a run ends.** `cancelled` when its cancel was asked; else `failed` when the last attempt of any task ended
//! other than `succeeded` or `excluded`, also when a task with `run_if: any_failed` then ran; else `succeeded`. A run
//! whose cancel was asked gets no new attempt, and its attempts that have not started end with it.
//!
//! A run whose job was deleted has no definition left: no task follows, and it ends `failed` unless it was cancelled.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use jiff::SignedDuration;
use krishiv_platform_store::StoreError;
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::condition::{Expression, Scope};
use crate::definition::{Items, ItemsValue, JobDefinition, MAX_ITEMS, TaskDefinition, item_key};
use crate::jobs::KRISHIV_JOB_RUN_AS_NOT_ALLOWED;
use crate::metrics::{RunEnd, seconds};
use crate::model::{AttemptState, RunIf, RunState, TaskKind, TriggerKind};
use crate::scheduler::{
    Actor, AttemptKey, HeldTx, Holder, Next, RUN_READY, STATEMENT_ENDED, after_attempt, event,
    stored,
};

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The task did its work.
    Succeeded,
    /// The task failed.
    Failed(Failure),
    /// The task's timeout passed.
    TimedOut(Failure),
    /// The run's cancel reached the task.
    Cancelled,
    /// The work is gone and no statement of it was sent. The task ends `failed` instead when one was, or when it was
    /// lost [`crate::scheduler::MAX_LOST`] times before.
    Lost(Failure),
}

/// Why an attempt did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The error class.
    pub class: String,
    /// The message, redacted by the caller. It is stored on the attempt and is in no event.
    pub message: String,
}

impl End {
    const fn state(&self) -> AttemptState {
        match self {
            Self::Succeeded => AttemptState::Succeeded,
            Self::Failed(_) => AttemptState::Failed,
            Self::TimedOut(_) => AttemptState::TimedOut,
            Self::Cancelled => AttemptState::Cancelled,
            Self::Lost(_) => AttemptState::Lost,
        }
    }

    pub(crate) const fn failure(&self) -> Option<&Failure> {
        match self {
            Self::Failed(f) | Self::TimedOut(f) | Self::Lost(f) => Some(f),
            Self::Succeeded | Self::Cancelled => None,
        }
    }
}

/// A run under its lock.
#[derive(Debug)]
pub(crate) struct LockedRun {
    id: Uuid,
    state: Option<RunState>,
    cancel: bool,
    version: Uuid,
    pass: u32,
    /// The tasks of the current repair pass; `None` is every task.
    set: Option<Vec<String>>,
}

impl LockedRun {
    /// Its state; `None` for one a newer release wrote.
    pub(crate) const fn state(&self) -> Option<RunState> {
        self.state
    }

    /// Its current repair pass.
    pub(crate) const fn pass(&self) -> u32 {
        self.pass
    }

    /// Whether no attempt of it may start any more: its cancel was asked, or it is over.
    pub(crate) fn stopped(&self) -> bool {
        self.cancel || self.state.is_some_and(RunState::is_final)
    }
}

/// Locks the run, before any of its attempts; `None` when it is gone.
pub(crate) async fn lock_run<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    id: Uuid,
) -> Result<Option<LockedRun>, StoreError> {
    let row = sqlx::query(
        "SELECT state, cancel_requested_at IS NOT NULL AS cancel, job_version_id, repair_pass, repair_set \
         FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1 FOR UPDATE",
    )
    .bind(id)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(LockedRun {
        id,
        state: RunState::parse(&row.try_get::<String, _>("state")?),
        cancel: row.try_get("cancel")?,
        version: row.try_get("job_version_id")?,
        pass: number(row.try_get("repair_pass")?)?,
        set: row.try_get("repair_set")?,
    }))
}

fn number(n: i32) -> Result<u32, StoreError> {
    u32::try_from(n).map_err(|e| StoreError::from(sqlx::Error::Decode(e.into())))
}

/// The last attempt of a task, over all passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Last {
    pass: u32,
    /// `None` for a state a newer release wrote: not final.
    state: Option<AttemptState>,
}

impl Last {
    fn is_final(self) -> bool {
        self.state.is_some_and(AttemptState::is_final)
    }

    fn ended_well(self) -> bool {
        matches!(
            self.state,
            Some(AttemptState::Succeeded | AttemptState::Excluded)
        )
    }
}

/// `KRISHIV_JOB_CONDITION_FAILED`: a condition task's expression had no result.
pub const CONDITION_FAILED: &str = "KRISHIV_JOB_CONDITION_FAILED";

/// `KRISHIV_JOB_FOR_EACH_ITEMS`: a `for_each` task's list is not a list of at most 1,000 strings.
pub const FOR_EACH_ITEMS: &str = "KRISHIV_JOB_FOR_EACH_ITEMS";

/// The name a condition's result has among its task's values.
const RESULT: &str = "result";

/// What [`write`] did besides the attempt's end.
#[derive(Debug, Default)]
pub(crate) struct Written {
    /// The retry it inserted.
    pub(crate) retry: Option<AttemptKey>,
    /// The run's end, to count after the commit.
    pub(crate) run_end: Option<RunEnd>,
}

/// The number of the attempt's last statement when it was sent and has no recorded end: it may have taken effect, or may
/// still do so.
async fn unsettled<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    key: &AttemptKey,
) -> Result<Option<i32>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT cardinality(a.query_ids) FROM task_attempts a \
         WHERE a.org_id = $6 AND a.workspace_id = $7 AND a.run_id = $1 AND a.task_key = $2 AND a.repair_pass = $3 AND a.attempt = $4 \
           AND cardinality(a.query_ids) > 0 \
           AND NOT EXISTS (SELECT 1 FROM job_run_events e WHERE e.run_id = a.run_id AND e.kind = $5 \
                             AND e.org_id = a.org_id AND e.workspace_id = a.workspace_id \
                             AND e.detail->>'query_id' = a.query_ids[cardinality(a.query_ids)])",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(STATEMENT_ENDED)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Writes the outcome `end` of the attempt `key` and what follows from it. The caller checked its fence and holds the
/// locks of the run and the attempt.
///
/// **An attempt with a statement whose end is not known gets no retry**, however it ended and whatever the task asks
/// for: the retry could write the same rows beside it.
pub(crate) async fn write<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: &LockedRun,
    key: &AttemptKey,
    kind: TaskKind,
    end: &End,
) -> Result<Written, StoreError> {
    let definition = definition(tx, holder, run.version).await?;
    let over = run.state.is_some_and(RunState::is_final);
    let (failed, lost) = earlier(tx, holder, key).await?;
    let unsettled = match end.failure() {
        Some(_) => unsettled(tx, holder, key).await?,
        None => None,
    };
    let next = match definition
        .as_ref()
        .and_then(|d| d.retry_policy(&key.task_key))
    {
        Some((retries, backoff)) if !run.cancel && !over && unsettled.is_none() => after_attempt(
            end.state(),
            retries,
            failed,
            lost,
            SignedDuration::from_secs(i64::from(backoff)),
        ),
        _ => Next::TaskEnds,
    };
    // A task is `lost` only while another attempt follows; the last loss is its failure.
    let state = match (end.state(), next) {
        (AttemptState::Lost, Next::TaskEnds) => AttemptState::Failed,
        (state, _) => state,
    };
    let failure = end.failure().map(|f| Failure {
        class: f.class.clone(),
        message: match unsettled {
            Some(n) => format!(
                "{}. Statement {n} was sent and its end is not known: it may have taken effect or may still do so, so \
                 the task is not tried again by itself",
                f.message
            ),
            None => f.message.clone(),
        },
    });
    sqlx::query(
        "UPDATE task_attempts SET state = $5, error_class = $6, error_message = $7, ended_at = now(), \
                                  lease_expires_at = NULL \
         WHERE org_id = $8 AND workspace_id = $9 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
           AND attempt = $4",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(state.as_str())
    .bind(failure.as_ref().map(|f| f.class.as_str()))
    .bind(failure.as_ref().map(|f| f.message.as_str()))
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    let mut detail = attempt_detail(key, state);
    if let Some(failure) = &failure {
        detail["error_class"] = json!(failure.class);
    }
    event(tx, holder, actor, run.id, "task_attempt.state", detail).await?;
    let mut written = Written::default();
    if let Next::Retry(wait) = next {
        let retry = AttemptKey {
            attempt: key.attempt + 1,
            ..key.clone()
        };
        insert(tx, holder, run, &retry, kind, AttemptState::Pending, wait).await?;
        written.retry = Some(retry);
    }
    if !over {
        written.run_end = run_level(tx, holder, actor, run, definition.as_ref()).await?;
    }
    // Also with no new attempt: the ended one gave its place in the workspace's cap back, and a run queued behind this
    // one may start.
    wake_dispatch(tx).await?;
    Ok(written)
}

/// The run-level half: the attempts that became due, then the run's end when none is left.
async fn run_level<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: &LockedRun,
    definition: Option<&JobDefinition>,
) -> Result<Option<RunEnd>, StoreError> {
    let mut last = last_attempts(tx, holder, run.id).await?;
    if run.cancel {
        cancel_unstarted(tx, holder, actor, run, &mut last).await?;
    } else if let Some(definition) = definition {
        let mut branches = branches(tx, holder, run.id, definition, &last).await?;
        loop {
            let mut decided = false;
            let ready = due(
                definition,
                run.set.as_deref(),
                run.pass,
                &mut last,
                &branches,
            );
            for (i, mut state) in ready {
                let task = &definition.tasks[i];
                let key = AttemptKey {
                    run_id: run.id,
                    task_key: task.key.clone(),
                    repair_pass: run.pass,
                    attempt: 1,
                };
                let mut failure = None;
                if task.kind == TaskKind::Condition && state == AttemptState::Pending {
                    match decide(tx, holder, run.id, definition, task, &last).await? {
                        Ok(result) => {
                            branches.insert(task.key.clone(), result);
                            keep_result(tx, holder, run.id, &task.key, result).await?;
                            state = AttemptState::Succeeded;
                        }
                        Err(why) => {
                            // Not the result an earlier pass had.
                            branches.remove(&task.key);
                            failure = Some(why);
                            state = AttemptState::Failed;
                        }
                    }
                    last.insert(
                        task.key.clone(),
                        Last {
                            pass: run.pass,
                            state: Some(state),
                        },
                    );
                    decided = true;
                }
                insert(
                    tx,
                    holder,
                    run,
                    &key,
                    task.kind,
                    state,
                    SignedDuration::ZERO,
                )
                .await?;
                let mut detail = attempt_detail(&key, state);
                if let Some(why) = failure {
                    fail_condition(tx, holder, &key, &why).await?;
                    detail["error_class"] = json!(CONDITION_FAILED);
                }
                if state.is_final() {
                    event(tx, holder, actor, run.id, "task_attempt.state", detail).await?;
                }
            }
            decided |= expand(tx, holder, actor, run, definition, &mut last).await?;
            // What follows a condition decided here, or a `for_each` ended here, is due now.
            if !decided {
                break;
            }
        }
    }
    let left = last.values().any(|l| !l.is_final());
    if run.cancel && run.state == Some(RunState::Running) {
        set_run(tx, holder, actor, run.id, RunState::Cancelling, None).await?;
    }
    if left {
        return Ok(None);
    }
    let (state, reason) = match definition {
        _ if run.cancel => (RunState::Cancelled, None),
        None => (RunState::Failed, Some("job_deleted")),
        // By the tasks of the version: an earlier pass may have run one that a repair's version does not have.
        Some(d)
            if d.tasks
                .iter()
                .all(|t| last.get(&t.key).is_some_and(|l| l.ended_well())) =>
        {
            (RunState::Succeeded, None)
        }
        Some(_) => (RunState::Failed, None),
    };
    set_run(tx, holder, actor, run.id, state, reason).await
}

/// What a repair runs.
#[derive(Debug)]
pub(crate) struct Reopen<'a> {
    /// The job version, and its definition.
    pub(crate) version: Uuid,
    pub(crate) definition: &'a JobDefinition,
    /// Whom the pass runs as.
    pub(crate) run_as: Uuid,
    pub(crate) parameters: &'a Value,
    /// The tasks asked for; `None` is every one that did not end well.
    pub(crate) tasks: Option<&'a [String]>,
}

/// Opens the finished `run` for its next repair pass (the jobs specification, section 10): the run is `queued` again, the
/// pass's set is written, and its tasks with nothing left to wait for get their attempts. Answers the pass, or `None`
/// with nothing written when no task would run. The caller checked that the run may be repaired.
pub(crate) async fn reopen<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: LockedRun,
    with: &Reopen<'_>,
) -> Result<Option<u32>, StoreError> {
    let last = last_attempts(tx, holder, run.id).await?;
    let set = repair_set(with.definition, with.tasks, &last);
    let run = LockedRun {
        id: run.id,
        state: Some(RunState::Queued),
        cancel: false,
        version: with.version,
        pass: run.pass + 1,
        set: Some(set),
    };
    let decided = branches(tx, holder, run.id, with.definition, &last).await?;
    let first = due(
        with.definition,
        run.set.as_deref(),
        run.pass,
        &mut last.clone(),
        &decided,
    );
    if !first.iter().any(|(_, state)| !state.is_final()) {
        return Ok(None);
    }
    // Placed again: the compute it had may be gone, and the version may name another.
    sqlx::query(
        "UPDATE runs SET state = $2, queued_at = now(), started_at = NULL, ended_at = NULL, wait_reason = NULL, \
                         logs_removed_at = NULL, wait_holder = NULL, cancel_requested_at = NULL, overlap_outcome = NULL, compute_id = NULL, \
                         compute_rule = NULL, job_version_id = $3, \
                         first_run_as = coalesce(first_run_as, run_as_principal), run_as_principal = $4, \
                         parameters = $5, repair_pass = $6, repair_set = $7 \
         WHERE org_id = $8 AND workspace_id = $9 AND id = $1",
    )
    .bind(run.id)
    .bind(RunState::Queued.as_str())
    .bind(run.version)
    .bind(with.run_as)
    .bind(with.parameters)
    .bind(stored(run.pass))
    .bind(&run.set)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    let detail = json!({ "state": RunState::Queued.as_str(), "repair_pass": run.pass });
    event(tx, holder, actor, run.id, "run.state", detail).await?;
    run_level(tx, holder, actor, &run, Some(with.definition)).await?;
    wake_dispatch(tx).await?;
    Ok(Some(run.pass))
}

/// The tasks a repair runs again: those of `chosen` (`None` is all) whose last attempt did not end well, those that
/// never had one (the run ended before them, or the version is newer), and every task after one of these.
fn repair_set(
    definition: &JobDefinition,
    chosen: Option<&[String]>,
    last: &HashMap<String, Last>,
) -> Vec<String> {
    let mut set: HashSet<&str> = definition
        .tasks
        .iter()
        .filter(|t| match last.get(&t.key) {
            None => true,
            Some(l) => !l.ended_well() && chosen.is_none_or(|c| c.contains(&t.key)),
        })
        .map(|t| t.key.as_str())
        .collect();
    loop {
        let before = set.len();
        for task in &definition.tasks {
            if task.after.iter().any(|up| set.contains(up.as_str())) {
                set.insert(&task.key);
            }
        }
        if set.len() == before {
            break;
        }
    }
    let tasks = definition.tasks.iter();
    tasks
        .filter(|t| set.contains(t.key.as_str()))
        .map(|t| t.key.clone())
        .collect()
}

/// Cancels the run `id`: what has not started ends now, and the run with it when nothing of it runs; else it is
/// `cancelling` until the holders of its running attempts, which read the mark when they renew, have stopped them.
/// A run that is over, or cancelled before, is left as it is. It starts with the run's lock. Answers whether this call
/// is the one that cancelled the run.
pub(crate) async fn cancel<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    id: Uuid,
) -> Result<(bool, Option<RunEnd>), StoreError> {
    let Some(mut run) = lock_run(tx, holder, id).await? else {
        return Ok((false, None));
    };
    if run.state.is_some_and(RunState::is_final) {
        return Ok((false, None));
    }
    let first = !run.cancel;
    if first {
        sqlx::query("UPDATE runs SET cancel_requested_at = now() WHERE org_id = $2 AND workspace_id = $3 AND id = $1")
            .bind(id)
            .bind(holder.org_id)
            .bind(holder.workspace_id)
            .execute(&mut **tx)
            .await?;
        run.cancel = true;
    }
    let end = run_level(tx, holder, actor, &run, None).await?;
    wake_dispatch(tx).await?;
    Ok((first, end))
}

/// Ends the run `id` as `timed_out` when it is `running` and its job's timeout has passed since it started: its running
/// attempts end `timed_out` with `class`, the others `cancelled`, and no task follows. It starts with the run's lock and
/// decides under it, so a run that ended, was cancelled or was started again since it was found is left as it is. The
/// engine sessions of the ended attempts are still to be closed.
pub(crate) async fn time_out<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    id: Uuid,
    class: &str,
) -> Result<Option<RunEnd>, StoreError> {
    let Some(run) = lock_run(tx, holder, id).await? else {
        return Ok(None);
    };
    if run.cancel || run.state != Some(RunState::Running) {
        return Ok(None);
    }
    let Some(seconds) = definition(tx, holder, run.version)
        .await?
        .and_then(|d| d.timeout_seconds)
    else {
        return Ok(None);
    };
    let passed: Option<bool> = sqlx::query_scalar(
        "SELECT started_at + make_interval(secs => $2) < clock_timestamp() FROM runs \
         WHERE org_id = $3 AND workspace_id = $4 AND id = $1",
    )
    .bind(id)
    .bind(f64::from(seconds))
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    if passed != Some(true) {
        return Ok(None);
    }
    let rows = sqlx::query(
        "UPDATE task_attempts \
         SET state = CASE state WHEN 'running' THEN 'timed_out' ELSE 'cancelled' END, \
             error_class = CASE state WHEN 'running' THEN $2 END, \
             error_message = CASE state WHEN 'running' THEN 'the run ran longer than its timeout' END, \
             wait_reason = NULL, ended_at = now(), lease_expires_at = NULL \
         WHERE org_id = $3 AND workspace_id = $4 AND run_id = $1 AND state IN ('pending', 'waiting', 'running') \
         RETURNING task_key, repair_pass, attempt, state = 'timed_out' AS ran",
    )
    .bind(id)
    .bind(class)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        let key = AttemptKey {
            run_id: id,
            task_key: row.try_get("task_key")?,
            repair_pass: number(row.try_get("repair_pass")?)?,
            attempt: number(row.try_get("attempt")?)?,
        };
        let detail = if row.try_get("ran")? {
            let mut detail = attempt_detail(&key, AttemptState::TimedOut);
            detail["error_class"] = json!(class);
            detail
        } else {
            attempt_detail(&key, AttemptState::Cancelled)
        };
        event(tx, holder, actor, id, "task_attempt.state", detail).await?;
    }
    let end = set_run(tx, holder, actor, id, RunState::TimedOut, None).await?;
    wake_dispatch(tx).await?;
    Ok(end)
}

/// Records that the close of the ended attempt's `session`, or the end of its sandbox when it has no session, is
/// confirmed, and wakes Dispatch: the attempt's retry is not claimed before. Not fenced: a close is the same whoever saw it, and a repeat changes nothing.
pub(crate) async fn session_closed<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    key: &AttemptKey,
    session: Option<Uuid>,
) -> Result<(), StoreError> {
    let closed = sqlx::query(
        "UPDATE task_attempts SET session_closed_at = now() \
         WHERE org_id = $6 AND workspace_id = $7 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
           AND attempt = $4 AND engine_session_id IS NOT DISTINCT FROM $5 \
           AND session_closed_at IS NULL AND state NOT IN ('pending', 'waiting', 'running')",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(session)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    if closed.rows_affected() > 0 {
        wake_dispatch(tx).await?;
    }
    Ok(())
}

/// Wakes Dispatch at the commit.
async fn wake_dispatch<T: HeldTx>(tx: &mut T) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(RUN_READY)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Ends what has not started of the run `id`, whose job was deleted, and the run with it when nothing of it runs:
/// `failed` when it had started, else `cancelled`, with reason `job_deleted`. It starts with the run's lock.
pub(crate) async fn end_deleted<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    id: Uuid,
) -> Result<Option<RunEnd>, StoreError> {
    let Some(run) = lock_run(tx, holder, id).await? else {
        return Ok(None);
    };
    let mut last = last_attempts(tx, holder, id).await?;
    cancel_unstarted(tx, holder, actor, &run, &mut last).await?;
    let over = run.state.is_some_and(RunState::is_final);
    if over || last.values().any(|l| !l.is_final()) {
        return Ok(None);
    }
    let state = if run.state == Some(RunState::Running) {
        RunState::Failed
    } else {
        RunState::Cancelled
    };
    set_run(tx, holder, actor, id, state, Some("job_deleted")).await
}

/// Why a run's run-as identity is refused a compute.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Refusal {
    /// It may not run there.
    RunAs,
    /// Its compute policy does not allow the compute.
    ComputePolicy,
}

impl Refusal {
    /// The error class of the attempts, and the reason of the run.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::RunAs => (KRISHIV_JOB_RUN_AS_NOT_ALLOWED, "run_as_not_allowed"),
            Self::ComputePolicy => ("KRISHIV_COMPUTE_POLICY_VIOLATION", "compute_policy"),
        }
    }
}

/// Ends the run `id` `failed` with the class of `why`, its attempts with it: its run-as identity is refused a
/// compute (`by` says by what), so it never starts. It starts with the run's lock; a run that is over or to
/// be cancelled is left as it is.
pub(crate) async fn end_refused<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    id: Uuid,
    why: Refusal,
    by: &str,
) -> Result<Option<RunEnd>, StoreError> {
    let Some(run) = lock_run(tx, holder, id).await? else {
        return Ok(None);
    };
    if run.cancel || run.state.is_none_or(RunState::is_final) {
        return Ok(None);
    }
    let (class, reason) = why.words();
    let rows = sqlx::query(
        "UPDATE task_attempts SET state = 'failed', error_class = $4, error_message = $5, wait_reason = NULL, \
                                  ended_at = now() \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1 AND state IN ('pending', 'waiting') \
         RETURNING task_key, repair_pass, attempt",
    )
    .bind(id)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(class)
    .bind(by)
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        let key = AttemptKey {
            run_id: id,
            task_key: row.try_get("task_key")?,
            repair_pass: number(row.try_get("repair_pass")?)?,
            attempt: number(row.try_get("attempt")?)?,
        };
        let mut detail = attempt_detail(&key, AttemptState::Failed);
        detail["error_class"] = json!(class);
        event(tx, holder, actor, id, "task_attempt.state", detail).await?;
    }
    set_run(tx, holder, actor, id, RunState::Failed, Some(reason)).await
}

/// What a `for_each` of `len` items does now: the items to start, or its end.
#[derive(Debug, PartialEq, Eq)]
struct Step {
    start: Range<usize>,
    end: Option<AttemptState>,
}

/// Items start in order, `concurrency` at once, and one that fails stops no other. `last` holds the items' attempts.
fn step(
    key: &str,
    len: usize,
    concurrency: usize,
    pass: u32,
    last: &HashMap<String, Last>,
) -> Step {
    let started: Vec<Last> = (0..len)
        .map_while(|n| last.get(&item_key(key, n)).filter(|l| l.pass == pass))
        .copied()
        .collect();
    let running = started.iter().filter(|l| !l.is_final()).count();
    let from = started.len();
    let to = len.min(from + concurrency.saturating_sub(running));
    let end = (from == len && running == 0).then(|| {
        if started.iter().all(|l| l.ended_well()) {
            AttemptState::Succeeded
        } else {
            AttemptState::Failed
        }
    });
    Step {
        start: from..to,
        end,
    }
}

/// Starts the items that are due of every `for_each` of the pass whose attempt is `pending`, and ends those with none
/// left. Answers whether one ended.
async fn expand<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: &LockedRun,
    definition: &JobDefinition,
    last: &mut HashMap<String, Last>,
) -> Result<bool, StoreError> {
    let mut ended = false;
    for task in &definition.tasks {
        let (Some(items), Some(nested)) = (&task.items, &task.task) else {
            continue;
        };
        let open = last
            .get(&task.key)
            .is_some_and(|l| l.pass == run.pass && l.state == Some(AttemptState::Pending));
        if !open {
            continue;
        }
        let len = match items {
            Items::List(items) => Some(items.len()),
            Items::Value(from) => {
                // A task that did not succeed may still hold the values of an earlier pass.
                let succeeded = last
                    .get(&from.task)
                    .is_some_and(|l| l.state == Some(AttemptState::Succeeded));
                list_value(tx, holder, run.id, from)
                    .await?
                    .filter(|v| succeeded && v.len() <= MAX_ITEMS)
                    .map(|v| v.len())
            }
        };
        let concurrency = task.concurrency.unwrap_or(1) as usize;
        let step = len.map_or(
            Step {
                start: 0..0,
                end: Some(AttemptState::Failed),
            },
            |len| step(&task.key, len, concurrency, run.pass, last),
        );
        for n in step.start {
            let key = AttemptKey {
                run_id: run.id,
                task_key: item_key(&task.key, n),
                repair_pass: run.pass,
                attempt: 1,
            };
            let state = AttemptState::Pending;
            insert(
                tx,
                holder,
                run,
                &key,
                nested.kind,
                state,
                SignedDuration::ZERO,
            )
            .await?;
            last.insert(
                key.task_key,
                Last {
                    pass: run.pass,
                    state: Some(state),
                },
            );
        }
        let Some(state) = step.end else { continue };
        let key = AttemptKey {
            run_id: run.id,
            task_key: task.key.clone(),
            repair_pass: run.pass,
            attempt: 1,
        };
        let why = len
            .is_none()
            .then_some("the value is not a list of at most 1,000 strings");
        sqlx::query(
            "UPDATE task_attempts SET state = $4, error_class = $5, error_message = $6, ended_at = now() \
             WHERE org_id = $7 AND workspace_id = $8 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = 1",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(state.as_str())
        .bind(why.map(|_| FOR_EACH_ITEMS))
        .bind(why)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .execute(&mut **tx)
        .await?;
        let mut detail = attempt_detail(&key, state);
        if why.is_some() {
            detail["error_class"] = json!(FOR_EACH_ITEMS);
        }
        event(tx, holder, actor, run.id, "task_attempt.state", detail).await?;
        last.insert(
            key.task_key,
            Last {
                pass: run.pass,
                state: Some(state),
            },
        );
        ended = true;
    }
    Ok(ended)
}

/// The tasks of the pass that get their first attempt now, by index in `definition`, with its state; `last` gets them
/// too. A task is due when it has no attempt in this pass and every task it follows is final: one of the pass by its
/// attempt in this pass, another by its last attempt. An attempt that is final at once may make further tasks due.
fn due(
    definition: &JobDefinition,
    set: Option<&[String]>,
    pass: u32,
    last: &mut HashMap<String, Last>,
    branches: &HashMap<String, bool>,
) -> Vec<(usize, AttemptState)> {
    let set: Option<HashSet<&str>> = set.map(|s| s.iter().map(String::as_str).collect());
    let in_pass = |key: &str| set.as_ref().is_none_or(|s| s.contains(key));
    let mut open: BTreeSet<usize> = (0..definition.tasks.len())
        .filter(|i| {
            let key = definition.tasks[*i].key.as_str();
            in_pass(key) && last.get(key).is_none_or(|l| l.pass < pass)
        })
        .collect();
    let mut out = Vec::new();
    loop {
        let found = open.iter().find_map(|i| {
            let task = &definition.tasks[*i];
            let ups: Option<Vec<AttemptState>> = task
                .after
                .iter()
                .map(|up| {
                    last.get(up)
                        .filter(|l| l.is_final() && (l.pass == pass || !in_pass(up)))
                        .and_then(|l| l.state)
                })
                .collect();
            ups.map(|ups| {
                let state = match first_state(task.run_if, &ups) {
                    AttemptState::Pending if !on_branch(task, branches, last) => {
                        AttemptState::Excluded
                    }
                    state => state,
                };
                (*i, state)
            })
        });
        let Some((i, state)) = found else { return out };
        open.remove(&i);
        last.insert(
            definition.tasks[i].key.clone(),
            Last {
                pass,
                state: Some(state),
            },
        );
        out.push((i, state));
    }
}

/// The state of a task's first attempt once the tasks it follows ended as `ups`.
fn first_state(run_if: RunIf, ups: &[AttemptState]) -> AttemptState {
    let failed = ups
        .iter()
        .any(|s| !matches!(s, AttemptState::Succeeded | AttemptState::Excluded));
    let excluded = ups.contains(&AttemptState::Excluded);
    match run_if {
        RunIf::AllDone => AttemptState::Pending,
        RunIf::AnyFailed if failed => AttemptState::Pending,
        RunIf::AnyFailed => AttemptState::Excluded,
        RunIf::AllSucceeded if failed => AttemptState::UpstreamFailed,
        RunIf::AllSucceeded if excluded => AttemptState::Excluded,
        RunIf::AllSucceeded => AttemptState::Pending,
    }
}

/// Whether every condition the task's `when` names succeeded, with the result it asks for. A repair pass may end a
/// condition without deciding it again, and its earlier result then takes no branch.
fn on_branch(
    task: &TaskDefinition,
    branches: &HashMap<String, bool>,
    last: &HashMap<String, Last>,
) -> bool {
    task.when.iter().all(|(condition, want)| {
        let state = last.get(condition).and_then(|l| l.state);
        state == Some(AttemptState::Succeeded) && branches.get(condition) == Some(want)
    })
}

/// The results of the run's condition tasks, of those whose last attempt succeeded: a condition a repair pass excluded
/// or has yet to decide again takes no branch.
async fn branches<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: Uuid,
    definition: &JobDefinition,
    last: &HashMap<String, Last>,
) -> Result<HashMap<String, bool>, StoreError> {
    if definition.tasks.iter().all(|t| t.when.is_empty()) {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT task_key, value FROM task_values \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1 AND name = $4",
    )
    .bind(run)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(RESULT)
    .fetch_all(&mut **tx)
    .await?;
    let mut branches = HashMap::new();
    for row in rows {
        let task: String = row.try_get("task_key")?;
        let succeeded = last
            .get(&task)
            .is_some_and(|l| l.state == Some(AttemptState::Succeeded));
        if let (true, Some(result)) = (succeeded, row.try_get::<Value, _>("value")?.as_bool()) {
            branches.insert(task, result);
        }
    }
    Ok(branches)
}

/// What a condition's expression reads.
struct RunScope<'a> {
    /// The run's parameters, and the job's defaults for those it does not set.
    parameters: &'a Value,
    defaults: &'a JobDefinition,
    last: &'a HashMap<String, Last>,
    values: HashMap<String, HashMap<String, Value>>,
}

impl Scope for RunScope<'_> {
    fn parameter(&self, name: &str) -> Option<&str> {
        let set = self.parameters.get(name).and_then(Value::as_str);
        set.or_else(|| self.defaults.parameters.get(name).map(String::as_str))
    }

    fn state(&self, task: &str) -> Option<&str> {
        Some(self.last.get(task)?.state?.as_str())
    }

    fn value(&self, task: &str, name: &str) -> Option<&Value> {
        self.values.get(task)?.get(name)
    }
}

/// Decides the condition task `task`; the inner error is why it has no result.
async fn decide<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: Uuid,
    definition: &JobDefinition,
    task: &TaskDefinition,
    last: &HashMap<String, Last>,
) -> Result<Result<bool, String>, StoreError> {
    let text = task.expression.as_deref().unwrap_or_default();
    let expression = match Expression::parse(text) {
        Ok(expression) => expression,
        Err(e) => return Ok(Err(e.to_string())),
    };
    let parameters: Value = sqlx::query_scalar(
        "SELECT parameters FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
    )
    .bind(run)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    let rows = sqlx::query(
        "SELECT task_key, name, value FROM task_values \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1",
    )
    .bind(run)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut values: HashMap<String, HashMap<String, Value>> = HashMap::new();
    for row in rows {
        let task: String = row.try_get("task_key")?;
        // A task that did not succeed may still hold the values of an earlier pass.
        let succeeded = last
            .get(&task)
            .is_some_and(|l| l.state == Some(AttemptState::Succeeded));
        if !succeeded {
            continue;
        }
        values
            .entry(task)
            .or_default()
            .insert(row.try_get("name")?, row.try_get("value")?);
    }
    let scope = RunScope {
        parameters: &parameters,
        defaults: definition,
        last,
        values,
    };
    Ok(expression.evaluate(&scope).map_err(|e| e.to_string()))
}

/// Writes a condition's result where `when` and later expressions read it.
async fn keep_result<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: Uuid,
    task: &str,
    result: bool,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO task_values (org_id, workspace_id, run_id, task_key, name, value, attempt) \
         VALUES ($1, $2, $3, $4, $5, $6, 1) \
         ON CONFLICT (org_id, workspace_id, run_id, task_key, name) DO UPDATE SET value = excluded.value",
    )
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(run)
    .bind(task)
    .bind(RESULT)
    .bind(Value::Bool(result))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Says why the condition's attempt `key` failed. The message holds no value of the run's data.
async fn fail_condition<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    key: &AttemptKey,
    why: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE task_attempts SET error_class = $4, error_message = $5 \
         WHERE org_id = $6 AND workspace_id = $7 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
           AND attempt = 1",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(CONDITION_FAILED)
    .bind(why)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The list of strings a task of the run stored under a value's name; `None` when it stored no such list.
pub(crate) async fn list_value<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: Uuid,
    from: &ItemsValue,
) -> Result<Option<Vec<String>>, StoreError> {
    let value: Option<Value> = sqlx::query_scalar(
        "SELECT value FROM task_values \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1 AND task_key = $4 AND name = $5",
    )
    .bind(run)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(&from.task)
    .bind(&from.value)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// The definition of a job version; `None` when the job was deleted.
pub(crate) async fn definition<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    version: Uuid,
) -> Result<Option<JobDefinition>, StoreError> {
    let stored: Option<Value> = sqlx::query_scalar(
        "SELECT definition FROM job_versions WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
    )
    .bind(version)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    stored
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| StoreError::from(sqlx::Error::Decode(e.into())))
}

/// The task's earlier attempts: those that used a retry (in this pass) and those `lost` (in the run).
async fn earlier<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    key: &AttemptKey,
) -> Result<(u32, u32), StoreError> {
    let row = sqlx::query(
        "SELECT count(*) FILTER (WHERE repair_pass = $3 AND state IN ('failed', 'timed_out'))::int AS failed, \
                count(*) FILTER (WHERE state = 'lost')::int AS lost \
         FROM task_attempts WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 \
           AND (repair_pass, attempt) < ($3, $4)",
    )
    .bind(key.run_id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((
        number(row.try_get("failed")?)?,
        number(row.try_get("lost")?)?,
    ))
}

async fn last_attempts<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: Uuid,
) -> Result<HashMap<String, Last>, StoreError> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (task_key) task_key, repair_pass, state FROM task_attempts \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1 \
         ORDER BY task_key, repair_pass DESC, attempt DESC",
    )
    .bind(run)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut last = HashMap::with_capacity(rows.len());
    for row in rows {
        let state: String = row.try_get("state")?;
        last.insert(
            row.try_get("task_key")?,
            Last {
                pass: number(row.try_get("repair_pass")?)?,
                state: AttemptState::parse(&state),
            },
        );
    }
    Ok(last)
}

/// Ends the attempts of a run to be cancelled that no copy holds.
async fn cancel_unstarted<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: &LockedRun,
    last: &mut HashMap<String, Last>,
) -> Result<(), StoreError> {
    let rows = sqlx::query(
        "UPDATE task_attempts SET state = 'cancelled', wait_reason = NULL, ended_at = now() \
         WHERE org_id = $2 AND workspace_id = $3 AND run_id = $1 AND state = 'pending' \
         RETURNING task_key, repair_pass, attempt",
    )
    .bind(run.id)
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        let key = AttemptKey {
            run_id: run.id,
            task_key: row.try_get("task_key")?,
            repair_pass: number(row.try_get("repair_pass")?)?,
            attempt: number(row.try_get("attempt")?)?,
        };
        let detail = attempt_detail(&key, AttemptState::Cancelled);
        event(tx, holder, actor, run.id, "task_attempt.state", detail).await?;
        last.insert(
            key.task_key,
            Last {
                pass: key.repair_pass,
                state: Some(AttemptState::Cancelled),
            },
        );
    }
    Ok(())
}

/// Inserts an attempt; a `pending` one is ready after `wait`, less up to a tenth so that tasks that failed together
/// do not all come back together.
async fn insert<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    run: &LockedRun,
    key: &AttemptKey,
    kind: TaskKind,
    state: AttemptState,
    wait: SignedDuration,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind, \
                                    job_version_id, not_before, ended_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
                 now() + make_interval(secs => $10 * (1 - random() / 10)), CASE WHEN $11 THEN now() END)",
    )
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .bind(run.id)
    .bind(&key.task_key)
    .bind(stored(key.repair_pass))
    .bind(stored(key.attempt))
    .bind(state.as_str())
    .bind(kind.as_str())
    .bind(run.version)
    .bind(wait.as_secs_f64())
    .bind(state.is_final())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn set_run<T: HeldTx>(
    tx: &mut T,
    holder: &Holder,
    actor: Actor,
    run: Uuid,
    state: RunState,
    reason: Option<&'static str>,
) -> Result<Option<RunEnd>, StoreError> {
    let row = sqlx::query(
        "UPDATE runs SET state = $2, wait_reason = NULL, wait_holder = NULL, \
                         ended_at = CASE WHEN $3 THEN now() END \
         WHERE org_id = $4 AND workspace_id = $5 AND id = $1 \
         RETURNING trigger_kind, extract(epoch FROM ended_at - started_at)::float8 AS ran",
    )
    .bind(run)
    .bind(state.as_str())
    .bind(state.is_final())
    .bind(holder.org_id)
    .bind(holder.workspace_id)
    .fetch_one(&mut **tx)
    .await?;
    let mut detail = json!({ "state": state.as_str() });
    if let Some(reason) = reason {
        detail["reason"] = json!(reason);
    }
    event(tx, holder, actor, run, "run.state", detail).await?;
    if !state.is_final() {
        return Ok(None);
    }
    Ok(Some(RunEnd {
        state,
        trigger: TriggerKind::parse(&row.try_get::<String, _>("trigger_kind")?),
        ran: seconds(row.try_get("ran")?),
    }))
}

pub(crate) fn attempt_detail(key: &AttemptKey, state: AttemptState) -> Value {
    json!({
        "state": state.as_str(),
        "task_key": key.task_key,
        "repair_pass": key.repair_pass,
        "attempt": key.attempt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Tasks<'a> = &'a [(&'a str, &'a [&'a str], &'a str)];

    fn job(tasks: Tasks<'_>) -> Result<JobDefinition, serde_json::Error> {
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|(key, after, run_if)| {
                json!({ "key": key, "kind": "sql", "statements": ["SELECT 1"], "after": after, "run_if": run_if })
            })
            .collect();
        serde_json::from_value(json!({ "tasks": tasks }))
    }

    #[test]
    fn a_task_off_the_branch_its_condition_took_is_excluded() -> Result<(), serde_json::Error> {
        let definition = |key: &str, want: bool| {
            json!({ "key": key, "kind": "sql", "statements": ["SELECT 1"], "after": ["gate"],
                    "when": { "gate": want } })
        };
        let job: JobDefinition = serde_json::from_value(json!({ "tasks": [
            { "key": "gate", "kind": "condition", "expression": "true", "after": [] },
            definition("yes", true),
            definition("no", false),
        ] }))?;
        let gate = Last {
            pass: 0,
            state: Some(AttemptState::Succeeded),
        };
        let mut last = HashMap::from([("gate".to_owned(), gate)]);
        let branches = HashMap::from([("gate".to_owned(), true)]);
        assert_eq!(
            due(&job, None, 0, &mut last, &branches),
            [(1, AttemptState::Pending), (2, AttemptState::Excluded)]
        );
        Ok(())
    }

    #[test]
    fn a_condition_that_did_not_succeed_takes_no_branch() -> Result<(), serde_json::Error> {
        let job: JobDefinition = serde_json::from_value(json!({ "tasks": [
            { "key": "gate", "kind": "condition", "expression": "true", "after": ["load"] },
            { "key": "yes", "kind": "sql", "statements": ["SELECT 1"], "after": ["gate"],
              "run_if": "all_done", "when": { "gate": true } },
            { "key": "load", "kind": "sql", "statements": ["SELECT 1"] },
        ] }))?;
        // The result an earlier pass left behind.
        let branches = HashMap::from([("gate".to_owned(), true)]);
        for state in [AttemptState::UpstreamFailed, AttemptState::Excluded] {
            let gate = Last {
                pass: 1,
                state: Some(state),
            };
            let mut last = HashMap::from([("gate".to_owned(), gate)]);
            let set = ["gate".to_owned(), "yes".to_owned()];
            assert_eq!(
                due(&job, Some(&set), 1, &mut last, &branches),
                [(1, AttemptState::Excluded)]
            );
        }
        Ok(())
    }

    /// The new attempts as `key state`, given the last attempts as `(key, pass, state)`.
    fn new(
        job: &JobDefinition,
        set: Option<&[&str]>,
        pass: u32,
        last: &[(&str, u32, AttemptState)],
    ) -> Vec<String> {
        let set: Option<Vec<String>> = set.map(|s| s.iter().map(|k| (*k).to_owned()).collect());
        let mut last = last
            .iter()
            .map(|(key, pass, state)| {
                let last = Last {
                    pass: *pass,
                    state: Some(*state),
                };
                ((*key).to_owned(), last)
            })
            .collect();
        due(job, set.as_deref(), pass, &mut last, &HashMap::new())
            .into_iter()
            .map(|(i, state)| format!("{} {}", job.tasks[i].key, state.as_str()))
            .collect()
    }

    #[test]
    fn a_task_waits_for_every_task_it_follows() -> Result<(), serde_json::Error> {
        use AttemptState::{Pending, Running, Succeeded};
        let job = job(&[
            ("a", &[], "all_succeeded"),
            ("b", &[], "all_succeeded"),
            ("c", &["a", "b"], "all_succeeded"),
        ])?;
        assert!(new(&job, None, 0, &[("a", 0, Succeeded), ("b", 0, Running)]).is_empty());
        // `b` has a retry that has not run.
        assert!(new(&job, None, 0, &[("a", 0, Succeeded), ("b", 0, Pending)]).is_empty());
        assert_eq!(
            new(&job, None, 0, &[("a", 0, Succeeded), ("b", 0, Succeeded)]),
            ["c pending"]
        );
        Ok(())
    }

    #[test]
    fn a_failure_goes_down_the_graph_until_a_task_that_runs_on_it() -> Result<(), serde_json::Error>
    {
        // Listed children first: the order of the list does not matter.
        let job = job(&[
            ("last", &["clean"], "all_succeeded"),
            ("clean", &["b"], "all_done"),
            ("alert", &["b"], "any_failed"),
            ("b", &["a"], "all_succeeded"),
            ("a", &[], "all_succeeded"),
        ])?;
        assert_eq!(
            new(&job, None, 0, &[("a", 0, AttemptState::Failed)]),
            ["b upstream_failed", "clean pending", "alert pending"]
        );
        assert_eq!(
            new(
                &job,
                None,
                0,
                &[
                    ("a", 0, AttemptState::Succeeded),
                    ("b", 0, AttemptState::Succeeded)
                ]
            ),
            ["clean pending", "alert excluded"]
        );
        Ok(())
    }

    #[test]
    fn a_for_each_starts_items_in_order_and_ends_after_the_last() {
        use AttemptState::{Failed, Pending, Succeeded};
        let at = |states: &[AttemptState]| -> HashMap<String, Last> {
            let items = states.iter().enumerate();
            items
                .map(|(n, s)| {
                    let last = Last {
                        pass: 0,
                        state: Some(*s),
                    };
                    (item_key("each", n), last)
                })
                .collect()
        };
        let next = |states: &[AttemptState], len| step("each", len, 2, 0, &at(states));
        let go = |start| Step { start, end: None };
        let end = |len, state| Step {
            start: len..len,
            end: Some(state),
        };
        assert_eq!(next(&[], 3), go(0..2));
        assert_eq!(next(&[Pending, Pending], 3), go(2..2));
        assert_eq!(next(&[Failed, Pending], 3), go(2..3));
        assert_eq!(
            next(&[Succeeded, Succeeded, Succeeded], 3),
            end(3, Succeeded)
        );
        assert_eq!(next(&[Failed, Succeeded, Succeeded], 3), end(3, Failed));
        assert_eq!(next(&[], 0), end(0, Succeeded));
        // An earlier pass's items do not count in the next.
        assert_eq!(step("each", 1, 2, 1, &at(&[Succeeded])), go(0..1));
    }

    #[test]
    fn an_excluded_task_excludes_those_that_need_it() {
        use AttemptState::{Excluded, Failed, Pending, Succeeded, UpstreamFailed};
        let all = RunIf::AllSucceeded;
        assert_eq!(first_state(all, &[Succeeded, Excluded]), Excluded);
        assert_eq!(first_state(all, &[Failed, Excluded]), UpstreamFailed);
        assert_eq!(first_state(RunIf::AllDone, &[Excluded]), Pending);
        assert_eq!(first_state(RunIf::AnyFailed, &[UpstreamFailed]), Pending);
    }

    #[test]
    fn a_repair_pass_reads_its_own_attempts_and_earlier_ones_only_outside_its_set()
    -> Result<(), serde_json::Error> {
        use AttemptState::{Failed, Pending, Succeeded, UpstreamFailed};
        let job = job(&[
            ("a", &[], "all_succeeded"),
            ("b", &["a"], "all_succeeded"),
            ("c", &["b"], "all_succeeded"),
            ("d", &["c", "a"], "all_succeeded"),
        ])?;
        let set: Option<&[&str]> = Some(&["b", "c", "d"]);
        let first = [
            ("a", 0, Succeeded),
            ("b", 0, Failed),
            ("c", 0, UpstreamFailed),
            ("d", 0, UpstreamFailed),
        ];
        assert_eq!(new(&job, set, 1, &first), ["b pending"]);
        let mut second = first;
        second[1] = ("b", 1, Pending);
        assert!(
            new(&job, set, 1, &second).is_empty(),
            "`d` does not read `c` of pass 0"
        );
        second[1] = ("b", 1, Succeeded);
        assert_eq!(new(&job, set, 1, &second), ["c pending"]);
        Ok(())
    }
}
