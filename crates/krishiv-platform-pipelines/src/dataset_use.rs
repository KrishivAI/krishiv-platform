// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The daily use of the datasets, counted from the query history.
//!
//! A read is a finished query that names the table among those it read and not among those it wrote, so a dataset's own
//! refresh is no read. A day with a finished query that does not tell what is needed (its tables, or the CPU time of a
//! refresh) counts as not known and never as no use.

use krishiv_platform_api::store_error;
use krishiv_platform_store::restore;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::checks::sql_error;
use crate::pipelines::Pipelines;

/// What [`Pipelines::roll_usage`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rolled {
    /// The days of datasets it wrote.
    pub days: u64,
    /// Workspaces it could not count, by why; the next pass tries them again.
    pub skipped: Vec<(Uuid, String)>,
}

/// Today and yesterday in UTC: a query is recorded a little after its end, so a day is counted again on the next.
///
/// A dataset's reads and refreshes are matched by its full name, the way the history names tables.
const ROLL: &str = "WITH named AS (SELECT d.org_id, d.workspace_id, d.id, \
         c.name || '.' || s.name || '.' || o.name AS full_name \
         FROM pipeline_datasets d \
         JOIN objects o ON o.org_id = d.org_id AND o.workspace_id = d.workspace_id AND o.id = d.table_id \
         JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
         JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
         WHERE d.retired_at IS NULL), \
     told AS (SELECT (q.ended_at AT TIME ZONE 'UTC')::date AS day, q.ended_at, q.cpu_ns, q.tables_read, \
         q.tables_written, q.state = 'finished' AS finished FROM query_history q \
         WHERE q.ended_at >= (date_trunc('day', now() AT TIME ZONE 'UTC') - interval '1 day') AT TIME ZONE 'UTC'), \
     counted AS (SELECT n.org_id, n.workspace_id, n.id, t.day, \
         CASE WHEN bool_and(CASE WHEN n.full_name = ANY (t.tables_written) THEN t.cpu_ns IS NOT NULL \
                 ELSE t.tables_written IS NOT NULL OR NOT t.finished END) THEN \
             coalesce(sum(t.cpu_ns) FILTER (WHERE n.full_name = ANY (t.tables_written)), 0) / 1000000 END AS ms, \
         CASE WHEN bool_and(CASE WHEN NOT t.finished OR n.full_name = ANY (t.tables_written) THEN true \
                 WHEN t.tables_read IS NULL THEN false \
                 ELSE t.tables_written IS NOT NULL OR n.full_name <> ALL (t.tables_read) END) THEN \
             count(*) FILTER (WHERE t.finished AND n.full_name = ANY (t.tables_read) \
                 AND n.full_name <> ALL (t.tables_written)) END AS reads, \
         max(t.ended_at) FILTER (WHERE t.finished AND n.full_name = ANY (t.tables_read) \
             AND n.full_name <> ALL (t.tables_written)) AS last_read_at \
         FROM named n CROSS JOIN told t GROUP BY n.org_id, n.workspace_id, n.id, t.day) \
     INSERT INTO dataset_usage_daily AS u \
         (org_id, workspace_id, dataset_id, day, refresh_compute_ms, reads, last_read_at) \
     SELECT org_id, workspace_id, id, day, ms::bigint, reads, last_read_at FROM counted \
     ON CONFLICT (org_id, workspace_id, dataset_id, day) DO UPDATE SET \
         refresh_compute_ms = excluded.refresh_compute_ms, reads = excluded.reads, \
         last_read_at = excluded.last_read_at \
     WHERE (u.refresh_compute_ms, u.reads, u.last_read_at) IS DISTINCT FROM \
         (excluded.refresh_compute_ms, excluded.reads, excluded.last_read_at)";

impl Pipelines {
    /// Counts the use of every dataset for today and yesterday.
    ///
    /// A workspace that cannot be counted does not keep the others from it. While the install is held after a restore
    /// it counts nothing.
    ///
    /// # Errors
    /// The database cannot be asked which workspaces have datasets.
    pub async fn roll_usage(&self) -> Result<Rolled, ApiError> {
        let mut rolled = Rolled::default();
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(rolled);
        }
        let with_datasets: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT org_id, workspace_id FROM pipeline_datasets \
             WHERE retired_at IS NULL AND table_id IS NOT NULL ORDER BY org_id, workspace_id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws) in with_datasets {
            match self.roll_workspace(org, ws).await {
                Ok(days) => rolled.days += days,
                Err(e) => rolled.skipped.push((ws, e.message().to_owned())),
            }
        }
        Ok(rolled)
    }

    async fn roll_workspace(&self, org: Uuid, ws: Uuid) -> Result<u64, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let done = sqlx::query(ROLL)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(done.rows_affected())
    }
}
