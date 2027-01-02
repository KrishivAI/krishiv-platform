// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of a pipeline's datasets: one id for the life of each, what was last seen of it, and which run holds it.

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::checks::sql_error;
use crate::run_state::runs;
use crate::seams::{DatasetKind, Member, Subject};

const fn word(kind: DatasetKind) -> &'static str {
    match kind {
        DatasetKind::MaterializedView => "materialized_view",
        DatasetKind::StreamingTable => "streaming_table",
        DatasetKind::Sink => "sink",
        DatasetKind::TemporaryView => "temporary_view",
    }
}

/// Writes a row for each dataset that a run fills. One that comes back has the id it had, and one whose sources were
/// recorded before it had a row takes the id of those.
///
/// It goes before the rows of the sources, which take their dataset ids from here.
pub(crate) async fn write_datasets(
    tx: &mut TenantTx,
    subject: &Subject,
    members: &[Member],
) -> Result<(), ApiError> {
    for member in members.iter().filter(|member| runs(member)) {
        sqlx::query(
            "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id) \
             SELECT $1, $2, coalesce(old.dataset_id, $3), $4, $5, $6, old.target_table_id FROM (SELECT 1) AS one \
             LEFT JOIN LATERAL (SELECT s.dataset_id, s.target_table_id FROM dataset_sources s \
             WHERE s.pipeline_id = $4 AND s.dataset_name = $5 \
             ORDER BY s.retired_at DESC NULLS FIRST, s.target_table_id IS NULL, s.id LIMIT 1) AS old ON true \
             ON CONFLICT (org_id, workspace_id, pipeline_id, name) DO UPDATE SET kind = excluded.kind, \
             table_id = coalesce(pipeline_datasets.table_id, excluded.table_id), retired_at = NULL",
        )
        .bind(subject.org_id)
        .bind(subject.workspace_id)
        .bind(Uuid::now_v7())
        .bind(subject.pipeline_id)
        .bind(&member.name)
        .bind(word(member.kind))
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    }
    Ok(())
}

/// Records which table `name` fills. The one it filled before keeps its rows, so a policy's block holds on it too.
pub(crate) async fn bind_table(
    tx: &mut TenantTx,
    pipeline: Uuid,
    name: &str,
    table: Uuid,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipeline_datasets SET table_id = $3, former_table_ids = CASE \
         WHEN table_id IS NULL OR table_id = $3 OR table_id = ANY(former_table_ids) THEN former_table_ids \
         ELSE former_table_ids || table_id END \
         WHERE pipeline_id = $1 AND name = $2",
    )
        .bind(pipeline)
        .bind(name)
        .bind(table)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

/// Marks the datasets that the version now live no longer has.
pub(crate) async fn retire(
    tx: &mut TenantTx,
    pipeline: Uuid,
    live: &[Member],
) -> Result<(), ApiError> {
    let names: Vec<&str> = live
        .iter()
        .filter(|member| runs(member))
        .map(|member| member.name.as_str())
        .collect();
    sqlx::query(
        "UPDATE pipeline_datasets SET retired_at = now() \
         WHERE pipeline_id = $1 AND retired_at IS NULL AND name <> ALL($2::text[])",
    )
    .bind(pipeline)
    .bind(&names)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// Whether a run other than `run` holds one of the datasets `names`.
pub(crate) async fn held_by_another(
    tx: &mut TenantTx,
    pipeline: Uuid,
    run: Uuid,
    names: &[&str],
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM dataset_holds h JOIN pipeline_datasets d ON d.org_id = h.org_id \
         AND d.workspace_id = h.workspace_id AND d.id = h.dataset_id \
         WHERE d.pipeline_id = $1 AND d.name = ANY($3::text[]) AND h.update_id <> $2)",
    )
    .bind(pipeline)
    .bind(run)
    .bind(names)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Lets `run` hold the datasets `names`, and no others. The caller has the pipeline's row locked, and has asked
/// [`held_by_another`].
pub(crate) async fn take_holds(
    tx: &mut TenantTx,
    pipeline: Uuid,
    run: Uuid,
    names: &[&str],
) -> Result<(), ApiError> {
    release_holds(tx, run).await?;
    sqlx::query(
        "INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) \
         SELECT org_id, workspace_id, id, $2 FROM pipeline_datasets \
         WHERE pipeline_id = $1 AND name = ANY($3::text[])",
    )
    .bind(pipeline)
    .bind(run)
    .bind(names)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// The class of the refusal of a run that fills a blocked dataset.
pub(crate) const BLOCKED: &str = "KRISHIV_PIPELINE_DATASET_BLOCKED";

/// Refuses when a policy's block on one of the datasets `names` is not released: a new filter or mask reaches what it
/// reads, and nobody has decided yet that its rows may be made and read without it.
pub(crate) async fn unblocked(
    tx: &mut TenantTx,
    pipeline: Uuid,
    names: &[&str],
) -> Result<(), ApiError> {
    let blocked: Option<String> = sqlx::query_scalar(
        "SELECT d.name FROM pipeline_datasets d WHERE d.pipeline_id = $1 AND d.name = ANY($2::text[]) \
         AND EXISTS (SELECT 1 FROM jsonb_array_elements(d.policy_block) b WHERE b->>'released_at' IS NULL) \
         ORDER BY d.name LIMIT 1",
    )
    .bind(pipeline)
    .bind(names)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(name) = blocked else { return Ok(()) };
    Err(ApiError::new(
        ErrorCode::Conflict,
        format!("`{name}` is blocked: a new row filter or column mask reaches a table it reads."),
    )
    .with_class(BLOCKED, None)
    .with_hint("Someone who manages that table can release the block."))
}

/// Whether a policy blocked a dataset that `run` holds since it took its hold, released again or not, or blocks one now.
/// The rows of the datasets stay locked until `tx` ends, so none is blocked before the run's commit is made.
pub(crate) async fn blocked_since(tx: &mut TenantTx, run: Uuid) -> Result<bool, ApiError> {
    let held: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM pipeline_datasets WHERE id IN (SELECT dataset_id FROM dataset_holds WHERE update_id = $1) \
         ORDER BY id FOR SHARE",
    )
    .bind(run)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let ids: Vec<Uuid> = held.into_iter().map(|d| d.0).collect();
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pipeline_datasets d JOIN dataset_holds h ON h.dataset_id = d.id \
         CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) b \
         WHERE d.id = ANY($1) AND h.update_id = $2 \
           AND (b->>'released_at' IS NULL OR (b->>'since')::timestamptz >= h.held_at))",
    )
    .bind(&ids)
    .bind(run)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Ends what `run` holds. Only once the engine's run is known to be over: until then it may still commit.
pub(crate) async fn release_holds(tx: &mut TenantTx, run: Uuid) -> Result<(), ApiError> {
    sqlx::query("DELETE FROM dataset_holds WHERE update_id = $1")
        .bind(run)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

/// What was seen of a dataset in a run.
pub(crate) struct Seen<'a> {
    pub(crate) name: &'a str,
    pub(crate) state: &'a str,
    /// When its rows were committed, in microseconds since 1970.
    pub(crate) committed_us: Option<i64>,
    pub(crate) method: Option<&'a str>,
}

/// Keeps the newest that was seen of a dataset. `last_method` is how the last good refresh was done, so it changes only
/// with a commit, and then also to nothing.
pub(crate) async fn saw(
    tx: &mut TenantTx,
    pipeline: Uuid,
    seen: &Seen<'_>,
) -> Result<(), ApiError> {
    // GREATEST leaves out what is NULL.
    sqlx::query(
        "UPDATE pipeline_datasets SET state = $3, state_seen_at = now(), \
         last_good_refresh_at = greatest(last_good_refresh_at, \
         timestamptz 'epoch' + $4::bigint * interval '1 microsecond'), \
         last_method = CASE WHEN timestamptz 'epoch' + $4::bigint * interval '1 microsecond' \
         >= coalesce(last_good_refresh_at, '-infinity') THEN $5 ELSE last_method END \
         WHERE pipeline_id = $1 AND name = $2",
    )
    .bind(pipeline)
    .bind(seen.name)
    .bind(seen.state)
    .bind(seen.committed_us)
    .bind(seen.method)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// Records that a full refresh empties the streaming tables among `names`: they have no rows until a run fills them.
/// A materialized view keeps its old rows until the new ones are committed.
pub(crate) async fn emptied(
    tx: &mut TenantTx,
    pipeline: Uuid,
    names: &[String],
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipeline_datasets SET last_good_refresh_at = NULL, last_method = NULL \
         WHERE pipeline_id = $1 AND kind = 'streaming_table' AND name = ANY($2::text[])",
    )
    .bind(pipeline)
    .bind(names)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}
