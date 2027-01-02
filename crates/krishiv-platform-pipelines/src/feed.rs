// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The triggers that wait for events: a job run ended, a table was updated, a file arrived.
//!
//! A trigger reads the outbox from its own position, which it moves in the transaction that starts the run. Events that
//! arrive while a run is open, or sooner than the trigger's least interval, are kept as one run that is due.

use std::str::FromStr as _;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::volumes::{VolumeReader, WatchedVolume};
use krishiv_platform_store::outbox::{Hold, KEEP_AT_MOST, start_position};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{CrossOrgTx, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, VolumeId};
use sqlx::Row as _;
use uuid::Uuid;

use crate::api::{PipelineTrigger, TablesUpdated};
use crate::checks::{bad_field, internal, sql_error};
use crate::owner::starts_by_itself;
use crate::pipelines::Pipelines;
use crate::seams::{EventSource, Watch};

const BATCH: usize = 1000;
const MOST_TABLES: usize = 100;
const LEAST_INTERVAL: i64 = 60;

/// Which events of the outbox `o` the trigger `t` waits for. A pipeline's own tables never start it.
const MATCHING: &str = "FROM outbox o LEFT JOIN runs r ON r.org_id = o.org_id \
         AND r.workspace_id = o.workspace_id AND r.id = o.subject_id \
     WHERE o.org_id = t.org_id AND o.workspace_id = t.workspace_id \
       AND ((t.kind = 'job_finished' AND o.type = 'run.state' AND r.job_id = t.upstream_job_id \
             AND t.spec->'states' ? (o.data->>'state')) \
         OR (t.kind = 'file_arrived' AND o.type = 'file.written' AND o.data->>'volume_id' = t.volume_ref) \
         OR (t.kind = 'table_updated' AND o.type = 'table.committed' AND o.subject_id = ANY (t.watched_tables) \
             AND o.data->>'branch_id' IS NULL AND NOT EXISTS (SELECT FROM dataset_sources s \
             WHERE s.org_id = t.org_id AND s.workspace_id = t.workspace_id AND s.pipeline_id = t.pipeline_id \
             AND s.target_table_id = o.subject_id)))";

/// What reads the sources of the event triggers.
#[derive(Clone)]
pub(crate) struct Events {
    watch: Arc<dyn Watch>,
    volumes: Arc<dyn VolumeReader>,
}

/// The volume as `file.written` names it, which is what `volume_ref` holds.
pub(crate) fn volume_ref(volume: &WatchedVolume) -> String {
    VolumeId::from_uuid(volume.volume_id).to_string()
}

/// What a trigger watches, as ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Watched {
    /// A cron schedule or a target lag watches no event.
    Nothing,
    Job(Uuid),
    Tables(Vec<Uuid>),
    Volume(WatchedVolume),
}

impl Watched {
    pub(crate) fn job(&self) -> Option<Uuid> {
        match self {
            Self::Job(id) => Some(*id),
            _ => None,
        }
    }

    pub(crate) fn tables(&self) -> Option<&[Uuid]> {
        match self {
            Self::Tables(ids) => Some(ids),
            _ => None,
        }
    }

    pub(crate) fn volume(&self) -> Option<&WatchedVolume> {
        match self {
            Self::Volume(volume) => Some(volume),
            _ => None,
        }
    }
}

impl Pipelines {
    /// These pipelines, able to start on events: `watch` reads the jobs and tables, `volumes` the volume paths.
    #[must_use]
    pub fn with_events(mut self, watch: Arc<dyn Watch>, volumes: Arc<dyn VolumeReader>) -> Self {
        self.events = Some(Events { watch, volumes });
        self
    }

    /// What the trigger at `at` of a request watches, as `caller` may see it. Call with no transaction open: each
    /// reader takes its own connection.
    pub(crate) async fn watched(
        &self,
        caller: &Caller,
        ws: Uuid,
        at: usize,
        trigger: &PipelineTrigger,
    ) -> Result<Watched, ApiError> {
        if matches!(
            trigger,
            PipelineTrigger::Cron { .. } | PipelineTrigger::TargetLag { .. }
        ) {
            return Ok(Watched::Nothing);
        }
        let field = |name: &str| format!("triggers[{at}].{name}");
        let Some(events) = &self.events else {
            return Err(bad_field(
                &field("kind"),
                "is not available on this installation",
            ));
        };
        match trigger {
            PipelineTrigger::Cron { .. } | PipelineTrigger::TargetLag { .. } => {
                Ok(Watched::Nothing)
            }
            PipelineTrigger::JobFinished { job, states } => {
                if states.is_empty() {
                    return Err(bad_field(&field("states"), "is empty"));
                }
                let id = events.watch.job(caller, ws, job).await?;
                id.map(Watched::Job).ok_or_else(|| {
                    bad_field(
                        &field("job"),
                        "names no job of this workspace that you can read",
                    )
                })
            }
            PipelineTrigger::TableUpdated {
                tables,
                min_interval_seconds,
                ..
            } => {
                interval(*min_interval_seconds, &field("min_interval_seconds"))?;
                if tables.is_empty() || tables.len() > MOST_TABLES {
                    return Err(bad_field(&field("tables"), "has not from 1 to 100 tables"));
                }
                let mut ids = Vec::with_capacity(tables.len());
                for (n, name) in tables.iter().enumerate() {
                    let id = events.watch.table(caller, ws, name).await?;
                    ids.push(id.ok_or_else(|| {
                        bad_field(
                            &format!("triggers[{at}].tables[{n}]"),
                            "names no table of the catalog that you can read, as catalog.schema.table",
                        )
                    })?);
                }
                ids.sort_unstable();
                ids.dedup();
                Ok(Watched::Tables(ids))
            }
            PipelineTrigger::FileArrived {
                path,
                min_interval_seconds,
                ..
            } => {
                interval(*min_interval_seconds, &field("min_interval_seconds"))?;
                let volume = events.volumes.resolve(caller, ws, path).await?;
                volume
                    .map(Watched::Volume)
                    .ok_or_else(|| bad_field(&field("path"), "names no volume that you can read"))
            }
        }
    }

    /// The owner of the pipeline of an event trigger, and whether they may still read what it watches: its runs run as
    /// the owner. None when nothing was to be asked. Whom it asked about stands beside a refusal, which is theirs only.
    pub(crate) async fn reader(
        &self,
        org: Uuid,
        ws: Uuid,
        id: Uuid,
    ) -> Result<(Option<Uuid>, Result<(), ApiError>), ApiError> {
        let mut tx = self
            .store
            .workspace(org, ws)
            .await
            .map_err(krishiv_platform_api::store_error)?;
        let found = sqlx::query(concat!(
            "SELECT p.owner_principal AS owner, t.upstream_job_id, t.watched_tables, t.volume_ref \
             FROM pipeline_triggers t JOIN pipelines p ON p.org_id = t.org_id \
             AND p.workspace_id = t.workspace_id AND p.id = t.pipeline_id \
             WHERE t.id = $1 AND ",
            starts_by_itself!("p"),
            " AND t.kind IN ('job_finished', 'table_updated', 'file_arrived')"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback()
            .await
            .map_err(|_| internal("a read did not end"))?;
        let Some(found) = found else {
            return Ok((None, Ok(())));
        };
        let owner: Uuid = found.try_get("owner").map_err(sql_error)?;
        let job: Option<Uuid> = found.try_get("upstream_job_id").map_err(sql_error)?;
        let tables: Option<Vec<Uuid>> = found.try_get("watched_tables").map_err(sql_error)?;
        let volume: Option<String> = found.try_get("volume_ref").map_err(sql_error)?;
        let caller = Caller {
            org_id: org,
            principal_id: owner,
        };
        let reads = self.still_reads(&caller, ws, job, tables, volume).await;
        Ok((Some(owner), reads))
    }

    async fn still_reads(
        &self,
        caller: &Caller,
        ws: Uuid,
        job: Option<Uuid>,
        tables: Option<Vec<Uuid>>,
        volume: Option<String>,
    ) -> Result<(), ApiError> {
        let Some(events) = &self.events else {
            return Ok(());
        };
        let mut reads = true;
        let sources = job
            .map(EventSource::Job)
            .into_iter()
            .chain(tables.into_iter().flatten().map(EventSource::Table));
        for source in sources {
            reads = reads && events.watch.may_read(caller, ws, source).await?;
        }
        if let Some(volume) = volume {
            let volume = VolumeId::from_str(&volume)
                .map_err(|_| internal("a volume id does not parse"))?
                .as_uuid();
            reads = reads && events.volumes.may_read(caller, ws, volume).await?;
        }
        if reads {
            Ok(())
        } else {
            Err(ApiError::new(
                ErrorCode::Conflict,
                "The owner of the pipeline may no longer read what this trigger watches.",
            ))
        }
    }
}

fn interval(seconds: i64, field: &str) -> Result<(), ApiError> {
    if seconds < LEAST_INTERVAL {
        return Err(bad_field(field, "is less than 60"));
    }
    Ok(())
}

/// What the events say of a trigger.
pub(crate) struct Heard {
    /// A run is due and nothing but an open run or a pause holds it back.
    pub(crate) due: bool,
    /// Why events were not acted on.
    pub(crate) lost: Option<&'static str>,
}

/// Reads the trigger's new events in `tx`, which holds its row, and moves its position.
pub(crate) async fn hear(
    tx: &mut TenantTx,
    id: Uuid,
    trigger: &PipelineTrigger,
    now: Timestamp,
) -> Result<Heard, ApiError> {
    let newest = start_position(tx)
        .await
        .map_err(krishiv_platform_api::store_error)?;
    let state = sqlx::query(
        "SELECT feed_position, feed_due, feed_seen, feed_lost, volume_prefix, watched_tables, \
         (extract(epoch FROM last_fired_at) * 1000000)::bigint AS fired_us \
         FROM pipeline_triggers WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    let from: Option<i64> = state.try_get("feed_position").map_err(sql_error)?;
    let from = from.unwrap_or(newest);
    let mut due: bool = state.try_get("feed_due").map_err(sql_error)?;
    let mut seen: Vec<Uuid> = state.try_get("feed_seen").map_err(sql_error)?;
    let lost: bool = state.try_get("feed_lost").map_err(sql_error)?;
    let prefix: Option<String> = state.try_get("volume_prefix").map_err(sql_error)?;
    let watched: Option<Vec<Uuid>> = state.try_get("watched_tables").map_err(sql_error)?;
    let fired: Option<i64> = state.try_get("fired_us").map_err(sql_error)?;
    let unread = format!(
        "SELECT e.position, e.subject_id, e.path FROM pipeline_triggers t CROSS JOIN LATERAL \
         (SELECT o.position, o.subject_id, o.data->>'path' AS path {MATCHING} \
          AND o.position > $2 AND o.position <= $3 ORDER BY o.position LIMIT {BATCH}) e \
         WHERE t.id = $1 ORDER BY e.position"
    );
    // Every batch up to `newest` is read before a run can start. An event left for a later sweep would count as new
    // after the run that already covered it.
    let mut after = from;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(unread.as_str()))
            .bind(id)
            .bind(after)
            .bind(newest)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
        for row in &rows {
            let matches = match trigger {
                PipelineTrigger::FileArrived { glob, .. } => {
                    let path: Option<String> = row.try_get("path").map_err(sql_error)?;
                    path.is_some_and(|path| wants(prefix.as_deref(), glob.as_deref(), &path))
                }
                PipelineTrigger::TableUpdated { .. } => {
                    let table: Uuid = row.try_get("subject_id").map_err(sql_error)?;
                    if !seen.contains(&table) {
                        seen.push(table);
                    }
                    true
                }
                _ => true,
            };
            due |= matches;
        }
        match rows.last() {
            Some(last) if rows.len() == BATCH => {
                after = last.try_get("position").map_err(sql_error)?;
            }
            _ => break,
        }
    }
    let read_to = newest.max(from);
    sqlx::query(
        "UPDATE pipeline_triggers SET feed_position = $2, feed_due = $3, feed_seen = $4, feed_lost = false \
         WHERE id = $1",
    )
    .bind(id)
    .bind(read_to)
    .bind(due)
    .bind(&seen)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    let (all, least) = match trigger {
        PipelineTrigger::TableUpdated {
            of,
            min_interval_seconds,
            ..
        } => (*of == TablesUpdated::AllOf, *min_interval_seconds),
        PipelineTrigger::FileArrived {
            min_interval_seconds,
            ..
        } => (false, *min_interval_seconds),
        _ => (false, 0),
    };
    let each = !all || watched.iter().flatten().all(|table| seen.contains(table));
    let waited = fired.is_none_or(|fired| {
        now.as_microsecond().saturating_sub(fired) >= least.saturating_mul(1_000_000)
    });
    Ok(Heard {
        due: due && each && waited,
        lost: lost.then_some(
            "Events that this trigger had not read were removed; nothing was started for them.",
        ),
    })
}

/// Forgets what the trigger had heard: a run was started for it, or cannot be.
pub(crate) async fn answered(tx: &mut TenantTx, id: Uuid, started: bool) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipeline_triggers SET feed_due = false, feed_seen = '{}', \
         last_fired_at = CASE WHEN $2 THEN now() ELSE last_fired_at END WHERE id = $1",
    )
    .bind(id)
    .bind(started)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// The event triggers that have something to do.
pub(crate) const DUE: &str = concat!(
    "t.kind IN ('job_finished', 'table_updated', 'file_arrived') AND (t.feed_lost OR (t.feed_due AND ",
    starts_by_itself!("p"),
    ") OR t.feed_position < (SELECT removed_through FROM outbox_floor)"
);

/// The condition of [`DUE`], with the events that are still unread.
pub(crate) fn due_condition() -> String {
    format!("{DUE} OR EXISTS (SELECT 1 {MATCHING} AND o.position > t.feed_position))")
}

fn wants(prefix: Option<&str>, glob: Option<&str>, path: &str) -> bool {
    let under = match prefix {
        None | Some("") => Some(path),
        Some(prefix) => path
            .strip_prefix(prefix.trim_end_matches('/'))
            .and_then(|rest| rest.strip_prefix('/')),
    };
    under.is_some_and(|under| glob.is_none_or(|glob| glob_matches(glob, under)))
}

/// `?` is one character and `*` any number, neither a `/`; `**` is any number of any.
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
        if !next.contains(&true) {
            return false;
        }
        at = next;
    }
    at[path.len()]
}

/// Keeps the events that the pipelines' triggers have not read, for as long as the outbox keeps any.
#[derive(Debug, Clone, Copy)]
pub struct PipelineFeedHold;

impl Hold for PipelineFeedHold {
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move {
            mark_lost(tx, now).await?;
            let oldest = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT min(first.position) FROM pipeline_triggers t \
                 CROSS JOIN LATERAL (SELECT min(o.position) AS position {MATCHING} \
                                     AND o.position > t.feed_position) first \
                 WHERE t.feed_position IS NOT NULL"
            )))
            .fetch_one(&mut **tx)
            .await?;
            Ok(oldest)
        })
    }
}

/// Gives up the unread events that are older than the outbox keeps any, and says so on the trigger.
async fn mark_lost(tx: &mut CrossOrgTx, now: Timestamp) -> Result<(), StoreError> {
    let before = now.as_second().saturating_sub(KEEP_AT_MOST.as_secs());
    let lost: Vec<(Uuid, Uuid, Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT t.org_id, t.workspace_id, t.id, old.position FROM pipeline_triggers t \
         CROSS JOIN LATERAL (SELECT max(o.position) AS position {MATCHING} \
             AND o.position > t.feed_position AND o.positioned_at <= to_timestamp($1::bigint)) old \
         WHERE t.feed_position IS NOT NULL AND old.position IS NOT NULL"
    )))
    .bind(before)
    .fetch_all(&mut **tx)
    .await?;
    // With no holder set the role writes nothing: each mark goes under its trigger's own.
    for (org, ws, id, position) in lost {
        set_holder(tx, &org.to_string(), &ws.to_string()).await?;
        sqlx::query(
            "UPDATE pipeline_triggers SET feed_lost = true, feed_position = $2 \
             WHERE id = $1 AND feed_position < $2",
        )
        .bind(id)
        .bind(position)
        .execute(&mut **tx)
        .await?;
    }
    set_holder(tx, "", "").await
}

async fn set_holder(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
