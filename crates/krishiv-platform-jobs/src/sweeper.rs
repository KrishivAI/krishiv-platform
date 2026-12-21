// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Sweeper (the jobs specification, section 3): what no holder of a lease does.
//!
//! - **The run's timeout.** [`Sweeper::time_out`] ends every run that is `running` for longer than its job's
//!   `timeout_seconds`, one transaction per run; a run with a cancel asked is left to the cancel. The copy that holds an
//!   attempt of it finds its fence gone when it renews or starts the next statement, and stops.
//! - **The session closes still owed.** An ended attempt's engine session stays open when its holder died, or got no
//!   answer, between the attempt's end and the close. [`Sweeper::owed`] finds those; the loops close each with its kind's
//!   [`crate::loops::TaskRunner::stop`] and record it with [`Sweeper::closed`]. Until then the attempt's retry is not
//!   claimed.
//! - **The queries no engine event told of.** [`Sweeper::end_queries`] ends the live row that the executor wrote for a
//!   statement ([`job_query`]), once the statement or its attempt is over and the compute's event files are read past
//!   that end, or [`READ_WAIT`] later. A row's attempt is written with it and ends when its holder dies, so no row is
//!   left. The executor ends the row of a statement that the engine refused or failed in its own step ([`end_refused`]); an
//!   engine event that comes later replaces either end.
//!
//! Every copy sweeps. Two that sweep at once end a run once, and a close can be repeated.
//!
//! The removal of job computes (and the reason `compute_gone`) is not here: no compute belongs to a run yet.

use std::time::Duration;

use krishiv_platform_store::records::job_query::{self, End, QueryKey};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::model::TaskKind;
use crate::outcome;
use crate::reaper::{Work, work_of};
use crate::scheduler::{Actor, Holder, STATEMENT_ENDED, attempt_key};

/// The live rows that no engine event reached, of statements that are over, each with its end: the statement's
/// record, else its attempt's end. By the attempt's own session, as a retry has the same run and task. `$1` is
/// [`STATEMENT_ENDED`]; a caller adds its conditions after it, with `concat!`.
macro_rules! over {
    () => {
        "SELECT l.org_id, l.workspace_id, l.compute_id, l.session_id, l.query_id, \
        o.ended_at::text AS ended_at, o.state, o.error_class, c.name AS compute_name \
 FROM query_live l \
 JOIN task_attempts a ON a.org_id = l.org_id AND a.workspace_id = l.workspace_id \
                     AND a.engine_session_id::text = l.session_id AND l.query_id = ANY(a.query_ids) \
 LEFT JOIN computes c ON c.org_id = a.org_id AND c.workspace_id = a.workspace_id AND c.id = a.compute_id \
 CROSS JOIN LATERAL ( \
     (SELECT 1 AS choice, e.at AS ended_at, e.detail->>'error_class' AS error_class, \
             CASE WHEN e.detail->>'error_class' IS NULL THEN 'finished' ELSE 'failed' END AS state \
      FROM job_run_events e \
      WHERE e.org_id = a.org_id AND e.workspace_id = a.workspace_id AND e.run_id = a.run_id \
        AND e.kind = $1 AND e.detail->>'query_id' = l.query_id) \
     UNION ALL \
     (SELECT 2, a.ended_at, a.error_class, CASE a.state WHEN 'cancelled' THEN 'cancelled' ELSE 'failed' END \
      WHERE a.state NOT IN ('pending', 'waiting', 'running')) \
     ORDER BY choice LIMIT 1) o \
 WHERE l.seq = -1 AND l.state = 'queued'"
    };
}

/// The error class of an attempt that ran when its run's timeout passed.
pub const RUN_TIMEOUT: &str = "KRISHIV_JOB_RUN_TIMEOUT";
/// How long the engine has to answer one close.
pub const CLOSE: Duration = Duration::from_secs(30);
/// Most computes one copy closes sessions on at a time.
pub const CLOSING: usize = 16;
/// The longest wait for the events of a query that is over.
pub const READ_WAIT: Duration = Duration::from_secs(3600);
/// How much later than its events a member's event file can be read through: the margin of the usage split
/// (`MARGIN` of `krishiv-platform-records`, which this crate may not depend on).
const READ_MARGIN: Duration = Duration::from_secs(120);
/// Most queries ended in one pass.
const QUERIES: i64 = 1000;
/// Runs past their timeout read at a time; a pass reads on until none is left.
const PAGE: i64 = 200;
/// Most owed closes of one pass.
const OWED: i64 = 1000;
/// The timeline's actor.
const ACTOR: Actor = Actor::Loop(SWEEPER);
const SWEEPER: &str = "jobs.sweeper";

/// One copy's Sweeper.
#[derive(Debug, Clone, Copy)]
pub struct Sweeper<'a> {
    /// The store.
    pub store: &'a Store,
    /// The task kinds this copy has a runner for; sessions of another kind are left to a copy that has one.
    pub kinds: &'a [TaskKind],
    /// Counts the runs that end.
    pub metrics: &'a Metrics,
}

/// What [`Sweeper::time_out`] did.
#[derive(Debug, Default)]
pub struct Pass {
    /// The runs it ended.
    pub timed_out: Vec<Uuid>,
    /// What failed, by run; the next pass tries those again.
    pub failed: Vec<(Uuid, StoreError)>,
    /// The search itself failed and ended the pass.
    pub search_failed: Option<StoreError>,
}

/// An ended attempt whose engine session is not recorded closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    /// The organization and workspace.
    pub holder: Holder,
    /// What the task ran.
    pub kind: TaskKind,
    /// The attempt and its session.
    pub work: Work,
}

/// What [`Sweeper::end_queries`] did.
#[derive(Debug, Default)]
pub struct Queries {
    /// How many it ended.
    pub ended: usize,
    /// What failed, by query; a later pass tries those again.
    pub failed: Vec<(QueryKey, StoreError)>,
    /// The search itself failed and ended the pass.
    pub search_failed: Option<StoreError>,
}

impl Sweeper<'_> {
    /// Ends the runs of every organization that are past their timeout. It returns no `Result`: each end is committed
    /// on its own.
    pub async fn time_out(&self) -> Pass {
        let mut done = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let page = match self.overdue(after).await {
                Ok(page) => page,
                Err(error) => {
                    done.search_failed = Some(error);
                    return done;
                }
            };
            let Some((_, last)) = page.last() else {
                return done;
            };
            after = *last;
            for (holder, run) in page {
                match self.end(&holder, run).await {
                    Ok(true) => done.timed_out.push(run),
                    Ok(false) => {}
                    Err(error) => done.failed.push((run, error)),
                }
            }
        }
    }

    /// One page of the runs past their timeout, by id. A deleted job's runs have no version left and no timeout.
    async fn overdue(&self, after: Uuid) -> Result<Vec<(Holder, Uuid)>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(
            "SELECT r.org_id, r.workspace_id, r.id FROM runs r \
             JOIN job_versions v ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id \
                                AND v.id = r.job_version_id \
             WHERE r.state = 'running' AND r.id > $1 \
               AND r.started_at + make_interval(secs => (v.definition->>'timeout_seconds')::float8) \
                   < clock_timestamp() \
             ORDER BY r.id LIMIT $2",
        )
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|row| {
                let holder = Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                };
                Ok((holder, row.try_get("id")?))
            })
            .collect()
    }

    /// Ends the run if it is still past its timeout; `false` when it is not.
    async fn end(&self, holder: &Holder, run: Uuid) -> Result<bool, StoreError> {
        let mut tx = holder.begin(self.store).await?;
        let end = outcome::time_out(&mut tx, holder, ACTOR, run, RUN_TIMEOUT).await?;
        tx.commit().await?;
        if let Some(end) = end {
            end.count(self.metrics);
        }
        Ok(end.is_some())
    }

    /// The ended attempts of every organization whose session's close is owed, in random order and at most 1,000: a
    /// session that never closes does not keep the others from their turn. A lost attempt whose retry is held back is
    /// not among them: that close is the Reaper's ([`crate::reaper::Reaper::confirm`]).
    ///
    /// # Errors
    /// The database, or a stored value this release cannot read.
    pub async fn owed(&self) -> Result<Vec<Owed>, StoreError> {
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.as_str()).collect();
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(
            "SELECT org_id, workspace_id, run_id, task_key, repair_pass, attempt, task_kind, compute_id, \
                    engine_session_id AS open_session, query_ids, statement_index, executor_ref \
             FROM task_attempts a \
             WHERE engine_session_id IS NOT NULL AND session_closed_at IS NULL \
               AND state NOT IN ('pending', 'waiting', 'running') AND task_kind = ANY($1) \
               AND NOT EXISTS (SELECT 1 FROM task_attempts n \
                               WHERE n.org_id = a.org_id AND n.workspace_id = a.workspace_id AND n.run_id = a.run_id \
                                 AND n.task_key = a.task_key AND n.repair_pass = a.repair_pass \
                                 AND n.attempt = a.attempt + 1 AND n.state = 'waiting') \
             ORDER BY random() LIMIT $2",
        )
        .bind(kinds)
        .bind(OWED)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut owed = Vec::with_capacity(rows.len());
        for row in rows {
            // The search asked for known kinds only.
            let Some(kind) = TaskKind::parse(&row.try_get::<String, _>("task_kind")?) else {
                continue;
            };
            owed.push(Owed {
                holder: Holder {
                    org_id: row.try_get("org_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                },
                kind,
                work: work_of(attempt_key(&row)?, &row)?,
            });
        }
        Ok(owed)
    }

    /// Records that the session of `owed` is confirmed closed; its attempt's retry is then Dispatch's to claim.
    ///
    /// # Errors
    /// The database.
    pub async fn closed(&self, owed: &Owed) -> Result<(), StoreError> {
        let mut tx = owed.holder.begin(self.store).await?;
        outcome::session_closed(
            &mut tx,
            &owed.holder,
            &owed.work.attempt,
            owed.work.open_session,
        )
        .await?;
        tx.commit().await
    }

    /// Ends the live rows of statements that are over and that no engine event reached, at most 1,000 and in random
    /// order. Each end is committed on its own.
    pub async fn end_queries(&self) -> Queries {
        let mut done = Queries::default();
        let found = match self.unseen().await {
            Ok(found) => found,
            Err(error) => {
                done.search_failed = Some(error);
                return done;
            }
        };
        for (query, end) in found {
            let holder = Holder {
                org_id: query.org_id,
                workspace_id: query.workspace_id,
            };
            match end_query(self.store, &holder, &query, &end, SWEEPER).await {
                Ok(ended) => done.ended += usize::from(ended),
                Err(error) => done.failed.push((query, error)),
            }
        }
        done
    }

    /// The queries to end, each with its end ([`over!`]), once the compute's event files are read past that end or
    /// [`READ_WAIT`] later. A member whose file is final, or that has no reader, is not waited for.
    async fn unseen(&self) -> Result<Vec<(QueryKey, End)>, StoreError> {
        let search = concat!(
            over!(),
            " AND (o.ended_at < clock_timestamp() - make_interval(secs => $2) \
                    OR NOT EXISTS (SELECT 1 FROM ingest_positions p \
                                   WHERE p.org_id = l.org_id AND p.compute_id = l.compute_id AND p.stream = 'events' \
                                     AND p.final_at IS NULL \
                                     AND (p.read_through - make_interval(secs => $3) >= o.ended_at) IS NOT TRUE)) \
             ORDER BY random() LIMIT $4"
        );
        let mut tx = self.store.cross_organization().await?;
        let rows = sqlx::query(search)
            .bind(STATEMENT_ENDED)
            .bind(READ_WAIT.as_secs_f64())
            .bind(READ_MARGIN.as_secs_f64())
            .bind(QUERIES)
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        rows.iter().map(found).collect()
    }
}

/// A row of [`over!`].
fn found(row: &PgRow) -> Result<(QueryKey, End), StoreError> {
    let query = QueryKey {
        org_id: row.try_get("org_id")?,
        workspace_id: row.try_get("workspace_id")?,
        compute_id: row.try_get("compute_id")?,
        session_id: row.try_get("session_id")?,
        query_id: row.try_get("query_id")?,
    };
    let end = End {
        state: match row.try_get::<&str, _>("state")? {
            "finished" => "finished",
            "cancelled" => "cancelled",
            _ => "failed",
        },
        error_class: row.try_get("error_class")?,
        ended_at: row.try_get("ended_at")?,
        compute_name: row.try_get("compute_name")?,
    };
    Ok((query, end))
}

/// Ends the live row of the query that a statement of `claim` sent and the engine refused or failed, in the step
/// that wrote that statement's end ([`crate::executor::Executor::refused`]); `false` when an engine event reached it,
/// it is ended, or it has no record yet.
///
/// # Errors
/// The database.
pub(crate) async fn end_refused(
    store: &Store,
    holder: &Holder,
    session_id: &str,
    query_id: &str,
    system: &str,
) -> Result<bool, StoreError> {
    let search = concat!(
        over!(),
        " AND l.org_id = $2 AND l.workspace_id = $3 AND l.session_id = $4 AND l.query_id = $5 \
           AND o.choice = 1"
    );
    let mut tx = holder.begin(store).await?;
    let row = sqlx::query(search)
        .bind(STATEMENT_ENDED)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .bind(session_id)
        .bind(query_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(false);
    };
    let (query, end) = found(&row)?;
    let ended = job_query::ended(&mut tx, &query, &end, system).await?;
    tx.commit().await?;
    Ok(ended)
}

/// Ends `query` as `end`, in its own transaction.
async fn end_query(
    store: &Store,
    holder: &Holder,
    query: &QueryKey,
    end: &End,
    system: &str,
) -> Result<bool, StoreError> {
    let mut tx = holder.begin(store).await?;
    let ended = job_query::ended(&mut tx, query, end, system).await?;
    tx.commit().await?;
    Ok(ended)
}
