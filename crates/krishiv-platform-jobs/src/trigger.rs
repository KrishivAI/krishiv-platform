// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Trigger loop's pass: every due cron trigger of every organization
//! fires once, each fire in its own transaction. The same pass then reads the event triggers (`crate::feed`).
//!
//! [`pass`] finds the due triggers as the cross-organization role with no holder set, then [`fire`] takes one at a
//! time under its holder's settings: it locks the trigger with the whole predicate repeated (`SKIP LOCKED`, so zero
//! rows means "taken, or no longer due"), applies the overlap policy, inserts the run with its root attempts, moves
//! `next_fire_at`, and writes the timeline rows, the outbox events and the audit record of a run it starts, all in that
//! one transaction. A fire that fails leaves every other due trigger to fire.
//!
//! **Missed fires.** Of the fires due since `next_fire_at`, only the latest inside [`CATCHUP`] runs; each earlier one
//! is a `skipped` run with reason `missed_window`, at most [`MAX_MISSED_ROWS`] rows, and the rest are one
//! `run.missed_fires` event with their number. While the install is held after a restore no trigger fires, and every
//! fire due up to the release counts as missed.
//!
//! **Overlap.** One fire of a job at a time: the job's first trigger row is its fire lock, so two triggers of one
//! job due together do not both see "no active run". A run that must wait for the active one is inserted `queued`
//! with `overlap_outcome = 'queued'`; Dispatch holds it back.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::volumes::{NoVolumes, VolumeReader};
use krishiv_platform_store::records::audit::{Party, PrincipalKind};
use krishiv_platform_store::restore;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{PersonId, PlatformId, ServicePrincipalId};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::cron::Schedule;
use crate::definition::{JobDefinition, TriggerDefinition};
use crate::feed;
use crate::metrics::RunEnd;
use crate::model::{AttemptState, OverlapPolicy, RunState, TriggerKind};
use crate::outcome;
use crate::record;
use crate::runs::{ADMISSION, MAX_ACTIVE_RUNS};
use crate::scheduler::{self, ACTIVE, Actor, Holder, insert_root_attempts};

/// How late a missed fire still runs.
pub const CATCHUP: SignedDuration = SignedDuration::from_hours(1);
/// `runs.skip_reason` of the files whose events were removed before the trigger read them.
pub(crate) const EVENTS_REMOVED: &str = "events_removed";
/// Most `skipped` runs one fire writes for missed fires.
pub const MAX_MISSED_ROWS: usize = 100;
/// Most missed fires counted: a schedule of every second after a long stop is not walked to its end.
pub const MAX_MISSED_COUNTED: usize = 10_000;
/// Most runs of a job waiting under the overlap policy `queue`; a fire past it is skipped.
pub const MAX_QUEUED: i64 = 10;
/// Due triggers read at a time; a pass reads on until none is left.
const PAGE: i64 = 200;

/// `runs.skip_reason` of a fire missed while no copy ran.
pub const MISSED_WINDOW: &str = "missed_window";
/// `runs.skip_reason` of a fire the overlap policy did not let start.
pub const OVERLAP: &str = "overlap";
/// `runs.skip_reason` of a file fire whose run-as principal may not read the watched volume.
pub const VOLUME_NOT_READABLE: &str = "volume_not_readable";

/// One trigger with its holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerKey {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The job.
    pub job_id: Uuid,
    /// The trigger.
    pub trigger_id: Uuid,
}

impl TriggerKey {
    pub(crate) fn holder(&self) -> Holder {
        Holder {
            org_id: self.org_id,
            workspace_id: self.workspace_id,
        }
    }
}

/// What one fire wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fired {
    /// The run of the latest fire, with its state (`queued`, or `skipped` by the overlap policy); `None` when every
    /// due fire was older than [`CATCHUP`]. Of an event trigger also the queued run its events joined.
    pub run: Option<(Uuid, RunState)>,
    /// `skipped` runs written for missed fires.
    pub missed: usize,
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The fires, in the order they were due.
    pub fired: Vec<(TriggerKey, Fired)>,
    /// The triggers whose fire failed; they stay due and the next pass tries them again.
    pub failed: Vec<(TriggerKey, StoreError)>,
}

/// The due fires of one trigger, sorted out.
#[derive(Debug, PartialEq, Eq)]
struct Due {
    /// The fire that runs.
    latest: Option<Timestamp>,
    /// The earlier ones, oldest first, at most [`MAX_MISSED_ROWS`].
    missed: Vec<Timestamp>,
    /// How many more were missed (counted up to [`MAX_MISSED_COUNTED`]).
    more: usize,
    /// Whether the count stopped at its bound.
    at_least: bool,
    /// The next fire after now.
    next: Option<Timestamp>,
}

impl Due {
    fn new(
        schedule: &Schedule,
        first: Timestamp,
        now: Timestamp,
        released: Option<Timestamp>,
    ) -> Self {
        let after = |at: Timestamp| schedule.next_after(at).map(|f| f.at);
        // An hour holds at most 3,600 fires, so this walk is short whatever the stop was.
        let mut cutoff = now.checked_sub(CATCHUP).unwrap_or(first);
        // Nothing runs for a time at or before the end of a restore's hold.
        if let Some(released) = released {
            cutoff = cutoff.max(released + SignedDuration::from_micros(1));
        }
        let mut at = if first >= cutoff {
            Some(first)
        } else {
            // `next_after` drops the fraction of a second, so it can answer a fire just before the cutoff.
            let mut at = after(cutoff - SignedDuration::from_secs(1));
            while let Some(early) = at.filter(|at| *at < cutoff) {
                at = after(early);
            }
            at
        };
        let mut latest = None;
        while let Some(fire) = at.filter(|at| *at <= now) {
            latest = Some(fire);
            at = after(fire);
        }
        let (mut missed, mut more, mut at_least) = (Vec::new(), 0, false);
        let mut at = Some(first);
        while let Some(fire) = at.filter(|at| *at <= now && Some(*at) != latest) {
            if missed.len() < MAX_MISSED_ROWS {
                missed.push(fire);
            } else if missed.len() + more < MAX_MISSED_COUNTED {
                more += 1;
            } else {
                at_least = true;
                break;
            }
            at = after(fire);
        }
        Self {
            latest,
            missed,
            more,
            at_least,
            next: after(now),
        }
    }
}

/// Fires every cron trigger due at `now` and every event trigger with an event to read. `now` is the database's
/// time, never this copy's own clock: a
/// copy whose clock is ahead would fire early.
///
/// # Errors
/// The database refused the search. A fire's own error is in [`Pass::failed`].
pub async fn pass(store: &Store, metrics: &Metrics, now: Timestamp) -> Result<Pass, StoreError> {
    pass_with(store, metrics, &NoVolumes, now).await
}

/// [`pass`] with the answer to who may read a volume, which a `file_arrived` trigger's fire asks for.
///
/// # Errors
/// As [`pass`].
pub async fn pass_with(
    store: &Store,
    metrics: &Metrics,
    volumes: &dyn VolumeReader,
    now: Timestamp,
) -> Result<Pass, StoreError> {
    let mut done = Pass::default();
    let mut tx = store.cross_organization().await?;
    let held = restore::held(&mut tx).await?;
    tx.rollback().await?;
    if held {
        return Ok(done);
    }
    let mut after = None;
    // By key, not by offset: a trigger that fails again and again does not hold back the ones behind it.
    while let Some((page, last)) = due(store, now, after).await? {
        for key in page {
            match fire(store, metrics, &key, now).await {
                Ok(Some(fired)) => done.fired.push((key, fired)),
                Ok(None) => {}
                Err(error) => done.failed.push((key, error)),
            }
        }
        after = Some(last);
    }
    let mut after = Uuid::nil();
    loop {
        let page = feed::due(store, after).await?;
        let Some(last) = page.last() else {
            return Ok(done);
        };
        after = last.trigger_id;
        for key in page {
            match feed::fire(store, metrics, volumes, &key).await {
                Ok(Some(fired)) => done.fired.push((key, fired)),
                Ok(None) => {}
                Err(error) => done.failed.push((key, error)),
            }
        }
    }
}

/// A place in the due triggers' order: the fire time (micros) and the trigger.
type Cursor = (i64, Uuid);

/// One page of the triggers due at `now` in every organization, and where it ended; `None` past the last.
async fn due(
    store: &Store,
    now: Timestamp,
    after: Option<Cursor>,
) -> Result<Option<(Vec<TriggerKey>, Cursor)>, StoreError> {
    let (at, id) = after.unwrap_or((i64::MIN / 2_000_000, Uuid::nil()));
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query(
        "SELECT org_id, workspace_id, job_id, id, (extract(epoch FROM next_fire_at) * 1000000)::bigint AS at_us \
         FROM job_triggers \
         WHERE enabled AND kind = 'cron' AND next_fire_at <= to_timestamp($1::bigint / 1000000.0) \
           AND ((extract(epoch FROM next_fire_at) * 1000000)::bigint, id) > ($2, $3) \
         ORDER BY next_fire_at, id LIMIT $4",
    )
    .bind(now.as_microsecond())
    .bind(at)
    .bind(id)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut last = None;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        let key = TriggerKey {
            org_id: row.try_get("org_id")?,
            workspace_id: row.try_get("workspace_id")?,
            job_id: row.try_get("job_id")?,
            trigger_id: row.try_get("id")?,
        };
        last = Some((row.try_get("at_us")?, key.trigger_id));
        keys.push(key);
    }
    Ok(last.map(|last| (keys, last)))
}

/// Takes the job's fire lock, its first trigger row; `false` when another copy has it. The caller then locks the trigger
/// itself. Neither waits, so two copies cannot wait for each other.
pub(crate) async fn lock_job(tx: &mut CrossOrgTx, key: &TriggerKey) -> Result<bool, StoreError> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM job_triggers \
         WHERE org_id = $2 AND workspace_id = $3 \
           AND id = (SELECT id FROM job_triggers WHERE org_id = $2 AND workspace_id = $3 AND job_id = $1 \
                     ORDER BY id LIMIT 1) \
         FOR UPDATE SKIP LOCKED",
    )
    .bind(key.job_id)
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(locked.is_some())
}

/// Fires one cron trigger if it is due at `now` and no other copy has it; `None` when it is not ours to fire.
///
/// # Errors
/// The database, or a stored trigger, schedule or definition this release cannot read (nothing is written).
pub async fn fire(
    store: &Store,
    metrics: &Metrics,
    key: &TriggerKey,
    now: Timestamp,
) -> Result<Option<Fired>, StoreError> {
    let mut tx = key.holder().begin(store).await?;
    if !lock_job(&mut tx, key).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    let Some(row) = sqlx::query(
        "SELECT spec, (extract(epoch FROM next_fire_at) * 1000000)::bigint AS at_us FROM job_triggers \
         WHERE org_id = $3 AND workspace_id = $4 AND id = $1 AND enabled AND kind = 'cron' AND next_fire_at <= to_timestamp($2::bigint / 1000000.0) \
         FOR UPDATE SKIP LOCKED",
    )
    .bind(key.trigger_id)
    .bind(now.as_microsecond())
    .bind(key.org_id)
    .bind(key.workspace_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.rollback().await?;
        return Ok(None);
    };
    let unreadable = |what: &str| {
        StoreError::Refused(format!(
            "jobs: trigger {}: its {what} does not read",
            key.trigger_id
        ))
    };
    let TriggerDefinition::Cron {
        expression,
        time_zone,
        overlap,
    } = serde_json::from_value(row.try_get::<Value, _>("spec")?).map_err(|_| unreadable("spec"))?
    else {
        return Err(unreadable("spec"));
    };
    let schedule = Schedule::parse(&expression, &time_zone).map_err(|_| unreadable("schedule"))?;
    let first = Timestamp::from_microsecond(row.try_get("at_us")?)
        .map_err(|_| unreadable("next fire time"))?;
    let released = restore::last_release(&mut tx).await?;
    let due = Due::new(&schedule, first, now, released);

    // The job's admission lock, so a fire and a manual run count and order their runs one after the other. Not
    // waited for: a busy job's fire is made by a later pass (`replace` alone may still wait, for the run rows it
    // stops). An advisory lock, because this role may not lock the job's row.
    let admitted: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT pg_try_advisory_xact_lock({ADMISSION})"
    )))
    .bind(key.job_id)
    .fetch_one(&mut *tx)
    .await?;
    if !admitted {
        tx.rollback().await?;
        return Ok(None);
    }
    let job = JobOf::read(&mut tx, key)
        .await?
        .ok_or_else(|| unreadable("job's definition"))?;
    let mut run_ends = Vec::new();
    for at in &due.missed {
        let missed = NewRun {
            kind: TriggerKind::Cron,
            at: Some(*at),
            trigger_ref: None,
            skip: Some(MISSED_WINDOW),
            overlap_outcome: None,
        };
        if job.insert(&mut tx, key, &missed).await?.is_some() {
            run_ends.push(skipped(TriggerKind::Cron));
        }
    }
    // A fire that has its run already changes no other run.
    let latest = match due.latest {
        Some(at) => {
            let made: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE org_id = $3 AND workspace_id = $4 AND trigger_id = $1 \
                               AND fire_time = to_timestamp($2::bigint))",
            )
            .bind(key.trigger_id)
            .bind(at.as_second())
            .bind(key.org_id)
            .bind(key.workspace_id)
            .fetch_one(&mut *tx)
            .await?;
            (!made).then_some(at)
        }
        None => None,
    };
    let run = match latest {
        Some(at) => {
            let (skip, overlap_outcome) = job.overlap(&mut tx, key, overlap, &mut run_ends).await?;
            let new = NewRun {
                kind: TriggerKind::Cron,
                at: Some(at),
                trigger_ref: None,
                skip,
                overlap_outcome,
            };
            let state = new.state();
            let id = job.insert(&mut tx, key, &new).await?;
            if id.is_some() && state == RunState::Skipped {
                run_ends.push(skipped(TriggerKind::Cron));
            }
            id.map(|id| (id, state))
        }
        None => None,
    };
    if due.more > 0 {
        job.more_missed(&mut tx, key, &due).await?;
    }
    sqlx::query(
        "UPDATE job_triggers SET next_fire_at = to_timestamp($2::bigint) \
                 WHERE org_id = $3 AND workspace_id = $4 AND id = $1",
    )
    .bind(key.trigger_id)
    .bind(due.next.map(Timestamp::as_second))
    .bind(key.org_id)
    .bind(key.workspace_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for end in run_ends {
        end.count(metrics);
    }
    Ok(Some(Fired {
        run,
        missed: due.missed.len(),
    }))
}

/// The end of a run inserted as `skipped`.
pub(crate) const fn skipped(kind: TriggerKind) -> RunEnd {
    RunEnd {
        state: RunState::Skipped,
        trigger: Some(kind),
        ran: None,
    }
}

/// A run to insert.
pub(crate) struct NewRun {
    pub(crate) kind: TriggerKind,
    /// The fire time; an event's run has none.
    pub(crate) at: Option<Timestamp>,
    /// The events that started it.
    pub(crate) trigger_ref: Option<Value>,
    pub(crate) skip: Option<&'static str>,
    pub(crate) overlap_outcome: Option<&'static str>,
}

impl NewRun {
    /// The state it is inserted in.
    pub(crate) const fn state(&self) -> RunState {
        if self.skip.is_some() {
            RunState::Skipped
        } else {
            RunState::Queued
        }
    }
}

/// `trigger_ref` as a timeline and a list show it: the number of files, not their paths, which only who may read
/// the volume sees.
pub(crate) fn without_paths(trigger_ref: &Value) -> Value {
    let mut shown = trigger_ref.clone();
    if let Some(fields) = shown.as_object_mut() {
        fields.remove("volume");
        if let Some(files) = fields.remove("files") {
            let named = files.as_array().map_or(0, Vec::len) as u64;
            let more = fields.get("more").and_then(Value::as_u64).unwrap_or(0);
            fields.insert("file_count".to_owned(), json!(named + more));
        }
    }
    shown
}

/// What a fire needs of its job.
pub(crate) struct JobOf {
    name: String,
    version_id: Uuid,
    pub(crate) run_as: Uuid,
    /// The run-as principal's kind and name; `None` when it has no row.
    run_as_kind: Option<String>,
    run_as_name: Option<String>,
    definition: JobDefinition,
}

impl JobOf {
    /// The job with its current version; `None` when the version is missing or this release cannot read it.
    pub(crate) async fn read(
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
    ) -> Result<Option<Self>, StoreError> {
        let row = sqlx::query(
            "SELECT j.name, j.run_as_principal, v.id, v.definition, p.kind AS run_as_kind, p.name AS run_as_name \
             FROM jobs j \
             JOIN job_versions v ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id \
                                AND v.id = j.current_version_id \
             LEFT JOIN principals p ON p.org_id = j.org_id AND p.id = j.run_as_principal \
             WHERE j.org_id = $2 AND j.workspace_id = $3 AND j.id = $1",
        )
        .bind(key.job_id)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let Ok(definition) = serde_json::from_value(row.try_get("definition")?) else {
            return Ok(None);
        };
        Ok(Some(Self {
            name: row.try_get("name")?,
            version_id: row.try_get("id")?,
            run_as: row.try_get("run_as_principal")?,
            run_as_kind: row.try_get("run_as_kind")?,
            run_as_name: row.try_get("run_as_name")?,
            definition,
        }))
    }

    /// The kind of the run-as principal, and the id a record names it by.
    fn run_as_party(&self) -> (PrincipalKind, String) {
        let service = || ServicePrincipalId::from_uuid(self.run_as).to_string();
        match self.run_as_kind.as_deref() {
            Some("service") => (PrincipalKind::Service, service()),
            Some("agent") => (PrincipalKind::Agent, service()),
            _ => (
                PrincipalKind::Person,
                PersonId::from_uuid(self.run_as).to_string(),
            ),
        }
    }

    /// Inserts the run of one fire: `queued` with its root attempts, or `skipped`. `None` when this fire has its run
    /// already (the unique key on trigger and fire time).
    pub(crate) async fn insert(
        &self,
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
        new: &NewRun,
    ) -> Result<Option<Uuid>, StoreError> {
        let state = new.state();
        let parameters = json!(self.definition.parameters);
        let id: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                               trigger_id, fire_time, run_as_principal, parameters, overlap_outcome, skip_reason, \
                               trigger_ref, ended_at, queued_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, to_timestamp($10::bigint), $11, $12, $13, $14, $15, \
                     CASE WHEN $14::text IS NOT NULL THEN now() END, clock_timestamp()) \
             ON CONFLICT (org_id, workspace_id, trigger_id, fire_time) DO NOTHING RETURNING id",
        )
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(Uuid::now_v7())
        .bind(key.job_id)
        .bind(&self.name)
        .bind(self.version_id)
        .bind(state.as_str())
        .bind(new.kind.as_str())
        .bind(key.trigger_id)
        .bind(new.at.map(Timestamp::as_second))
        .bind(self.run_as)
        .bind(parameters)
        .bind(new.overlap_outcome)
        .bind(new.skip)
        .bind(new.trigger_ref.as_ref())
        .fetch_optional(&mut **tx)
        .await?;
        let Some(id) = id else { return Ok(None) };
        let mut detail = json!({ "state": state.as_str(), "trigger_kind": new.kind.as_str() });
        if let Some(events) = &new.trigger_ref {
            detail["trigger_ref"] = without_paths(events);
        }
        if let Some(reason) = new.skip {
            detail["skip_reason"] = json!(reason);
        } else {
            insert_root_attempts(
                tx,
                key.org_id,
                key.workspace_id,
                id,
                self.version_id,
                &self.definition,
            )
            .await?;
            let (kind, run_as) = self.run_as_party();
            let run_as = Party {
                id: &run_as,
                name: self.run_as_name.as_deref(),
                kind,
            };
            record::fired(tx, key, &self.name, run_as, id, new.kind).await?;
        }
        event(tx, key, id, "run.state", detail).await?;
        Ok(Some(id))
    }

    /// What the overlap policy makes of a fire now: `(skip_reason, overlap_outcome)` of its run. `replace` ends the
    /// job's waiting runs and asks the running ones to stop.
    pub(crate) async fn overlap(
        &self,
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
        policy: OverlapPolicy,
        run_ends: &mut Vec<RunEnd>,
    ) -> Result<(Option<&'static str>, Option<&'static str>), StoreError> {
        let counts = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) AS active, count(*) FILTER (WHERE state IN ('queued', 'waiting') AND overlap_outcome = 'queued') AS waiting \
             FROM runs WHERE org_id = $2 AND workspace_id = $3 AND job_id = $1 AND state IN {ACTIVE} \
               AND trigger_kind <> 'backfill'"
        )))
        .bind(key.job_id)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .fetch_one(&mut **tx)
        .await?;
        let (active, waiting): (i64, i64) = (counts.try_get("active")?, counts.try_get("waiting")?);
        if active == 0 {
            return Ok((None, None));
        }
        Ok(match policy {
            OverlapPolicy::Skip => (Some(OVERLAP), Some("skipped")),
            OverlapPolicy::Queue if waiting >= MAX_QUEUED || active >= MAX_ACTIVE_RUNS => {
                (Some(OVERLAP), Some("skipped"))
            }
            OverlapPolicy::Queue => (None, Some("queued")),
            OverlapPolicy::Replace => {
                let stopping = Self::replace(tx, key, run_ends).await?;
                // A cancelled run stays active until its attempt stops, so the job may still be full.
                let full = stopping
                    && sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                        "SELECT count(*) FROM runs WHERE org_id = $2 AND workspace_id = $3 AND job_id = $1 \
                         AND state IN {ACTIVE} AND trigger_kind <> 'backfill'"
                    )))
                    .bind(key.job_id)
                    .bind(key.org_id)
                    .bind(key.workspace_id)
                    .fetch_one(&mut **tx)
                    .await?
                        >= MAX_ACTIVE_RUNS;
                if full {
                    (Some(OVERLAP), Some("skipped"))
                } else {
                    (None, stopping.then_some("queued"))
                }
            }
        })
    }

    /// Replaces the job's active runs: a `queued` or `waiting` run ends `cancelled` with its attempts; a running one
    /// is cancelled as a request would cancel it, so it ends now unless an attempt of it is running. Answers whether
    /// one is still active.
    /// Replaces the job's active runs: a `queued` or `waiting` run ends `cancelled` with
    /// its attempts, a running one gets the cancel mark its Executor reads. Answers whether one is still running.
    async fn replace(
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
        run_ends: &mut Vec<RunEnd>,
    ) -> Result<bool, StoreError> {
        // The lock order: runs by id, then their attempts. The state is read again under the lock.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, state, trigger_kind FROM runs WHERE org_id = $2 AND workspace_id = $3 AND job_id = $1 AND state IN {ACTIVE} \
             AND trigger_kind <> 'backfill' ORDER BY id FOR UPDATE"
        )))
        .bind(key.job_id)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .fetch_all(&mut **tx)
        .await?;
        let mut stopping = false;
        for row in rows {
            let run: Uuid = row.try_get("id")?;
            let state: String = row.try_get("state")?;
            if matches!(
                RunState::parse(&state),
                Some(RunState::Queued | RunState::Waiting)
            ) {
                sqlx::query(
                    "UPDATE runs SET state = $2, overlap_outcome = 'replaced', ended_at = now(), \
                                     wait_reason = NULL, wait_holder = NULL \
                     WHERE org_id = $3 AND workspace_id = $4 AND id = $1",
                )
                .bind(run)
                .bind(RunState::Cancelled.as_str())
                .bind(key.org_id)
                .bind(key.workspace_id)
                .execute(&mut **tx)
                .await?;
                let attempts = sqlx::query(
                    "UPDATE task_attempts SET state = $2, wait_reason = NULL, ended_at = now() \
                     WHERE org_id = $3 AND workspace_id = $4 AND run_id = $1 AND state IN ('pending', 'waiting') \
                     RETURNING task_key, repair_pass, attempt",
                )
                .bind(run)
                .bind(AttemptState::Cancelled.as_str())
                .bind(key.org_id)
                .bind(key.workspace_id)
                .fetch_all(&mut **tx)
                .await?;
                for a in attempts {
                    let detail = json!({
                        "state": AttemptState::Cancelled.as_str(),
                        "task_key": a.try_get::<String, _>("task_key")?,
                        "repair_pass": a.try_get::<i32, _>("repair_pass")?,
                        "attempt": a.try_get::<i32, _>("attempt")?,
                    });
                    event(tx, key, run, "task_attempt.state", detail).await?;
                }
                let detail =
                    json!({ "state": RunState::Cancelled.as_str(), "overlap_outcome": "replaced" });
                event(tx, key, run, "run.state", detail).await?;
                record::replaced(tx, key, run).await?;
                run_ends.push(RunEnd {
                    state: RunState::Cancelled,
                    trigger: TriggerKind::parse(&row.try_get::<String, _>("trigger_kind")?),
                    ran: None,
                });
            } else {
                sqlx::query(
                    "UPDATE runs SET overlap_outcome = 'replaced' \
                     WHERE org_id = $2 AND workspace_id = $3 AND id = $1 AND cancel_requested_at IS NULL",
                )
                .bind(run)
                .bind(key.org_id)
                .bind(key.workspace_id)
                .execute(&mut **tx)
                .await?;
                let (_, end) =
                    outcome::cancel(tx, &key.holder(), Actor::Loop("jobs.trigger"), run).await?;
                run_ends.extend(end);
                record::replaced(tx, key, run).await?;
                let active: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT state IN {ACTIVE} FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1"
                )))
                .bind(run)
                .bind(key.org_id)
                .bind(key.workspace_id)
                .fetch_one(&mut **tx)
                .await?;
                stopping |= active;
            }
        }
        Ok(stopping)
    }

    /// The missed fires past the row bound, as one event on the trigger's newest run: the one that fired, or the
    /// last skipped one when none did.
    async fn more_missed(
        &self,
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
        due: &Due,
    ) -> Result<(), StoreError> {
        let newest: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM runs WHERE org_id = $2 AND workspace_id = $3 AND trigger_id = $1 \
             ORDER BY fire_time DESC LIMIT 1",
        )
        .bind(key.trigger_id)
        .bind(key.org_id)
        .bind(key.workspace_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(run) = newest else { return Ok(()) };
        let detail = json!({ "missed": due.more, "at_least": due.at_least });
        event(tx, key, run, "run.missed_fires", detail).await
    }
}

/// A timeline row and outbox event of this loop (see [`scheduler::event`]).
pub(crate) async fn event(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    run: Uuid,
    kind: &'static str,
    detail: Value,
) -> Result<(), StoreError> {
    scheduler::event(
        tx,
        &key.holder(),
        Actor::Loop("jobs.trigger"),
        run,
        kind,
        detail,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Result<Timestamp, jiff::Error> {
        text.parse()
    }

    #[test]
    fn one_due_fire_runs_and_nothing_is_missed() -> Result<(), Box<dyn std::error::Error>> {
        let hourly = Schedule::parse("0 * * * *", "UTC")?;
        let due = Due::new(
            &hourly,
            at("2026-12-01T02:00:00Z")?,
            at("2026-12-01T02:00:00.4Z")?,
            None,
        );
        assert_eq!(
            due,
            Due {
                latest: Some(at("2026-12-01T02:00:00Z")?),
                missed: vec![],
                more: 0,
                at_least: false,
                next: Some(at("2026-12-01T03:00:00Z")?),
            }
        );
        Ok(())
    }

    #[test]
    fn the_latest_fire_in_the_window_runs_and_earlier_ones_are_missed()
    -> Result<(), Box<dyn std::error::Error>> {
        let half_hourly = Schedule::parse("*/30 * * * *", "UTC")?;
        let due = Due::new(
            &half_hourly,
            at("2026-12-01T00:00:00Z")?,
            at("2026-12-01T01:40:00Z")?,
            None,
        );
        assert_eq!(due.latest, Some(at("2026-12-01T01:30:00Z")?));
        assert_eq!(
            due.missed,
            [
                at("2026-12-01T00:00:00Z")?,
                at("2026-12-01T00:30:00Z")?,
                at("2026-12-01T01:00:00Z")?
            ]
        );
        Ok(())
    }

    #[test]
    fn a_fire_exactly_an_hour_late_runs_and_one_second_more_does_not()
    -> Result<(), Box<dyn std::error::Error>> {
        let daily = Schedule::parse("0 2 * * *", "UTC")?;
        let first = at("2026-12-01T02:00:00Z")?;
        let due = Due::new(&daily, first, at("2026-12-01T03:00:00Z")?, None);
        assert_eq!((due.latest, due.missed.len()), (Some(first), 0));
        let due = Due::new(&daily, first, at("2026-12-01T03:00:01Z")?, None);
        assert_eq!((due.latest, due.missed), (None, vec![first]));
        assert_eq!(due.next, Some(at("2026-12-02T02:00:00Z")?));
        Ok(())
    }

    #[test]
    fn a_fire_in_the_second_before_the_window_does_not_hide_the_later_ones()
    -> Result<(), Box<dyn std::error::Error>> {
        let hourly = Schedule::parse("0 * * * *", "UTC")?;
        let first = at("2026-12-01T01:00:00Z")?;
        let due = Due::new(&hourly, first, at("2026-12-01T05:00:00.4Z")?, None);
        assert_eq!(due.latest, Some(at("2026-12-01T05:00:00Z")?));
        assert_eq!(due.missed.len(), 4);
        Ok(())
    }

    #[test]
    fn a_long_stop_is_counted_up_to_its_bound() -> Result<(), Box<dyn std::error::Error>> {
        let minutely = Schedule::parse("* * * * *", "UTC")?;
        let first = at("2026-12-01T00:00:00Z")?;
        let due = Due::new(&minutely, first, at("2026-12-01T05:00:00Z")?, None);
        assert_eq!(due.latest, Some(at("2026-12-01T05:00:00Z")?));
        assert_eq!(
            (due.missed.len(), due.more, due.at_least),
            (MAX_MISSED_ROWS, 200, false)
        );
        let secondly = Schedule::parse("* * * * * *", "UTC")?;
        let due = Due::new(&secondly, first, at("2026-12-20T00:00:00Z")?, None);
        assert_eq!(due.latest, Some(at("2026-12-20T00:00:00Z")?));
        assert_eq!(
            (due.missed.len() + due.more, due.at_least),
            (MAX_MISSED_COUNTED, true)
        );
        Ok(())
    }
}
