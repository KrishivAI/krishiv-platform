// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Trigger loop's event triggers: a run of a job ends and a `job_finished` trigger that follows the job starts a
//! run of its own, or a file is written under a folder a `file_arrived` trigger watches.
//!
//! The events are the outbox's `run.state` rows, read in the relay's order. A trigger's `feed_position` moves in the
//! transaction that starts its run, so an event starts a run once, with any number of copies, and an event written
//! while no copy ran is read by the next pass.
//!
//! **Joining.** Events read together start one run. Events that arrive while a run of the trigger has not started join
//! it: its `trigger_ref` and its timeline name them. While a run of the job is running, the new one waits for it (the
//! overlap policy `queue`), so an event is not lost to a busy job.
//!
//! **Files.** A trigger starts at most one run in its `min_interval_seconds`; files that arrive sooner wait in the
//! outbox. The right to read the volume is asked at every fire: without it the run is `skipped` and names no file.
//! Files whose event was removed unread, after a stop of a day, leave no run.
//!
//! **How far back.** [`FeedHold`] keeps the events a trigger has still to read, up to the outbox's
//! [`KEEP_AT_MOST`](krishiv_platform_store::outbox::KEEP_AT_MOST). Events older than that, after a stop as long, start
//! nothing: one `skipped` run with the reason `missed_window` names the runs whose end was missed. They are found by the
//! runs, not by the positions: those are the install's, so the removal also passes the place of a trigger that had
//! nothing to read. "Missed" counts from the trigger's last fire, so one case leaves no trace: an event written before a fire
//! that did not read it (not stamped yet, or past the batch), removed unread because every copy stopped right after.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::volumes::VolumeReader;
use krishiv_platform_store::outbox::Hold;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{PlatformId, RunId, VolumeId};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::metrics::seconds;
use crate::model::{OverlapPolicy, RunState, TriggerKind};
use crate::runs::ADMISSION;
use crate::trigger::{
    Fired, JobOf, MISSED_WINDOW, NewRun, TriggerKey, VOLUME_NOT_READABLE, event, lock_job, skipped,
};

/// Most events one fire reads. The rest is read by the next pass.
const BATCH: i64 = 1_000;
/// How far (in positions, which the install shares) a trigger may fall behind its workspace's newest event while
/// none is for it. Past that its position moves with no run, so a search never reads a long stretch again.
const LAG: i64 = 1_000;
/// Most runs a `trigger_ref` names; the rest is a number.
const MAX_NAMED: usize = 100;
/// Triggers read at a time.
const PAGE: i64 = 200;

/// The events (`o`, with their run `r`) that trigger `t` starts a run for, read or not.
const FOR_TRIGGER: &str = "FROM outbox o LEFT JOIN runs r ON r.org_id = o.org_id \
                                 AND r.workspace_id = o.workspace_id AND r.id = o.subject_id \
     WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id \
       AND ((t.kind = 'job_finished' AND o.type = 'run.state' AND r.job_id = t.upstream_job_id \
             AND t.spec->'states' ? (o.data->>'state')) \
         OR (t.kind = 'file_arrived' AND o.type = 'file.written' AND o.data->>'volume_id' = t.volume_ref))";

/// The outbox event of a file that is now at its path, with `volume_id` (`vol_…`) and `path` (inside the volume) in
/// its data. The module that holds the volumes writes it when the copy at the path is recorded.
pub const FILE_WRITTEN: &str = "file.written";

/// One page of the event triggers after `after` with something to read, or whose place the outbox's removal has
/// passed, in every organization.
pub(crate) async fn due(store: &Store, after: Uuid) -> Result<Vec<TriggerKey>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT t.org_id, t.workspace_id, t.job_id, t.id FROM job_triggers t \
         WHERE t.enabled AND t.kind IN ('job_finished', 'file_arrived') AND t.feed_position IS NOT NULL AND t.id > $1 \
           AND (t.feed_position < (SELECT removed_through FROM outbox_floor) \
                OR EXISTS (SELECT 1 {FOR_TRIGGER} AND o.position > t.feed_position) \
                OR t.feed_position + $2 < (SELECT max(o.position) FROM outbox o \
                                           WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id)) \
         ORDER BY t.id LIMIT $3"
    )))
    .bind(after)
    .bind(LAG)
    .bind(PAGE)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| {
            Ok(TriggerKey {
                org_id: row.try_get("org_id")?,
                workspace_id: row.try_get("workspace_id")?,
                job_id: row.try_get("job_id")?,
                trigger_id: row.try_get("id")?,
            })
        })
        .collect()
}

/// How long the oldest event that a trigger has still to read has waited, in every organization; zero when there is
/// none. An event the relay has not stamped yet counts too, so a relay that stands still shows.
pub(crate) async fn lag(store: &Store) -> Result<Duration, StoreError> {
    let mut tx = store.cross_organization().await?;
    let behind: Option<f64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT extract(epoch FROM clock_timestamp() - min(first.written))::float8 FROM job_triggers t \
         CROSS JOIN LATERAL (SELECT min(o.created_at) AS written {FOR_TRIGGER} \
                             AND (o.position > t.feed_position OR o.position IS NULL)) first \
         WHERE t.enabled AND t.kind IN ('job_finished', 'file_arrived') AND t.feed_position IS NOT NULL"
    )))
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(seconds(behind).unwrap_or_default())
}

/// What one fire read.
struct Batch {
    /// The position read to.
    through: i64,
    /// The runs whose end starts this trigger's, in the order they ended.
    ended: Vec<Uuid>,
    /// The runs whose end would have, had the event not been removed before it was read.
    missed: Vec<Uuid>,
    /// The files under the trigger's volume, as paths in it, each once, in the order they were written.
    files: Vec<String>,
}

impl Batch {
    async fn read(tx: &mut CrossOrgTx, key: &TriggerKey) -> Result<Option<Self>, StoreError> {
        let rows = sqlx::query(
            "SELECT o.position, o.subject_id, \
                    coalesce(o.type = 'run.state' AND r.job_id = t.upstream_job_id \
                             AND t.spec->'states' ? (o.data->>'state'), false) AS ours, \
                    CASE WHEN o.type = 'file.written' AND o.data->>'volume_id' = t.volume_ref \
                         THEN o.data->>'path' END AS file \
             FROM job_triggers t \
             JOIN outbox o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id \
                          AND o.position > t.feed_position \
             LEFT JOIN runs r ON r.org_id = o.org_id AND r.workspace_id = o.workspace_id AND r.id = o.subject_id \
             WHERE t.id = $1 ORDER BY o.position LIMIT $2",
        )
        .bind(key.trigger_id)
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await?;
        let mut ended: Vec<Uuid> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        for row in &rows {
            if let Some(file) = row.try_get::<Option<String>, _>("file")?
                && !files.contains(&file)
            {
                files.push(file);
            }
            if row.try_get("ours")? {
                ended.push(row.try_get("subject_id")?);
            }
        }
        let last: Option<i64> = rows.last().map(|r| r.try_get("position")).transpose()?;
        // Read after the events: a removal that took events this read did not see has moved the floor by now.
        let floor: Option<i64> = sqlx::query_scalar(
            "SELECT f.removed_through FROM job_triggers t JOIN outbox_floor f ON t.feed_position < f.removed_through \
             WHERE t.id = $1",
        )
        .bind(key.trigger_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(through) = last.max(floor) else {
            return Ok(None);
        };
        let missed = match floor {
            Some(_) => Self::missed(tx, key, &ended).await?,
            None => Vec::new(),
        };
        Ok(Some(Self {
            through,
            ended,
            missed,
            files,
        }))
    }

    /// The runs that ended since the trigger last read and whose event is gone, but for those in `read`.
    async fn missed(
        tx: &mut CrossOrgTx,
        key: &TriggerKey,
        read: &[Uuid],
    ) -> Result<Vec<Uuid>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT r.id FROM job_triggers t \
             JOIN runs r ON r.org_id = t.org_id AND r.workspace_id = t.workspace_id AND r.job_id = t.upstream_job_id \
             WHERE t.id = $1 AND r.ended_at > t.feed_read_at AND t.spec->'states' ? r.state AND r.id <> ALL ($2) \
               AND NOT EXISTS (SELECT 1 FROM outbox o \
                               WHERE o.org_id = r.org_id AND o.workspace_id = r.workspace_id \
                                 AND o.subject_id = r.id AND o.type = 'run.state' AND o.data->>'state' = r.state) \
             ORDER BY r.ended_at, r.id",
        )
        .bind(key.trigger_id)
        .bind(read)
        .fetch_all(&mut **tx)
        .await?)
    }
}

/// Adds `new` to the list `list` (`runs` or `files`) of a run's `trigger_ref`: the first [`MAX_NAMED`] in the order
/// they came, the rest as a number. A name the list has already is not added again.
fn refer(before: Option<&Value>, list: &str, new: &[String]) -> Value {
    let named = |key: &str| {
        before
            .and_then(|b| b[key].as_array().cloned())
            .unwrap_or_default()
    };
    let mut runs = named("runs");
    let mut files = named("files");
    let mut more = before.and_then(|b| b["more"].as_u64()).unwrap_or(0);
    let into = if list == "files" {
        &mut files
    } else {
        &mut runs
    };
    for name in new {
        let name = json!(name);
        if into.contains(&name) {
            continue;
        }
        if into.len() < MAX_NAMED {
            into.push(name);
        } else {
            more += 1;
        }
    }
    let mut referred = json!({ "runs": runs, "more": more });
    if !files.is_empty() {
        referred["files"] = json!(files);
    }
    referred
}

fn run_ids(runs: &[Uuid]) -> Vec<String> {
    runs.iter()
        .map(|run| RunId::from_uuid(*run).to_string())
        .collect()
}

/// What an event trigger's row says about itself.
struct Watching {
    kind: TriggerKind,
    prefix: String,
    volume: Option<String>,
    glob: Option<String>,
    interval: i64,
}

impl Watching {
    fn read(row: &sqlx::postgres::PgRow) -> Result<Self, StoreError> {
        let kind: String = row.try_get("kind")?;
        let spec: Value = row.try_get("spec")?;
        Ok(Self {
            kind: if kind == "file_arrived" {
                TriggerKind::FileArrived
            } else {
                TriggerKind::JobFinished
            },
            prefix: row
                .try_get::<Option<String>, _>("volume_prefix")?
                .unwrap_or_default(),
            volume: row.try_get("volume_ref")?,
            glob: spec["glob"].as_str().map(str::to_owned),
            interval: spec["min_interval_seconds"].as_i64().unwrap_or_default(),
        })
    }

    /// Whether the file at `path` of the volume is one this trigger starts for.
    fn wants(&self, path: &str) -> bool {
        let below = if self.prefix.is_empty() {
            Some(path)
        } else {
            path.strip_prefix(&self.prefix)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        below.is_some_and(|below| {
            self.glob
                .as_deref()
                .is_none_or(|glob| glob_matches(glob, below))
        })
    }
}

/// Whether `path` matches `glob`: `?` is one character and `*` any number of them within a folder, `**` any number
/// across folders, and `**/` also none.
fn glob_matches(glob: &str, path: &str) -> bool {
    let glob: Vec<char> = glob.chars().collect();
    let path: Vec<char> = path.chars().collect();
    // `at[j]`: the glob read so far matches the first `j` characters of the path.
    let mut at = vec![false; path.len() + 1];
    at[0] = true;
    let mut i = 0;
    while i < glob.len() {
        let mut next = vec![false; path.len() + 1];
        if glob[i] == '*' {
            let deep = glob.get(i + 1) == Some(&'*');
            let folders = deep && glob.get(i + 2) == Some(&'/');
            let mut open = false;
            for j in 0..=path.len() {
                if folders {
                    // Nothing, or anything that ends at a `/`.
                    next[j] = at[j] || (open && path[j - 1] == '/');
                } else {
                    if j > 0 && !deep && path[j - 1] == '/' {
                        open = false;
                    }
                    next[j] = open || at[j];
                }
                open |= at[j];
            }
            i += if folders {
                3
            } else if deep {
                2
            } else {
                1
            };
        } else {
            for j in 1..=path.len() {
                let one = if glob[i] == '?' {
                    path[j - 1] != '/'
                } else {
                    path[j - 1] == glob[i]
                };
                next[j] = at[j - 1] && one;
            }
            i += 1;
        }
        at = next;
    }
    at[path.len()]
}

/// Reads the next events of one trigger: starts a run for those it follows, or adds them to its run that has not
/// started. Events that were removed unread leave one `skipped` run. `None` when another copy has the trigger or no
/// event was for it.
pub(crate) async fn fire(
    store: &Store,
    metrics: &Metrics,
    volumes: &dyn VolumeReader,
    key: &TriggerKey,
) -> Result<Option<Fired>, StoreError> {
    let mut tx = key.holder().begin(store).await?;
    if !lock_job(&mut tx, key).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    // The job's admission lock, as the cron fire and a manual run take it, so each counts after the other's insert.
    // Not waited for: the position has not moved, so a later pass reads the same events.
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
    let locked = sqlx::query(
        "SELECT kind, spec, volume_ref, volume_prefix FROM job_triggers \
         WHERE id = $1 AND enabled AND kind IN ('job_finished', 'file_arrived') \
           AND feed_position IS NOT NULL FOR UPDATE SKIP LOCKED",
    )
    .bind(key.trigger_id)
    .fetch_optional(&mut *tx)
    .await?;
    let found = match locked {
        Some(row) => {
            let watching = Watching::read(&row)?;
            Batch::read(&mut tx, key)
                .await?
                .map(|batch| (watching, batch))
        }
        None => None,
    };
    let Some((watching, batch)) = found else {
        tx.rollback().await?;
        return Ok(None);
    };
    let kind = watching.kind;
    let mut run_ends = Vec::new();
    let mut missed = 0;
    if !batch.missed.is_empty() {
        let new = NewRun {
            kind,
            at: None,
            trigger_ref: Some(refer(None, "runs", &run_ids(&batch.missed))),
            skip: Some(MISSED_WINDOW),
            overlap_outcome: None,
        };
        job_of(&mut tx, key)
            .await?
            .insert(&mut tx, key, &new)
            .await?;
        run_ends.push(skipped(kind));
        missed = 1;
    }
    let (list, came) = if kind == TriggerKind::FileArrived {
        let files = batch.files.iter().filter(|f| watching.wants(f));
        ("files", files.cloned().collect())
    } else {
        ("runs", run_ids(&batch.ended))
    };
    let mut run = None;
    if !came.is_empty() {
        // Asked at every fire, for the principal the run would act as: the right may be gone since the save.
        let readable = match &watching.volume {
            Some(volume) => may_read(volumes, &mut tx, key, volume).await?,
            None => true,
        };
        if !readable {
            // No file is named: the job's readers may not read them either.
            let new = NewRun {
                kind,
                at: None,
                trigger_ref: None,
                skip: Some(VOLUME_NOT_READABLE),
                overlap_outcome: None,
            };
            let id = job_of(&mut tx, key)
                .await?
                .insert(&mut tx, key, &new)
                .await?;
            run_ends.push(skipped(kind));
            run = id.map(|id| (id, RunState::Skipped));
        } else if let Some(joined) = join(&mut tx, key, list, &came).await? {
            run = Some((joined, RunState::Queued));
        } else if too_soon(&mut tx, key, watching.interval).await? {
            // Nothing is consumed: the files stay to be read once the interval has passed.
            tx.rollback().await?;
            return Ok(None);
        } else {
            let job = job_of(&mut tx, key).await?;
            let (skip, overlap_outcome) = job
                .overlap(&mut tx, key, OverlapPolicy::Queue, &mut run_ends)
                .await?;
            let new = NewRun {
                kind,
                at: None,
                trigger_ref: Some(refer(None, list, &came)),
                skip,
                overlap_outcome,
            };
            let state = new.state();
            if skip.is_some() {
                run_ends.push(skipped(kind));
            }
            run = job.insert(&mut tx, key, &new).await?.map(|id| (id, state));
        }
    }
    // The clock after the read, not the transaction's start: a run whose event was read ended before this.
    sqlx::query(
        "UPDATE job_triggers SET feed_position = $2, feed_read_at = clock_timestamp() WHERE id = $1",
    )
    .bind(key.trigger_id)
    .bind(batch.through)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for end in run_ends {
        end.count(metrics);
    }
    Ok((run.is_some() || missed > 0).then_some(Fired { run, missed }))
}

/// Whether the principal the job runs as may read the watched volume.
async fn may_read(
    volumes: &dyn VolumeReader,
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    volume: &str,
) -> Result<bool, StoreError> {
    let unreadable = || {
        StoreError::Refused(format!(
            "jobs: trigger {}: the volume's access could not be read",
            key.trigger_id
        ))
    };
    let volume = volume.parse::<VolumeId>().map_err(|_| unreadable())?;
    let caller = Caller {
        org_id: key.org_id,
        principal_id: job_of(tx, key).await?.run_as,
    };
    volumes
        .may_read(&caller, key.workspace_id, volume.as_uuid())
        .await
        .map_err(|_| unreadable())
}

/// Whether the trigger's last run is younger than `interval` seconds.
async fn too_soon(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    interval: i64,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE job_id = $1 AND trigger_id = $2 \
                        AND queued_at > clock_timestamp() - make_interval(secs => $3::float8))",
    )
    .bind(key.job_id)
    .bind(key.trigger_id)
    .bind(interval)
    .fetch_one(&mut **tx)
    .await?)
}

async fn job_of(tx: &mut CrossOrgTx, key: &TriggerKey) -> Result<JobOf, StoreError> {
    JobOf::read(tx, key).await?.ok_or_else(|| {
        StoreError::Refused(format!(
            "jobs: trigger {}: its job's definition does not read",
            key.trigger_id
        ))
    })
}

/// Adds the events to the trigger's run that has not started; `None` when there is none. The run's lock waits for a
/// Dispatch that is about to start it, and the state is read again under the lock.
async fn join(
    tx: &mut CrossOrgTx,
    key: &TriggerKey,
    list: &str,
    came: &[String],
) -> Result<Option<Uuid>, StoreError> {
    let Some(row) = sqlx::query(
        "SELECT id, trigger_ref FROM runs \
         WHERE job_id = $1 AND trigger_id = $2 AND state IN ('queued', 'waiting') AND repair_pass = 0 \
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(key.job_id)
    .bind(key.trigger_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let run: Uuid = row.try_get("id")?;
    let before: Option<Value> = row.try_get("trigger_ref")?;
    sqlx::query("UPDATE runs SET trigger_ref = $2 WHERE id = $1")
        .bind(run)
        .bind(refer(before.as_ref(), list, came))
        .execute(&mut **tx)
        .await?;
    let detail = json!({ "trigger_ref": refer(None, list, came) });
    event(tx, key, run, "run.joined", detail).await?;
    Ok(Some(run))
}

/// Keeps the outbox's rows that an event trigger has still to read: a server that was down for more than the hour
/// every row is kept starts with its housekeeping and its Trigger loop side by side. Whoever runs the loops gives it
/// to the outbox's removal.
#[derive(Debug, Clone, Copy, Default)]
pub struct FeedHold;

impl Hold for FeedHold {
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move {
            let oldest = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT min(first.position) FROM job_triggers t \
                 CROSS JOIN LATERAL (SELECT min(o.position) AS position {FOR_TRIGGER} \
                                     AND o.position > t.feed_position) first \
                 WHERE t.enabled AND t.kind IN ('job_finished', 'file_arrived') AND t.feed_position IS NOT NULL"
            )))
            .fetch_one(&mut **tx)
            .await?;
            Ok(oldest)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_names_a_hundred_and_counts_the_rest() {
        let ids: Vec<String> = (0..70).map(|i| format!("run_{i}")).collect();
        let once = refer(None, "runs", &ids);
        assert_eq!(once["runs"].as_array().map(Vec::len), Some(70));
        assert_eq!(once["more"], 0);
        assert_eq!(once.get("files"), None);
        let later: Vec<String> = (70..140).map(|i| format!("run_{i}")).collect();
        let twice = refer(Some(&once), "runs", &later);
        assert_eq!(twice["runs"].as_array().map(Vec::len), Some(MAX_NAMED));
        assert_eq!(twice["more"], 40);
        assert_eq!(twice["runs"][0], once["runs"][0]);
        // A file written twice is named once.
        let files = refer(None, "files", &["a.csv".to_owned()]);
        let again = refer(
            Some(&files),
            "files",
            &["a.csv".to_owned(), "b.csv".to_owned()],
        );
        assert_eq!(again["files"], json!(["a.csv", "b.csv"]));
    }

    #[test]
    fn a_glob_keeps_a_star_in_its_folder_and_lets_two_cross_them() {
        for (glob, path, matches) in [
            ("*.csv", "a.csv", true),
            ("*.csv", "in/a.csv", false),
            ("**.csv", "in/a.csv", true),
            ("**/*.csv", "a.csv", true),
            ("**/*.csv", "in/day/a.csv", true),
            ("**/a.csv", "ba.csv", false),
            ("in/**", "in/x/y", true),
            ("in/*", "in/x/y", false),
            ("day-?.csv", "day-1.csv", true),
            ("day-?.csv", "day-12.csv", false),
            ("a?b", "a/b", false),
            ("a*", "a", true),
            ("", "a", false),
        ] {
            assert_eq!(glob_matches(glob, path), matches, "{glob} {path}");
        }
    }

    #[test]
    fn a_folder_watches_what_is_below_it_and_not_its_neighbours() {
        let watching = Watching {
            kind: TriggerKind::FileArrived,
            prefix: "in".to_owned(),
            volume: None,
            glob: Some("*.csv".to_owned()),
            interval: 60,
        };
        assert!(watching.wants("in/a.csv"));
        for path in ["in.csv", "inbox/a.csv", "in/a.txt", "in/x/a.csv", "a.csv"] {
            assert!(!watching.wants(path), "{path}");
        }
    }
}
