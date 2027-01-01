// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether something reads tables of a workspace at a snapshot that is stored nowhere.

use sqlx::PgConnection;

/// Whether the workspace of the transaction has a materialized view or a pipeline with a dataset. Each reads its
/// sources from the snapshot it read last, and no row names that snapshot, so none of the workspace's may go.
///
/// A view in the trash counts, and a pipeline for 7 days after it was deleted: both can come back.
///
/// # Errors
/// The store failed.
pub async fn view_reads(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM objects WHERE kind = 'materialized_view') \
             OR EXISTS (SELECT 1 FROM pipeline_datasets d \
                 JOIN pipelines p ON p.org_id = d.org_id AND p.workspace_id = d.workspace_id AND p.id = d.pipeline_id \
                 WHERE d.retired_at IS NULL AND d.kind <> 'temporary_view' \
                   AND (p.deleted_at IS NULL OR p.deleted_at > now() - interval '7 days'))",
    )
    .fetch_one(conn)
    .await
}
