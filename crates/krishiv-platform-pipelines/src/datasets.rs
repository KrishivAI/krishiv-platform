// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of a pipeline's datasets: one id for the life of each, what was last seen of it, and which run holds it.

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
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

/// Records which table `name` fills.
pub(crate) async fn bind_table(
    tx: &mut TenantTx,
    pipeline: Uuid,
    name: &str,
    table: Uuid,
) -> Result<(), ApiError> {
    sqlx::query("UPDATE pipeline_datasets SET table_id = $3 WHERE pipeline_id = $1 AND name = $2")
        .bind(pipeline)
        .bind(name)
        .bind(table)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

/// Keeps the tables that the datasets have now as those of the version that has just become live. A later deploy binds
/// others before its version is live.
pub(crate) async fn now_live(tx: &mut TenantTx, pipeline: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipeline_datasets SET live_table_id = CASE WHEN retired_at IS NULL THEN table_id END \
         WHERE pipeline_id = $1",
    )
    .bind(pipeline)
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

/// Keeps the newest that was seen of a dataset.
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
         last_method = coalesce($5, last_method) WHERE pipeline_id = $1 AND name = $2",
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
        "UPDATE pipeline_datasets SET last_good_refresh_at = NULL \
         WHERE pipeline_id = $1 AND kind = 'streaming_table' AND name = ANY($2::text[])",
    )
    .bind(pipeline)
    .bind(names)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}
