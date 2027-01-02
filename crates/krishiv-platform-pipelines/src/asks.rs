// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What was asked of the engine: one row for each start, written before the engine hears of it.
//!
//! Each ask has a token, which only rises within a pipeline. A row is closed once nothing it started can write any
//! more. While one is not closed, no other run of the pipeline is asked for.

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use sqlx::{Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{
    checks::sql_error,
    owner::run_owner,
    seams::{EngineRun, Generation, SentAsk},
};

/// Starts without an answer after which a run waits for a person.
pub(crate) const MOST_UNANSWERED: i64 = 5;
/// Refusals in a row after which a run waits for a person.
pub(crate) const MOST_REFUSED: i64 = 10;
/// How long a run waits after its first refusal; each one more doubles it, up to [`LONGEST_WAIT_MS`].
const FIRST_WAIT_MS: i64 = 5_000;
const LONGEST_WAIT_MS: i64 = 300_000;

/// An ask that is not closed.
pub(crate) struct Ask {
    pub(crate) sent: SentAsk,
    /// The engine's run it started, once that is known.
    pub(crate) engine_run: Option<String>,
    /// Whether it was made while the pipeline had the mark of a restore.
    under_mark: bool,
}

impl Ask {
    /// Whether "its generation is stopped" says anything about it. After a restore, the compute that the database
    /// names may be another one than the engine that got the ask; only asks made since then are surely its own.
    pub(crate) const fn stop_counts(&self, pipeline_marked: bool) -> bool {
        !pipeline_marked || self.under_mark
    }
}

/// How an ask is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// The run it started is over.
    Ended,
    /// The engine refused it before it began anything.
    Refused,
    /// The generation that may have got it is stopped.
    Stopped,
}

impl Closed {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Refused => "refused",
            Self::Stopped => "stopped",
        }
    }
}

fn ask_of(row: &PgRow) -> Result<Ask, ApiError> {
    Ok(Ask {
        sent: SentAsk {
            request_id: row.try_get("request_id").map_err(sql_error)?,
            token: row.try_get("token").map_err(sql_error)?,
            generation: Generation {
                compute_id: row.try_get("compute_id").map_err(sql_error)?,
                number: row.try_get("compute_generation").map_err(sql_error)?,
            },
            asked_us: row.try_get("asked_us").map_err(sql_error)?,
        },
        engine_run: row.try_get("engine_run_id").map_err(sql_error)?,
        under_mark: row.try_get("under_mark").map_err(sql_error)?,
    })
}

/// The asks of the run `update` that are not closed, the oldest first.
pub(crate) async fn unclosed(tx: &mut TenantTx, update: Uuid) -> Result<Vec<Ask>, ApiError> {
    sqlx::query(
        "SELECT request_id, token, compute_id, compute_generation, engine_run_id, under_mark, \
         (extract(epoch FROM asked_at) * 1000000)::bigint AS asked_us \
         FROM update_asks WHERE update_id = $1 AND closed_at IS NULL ORDER BY token",
    )
    .bind(update)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?
    .iter()
    .map(ask_of)
    .collect()
}

/// Whether the run `update` has an ask, closed or not.
pub(crate) async fn any(tx: &mut TenantTx, update: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM update_asks WHERE update_id = $1)")
        .bind(update)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)
}

/// Whether something of `pipeline` other than the run `update` may still write, or an ask of `update` is not closed.
pub(crate) async fn blocked(
    tx: &mut TenantTx,
    pipeline: Uuid,
    update: Uuid,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM update_asks WHERE pipeline_id = $1 AND closed_at IS NULL) \
         OR EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND id <> $2 AND ended_at IS NOT NULL \
         AND settled_at IS NULL AND (asked_at IS NOT NULL OR engine_run_id IS NOT NULL))",
    )
    .bind(pipeline)
    .bind(update)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// The generations that [`blocked`] is about and that may still write for someone: whoever the engine runs the work as
/// may act in the workspace, or nobody knows who that is. One without a generation is `None`.
pub(crate) async fn writers(
    tx: &mut TenantTx,
    pipeline: Uuid,
) -> Result<Vec<Option<Generation>>, ApiError> {
    sqlx::query(concat!(
        "SELECT DISTINCT w.compute_id, w.number FROM (\
         SELECT u.workspace_id, u.org_id, u.compute_id, u.compute_generation AS number, \
         CASE WHEN u.engine_run_id IS NOT NULL AND u.run_as IS NOT NULL THEN u.run_as ELSE ",
        run_owner!("u"),
        "::text END AS who FROM updates u WHERE u.pipeline_id = $1 AND u.ended_at IS NOT NULL \
         AND u.settled_at IS NULL AND (u.asked_at IS NOT NULL OR u.engine_run_id IS NOT NULL) \
         UNION ALL SELECT k.workspace_id, k.org_id, k.compute_id, k.compute_generation, \
         CASE WHEN k.engine_run_id = u.engine_run_id THEN coalesce(u.run_as, k.owner_principal::text) END \
         FROM update_asks k JOIN updates u ON u.org_id = k.org_id AND u.workspace_id = k.workspace_id \
         AND u.id = k.update_id WHERE k.pipeline_id = $1 AND k.closed_at IS NULL) w \
         WHERE w.who IS NULL OR EXISTS (SELECT 1 FROM principals a WHERE a.org_id = w.org_id \
         AND a.id::text = w.who AND a.state = 'active' AND (a.kind <> 'person' OR EXISTS (SELECT 1 FROM \
         workspace_memberships_of(w.workspace_id, a.id))))"
    ))
    .bind(pipeline)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?
    .iter()
    .map(|row| {
        let compute: Option<Uuid> = row.try_get("compute_id").map_err(sql_error)?;
        let number: Option<i64> = row.try_get("number").map_err(sql_error)?;
        Ok(compute
            .zip(number)
            .map(|(compute_id, number)| Generation { compute_id, number }))
    })
    .collect()
}

/// Whether a restore marked `pipeline`: a run that the database does not know of may still write.
pub(crate) async fn unproven(tx: &mut TenantTx, pipeline: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar("SELECT writer_unproven FROM pipelines WHERE id = $1")
        .bind(pipeline)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)
}

/// Raises the token of `pipeline` and stores an ask of the run `update` under it, in `tx`, which holds both rows.
/// `asked_us` is when it was made; now, where it is `None`. `owner` is whom the run is started for, where the engine's
/// owner is compared with them.
pub(crate) async fn store(
    tx: &mut TenantTx,
    pipeline: Uuid,
    update: Uuid,
    request: Uuid,
    generation: Generation,
    asked_us: Option<i64>,
    owner: Option<Uuid>,
) -> Result<i64, ApiError> {
    let token: i64 = sqlx::query_scalar(
        "UPDATE pipelines SET update_generation = update_generation + 1 WHERE id = $1 RETURNING update_generation",
    )
    .bind(pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    sqlx::query(
        "INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id, \
         compute_generation, asked_at, under_mark, owner_principal) \
         SELECT u.org_id, u.workspace_id, u.pipeline_id, u.id, $2, $3, $4, $5, \
         coalesce(to_timestamp($6::bigint / 1000000.0), clock_timestamp()), \
         p.writer_unproven AND $6::bigint IS NULL, $7 FROM updates u JOIN pipelines p ON p.org_id = u.org_id \
         AND p.workspace_id = u.workspace_id AND p.id = u.pipeline_id WHERE u.id = $1",
    )
    .bind(update)
    .bind(request)
    .bind(token)
    .bind(generation.compute_id)
    .bind(generation.number)
    .bind(asked_us)
    .bind(owner)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(token)
}

/// Whether nobody has written down yet what became of the ask `token`.
pub(crate) async fn is_open(
    tx: &mut TenantTx,
    pipeline: Uuid,
    token: i64,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM update_asks WHERE pipeline_id = $1 AND token = $2 AND outcome = 'open')",
    )
    .bind(pipeline)
    .bind(token)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Writes down that the open ask `token` started `engine`. `false` where another step answered for it first.
pub(crate) async fn started(
    tx: &mut TenantTx,
    pipeline: Uuid,
    token: i64,
    engine: &EngineRun,
) -> Result<bool, ApiError> {
    sqlx::query(
        "UPDATE update_asks SET outcome = 'started', engine_run_id = $3 \
         WHERE pipeline_id = $1 AND token = $2 AND outcome = 'open'",
    )
    .bind(pipeline)
    .bind(token)
    .bind(&engine.run_id)
    .execute(&mut **tx)
    .await
    .map(|done| done.rows_affected() == 1)
    .map_err(sql_error)
}

/// Closes the ask `token`. `false` where it was closed before. Only an ask without an answer can be refused.
pub(crate) async fn close(
    tx: &mut TenantTx,
    pipeline: Uuid,
    token: i64,
    how: Closed,
) -> Result<bool, ApiError> {
    sqlx::query(
        "UPDATE update_asks SET outcome = $3, closed_at = clock_timestamp() \
         WHERE pipeline_id = $1 AND token = $2 AND (outcome = 'open' OR (outcome = 'started' AND $3 <> 'refused'))",
    )
    .bind(pipeline)
    .bind(token)
    .bind(how.as_str())
    .execute(&mut **tx)
    .await
    .map(|done| done.rows_affected() == 1)
    .map_err(sql_error)
}

/// Closes the ask of the run `update` that started the engine's run `engine_run`.
pub(crate) async fn close_run(
    tx: &mut TenantTx,
    update: Uuid,
    engine_run: &str,
    how: Closed,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE update_asks SET outcome = $3, closed_at = clock_timestamp() \
         WHERE update_id = $1 AND engine_run_id = $2 AND outcome = 'started'",
    )
    .bind(update)
    .bind(engine_run)
    .bind(how.as_str())
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// How the asks of a run went so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tries {
    /// Refusals since the last ask that was not refused.
    pub(crate) refused: i64,
    /// Asks without an answer since the last one that started a run. Refusals do not count.
    pub(crate) unanswered: i64,
    /// Milliseconds since the last refusal.
    since_ms: i64,
}

impl Tries {
    /// Whether it is too early to ask again after a refusal.
    pub(crate) fn too_early(self) -> bool {
        self.refused > 0 && self.since_ms < wait_after(self.refused)
    }
}

/// How many milliseconds a run waits after `refused` refusals in a row.
fn wait_after(refused: i64) -> i64 {
    let doubled = u32::try_from(refused - 1)
        .ok()
        .and_then(|times| 2_i64.checked_pow(times))
        .and_then(|times| FIRST_WAIT_MS.checked_mul(times));
    doubled.map_or(LONGEST_WAIT_MS, |wait| wait.min(LONGEST_WAIT_MS))
}

/// How the asks of the run `update` went so far.
pub(crate) async fn tries(tx: &mut TenantTx, update: Uuid) -> Result<Tries, ApiError> {
    let row = sqlx::query(
        "WITH mine AS (SELECT token, outcome, engine_run_id, closed_at FROM update_asks WHERE update_id = $1) \
         SELECT (SELECT count(*) FROM mine WHERE outcome = 'refused' AND token > \
         coalesce((SELECT max(token) FROM mine WHERE outcome <> 'refused'), 0)) AS refused, \
         (SELECT count(*) FROM mine WHERE outcome <> 'refused' AND engine_run_id IS NULL AND token > \
         coalesce((SELECT max(token) FROM mine WHERE engine_run_id IS NOT NULL), 0)) AS unanswered, \
         coalesce((SELECT (extract(epoch FROM clock_timestamp() - max(closed_at)) * 1000)::bigint FROM mine \
         WHERE outcome = 'refused'), 0) AS since_ms",
    )
    .bind(update)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(Tries {
        refused: row.try_get("refused").map_err(sql_error)?,
        unanswered: row.try_get("unanswered").map_err(sql_error)?,
        since_ms: row.try_get("since_ms").map_err(sql_error)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_after_a_refusal_doubles_up_to_five_minutes() {
        let waits: Vec<i64> = [1, 2, 3, 6, 7, 10, 90].map(wait_after).into();
        assert_eq!(
            waits,
            [5_000, 10_000, 20_000, 160_000, 300_000, 300_000, 300_000]
        );
    }
}
