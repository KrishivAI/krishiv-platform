// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! A materialized view or a streaming table by its own name: how it stands, its refreshes and its use.
//!
//! Everything is read from the database, so opening a page never starts a compute. A table that no pipeline fills, one
//! that is not there and one the caller has no right to are all the same: not found.

use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PipelineId, PipelineUpdateId, PlatformId as _,
};
use serde::Serialize;
use serde_json::json;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::checks::{after_of, bad_field, sql_error};
use crate::dataset_state::{Facts, SourceSeen, standing};
use crate::pipelines::{PageQuery, Pipelines, by_id};
use crate::runs::time;
use crate::seams::TableRights;

/// The refreshes of the last days that are listed.
const LISTED_DAYS: i32 = 30;

/// The most days of use one answer holds.
const MOST_DAYS: u32 = 90;

/// A pipeline as a dataset names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetPipeline {
    /// `pl_…`.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// The AUTO CDC flow that fills a streaming table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetAutoCdc {
    /// 1: one row for each key. 2: a row for each version of a key.
    pub scd_type: i16,
    /// The columns that make a row's key, if the engine named them.
    pub keys: Vec<String>,
    /// What orders the changes of a key, as SQL, if the engine said it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sequence_by: Option<String>,
    /// The columns of the table that the engine fills for itself.
    pub system_columns: Vec<String>,
}

impl DatasetAutoCdc {
    fn new(scd_type: i16, keys: Option<Vec<String>>, sequence_by: Option<String>) -> Self {
        let columns: &[&str] = if scd_type == 2 {
            &["__START_AT", "__END_AT", "__spark_autocdc_metadata"]
        } else {
            &["__spark_autocdc_metadata"]
        };
        Self {
            scd_type,
            keys: keys.unwrap_or_default(),
            sequence_by,
            system_columns: columns.iter().map(|&column| column.to_owned()).collect(),
        }
    }
}

/// How a materialized view or a streaming table stands, as the platform last saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetState {
    /// `catalog.schema.name`, as it was asked for.
    pub full_name: String,
    /// `materialized_view` or `streaming_table`. More words may come.
    pub kind: String,
    /// `fresh`, `stale`, `refreshing`, `failed`, `paused`, `not_filled`, `blocked_by_policy`, `loaded` (it reads a
    /// source whose changes the platform does not see) or `unknown`. More words may come.
    pub state: String,
    /// Whether a run refreshes it now or is about to.
    pub refreshing: bool,
    /// Whether a refresh has filled it.
    pub filled: bool,
    /// When its content was last committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_refresh_at: Option<String>,
    /// How that refresh was done, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_method: Option<String>,
    /// When a run last told the platform about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub seen_at: Option<String>,
    /// How AUTO CDC fills it; absent for a dataset without such a flow.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub auto_cdc: Option<DatasetAutoCdc>,
    /// The pipeline that fills it, for a caller who may read that pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pipeline: Option<DatasetPipeline>,
}

/// What one run did with the dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetRefreshEntry {
    /// The run's id, `plu_…`.
    pub id: String,
    /// `queued`, `running`, `completed`, `failed`, `skipped`, `cancelled` or `not_selected`. More words may come.
    pub state: String,
    /// When the run was asked for.
    pub queued_at: String,
    /// When the refresh began.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub started_at: Option<String>,
    /// When its new content was committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub committed_at: Option<String>,
    /// When it was over.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub ended_at: Option<String>,
    /// How the engine refreshed it, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub method: Option<String>,
    /// Why it was refreshed that way, as the engine's code.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason: Option<String>,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error_class: Option<String>,
}

/// One day of use. A day without an entry is one the platform knows nothing of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetUsageDay {
    /// The day in UTC, `YYYY-MM-DD`.
    pub day: String,
    /// The processor time of its refreshes, in milliseconds. Absent when it is not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub refresh_compute_ms: Option<i64>,
    /// How many queries read it, its own refreshes left out. Absent when it is not known, which is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reads: Option<i64>,
    /// When it was last read that day.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_read_at: Option<String>,
}

/// The use of a dataset over the last days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetUsage {
    /// How many days were asked for, today included.
    pub days: u32,
    /// The days that are known, oldest first.
    pub usage: Vec<DatasetUsageDay>,
}

/// The query of the use of a dataset.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UsageQuery {
    pub(crate) days: Option<u32>,
}

fn no_dataset(full_name: &str) -> ApiError {
    ApiError::new(
        ErrorCode::NotFound,
        format!("There is no materialized view or streaming table {full_name}."),
    )
}

/// A dataset a caller asked for by name.
struct Found {
    id: Uuid,
    pipeline_id: Uuid,
    rights: TableRights,
}

impl Pipelines {
    /// The dataset `full_name`, if the caller sees its table and a pipeline fills it.
    async fn found(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        full_name: &str,
    ) -> Result<Found, ApiError> {
        let rights = self
            .deploys()?
            .tables
            .rights(tx, caller, full_name)
            .await?
            .ok_or_else(|| no_dataset(full_name))?;
        let (id, pipeline_id): (Uuid, Uuid) = sqlx::query_as(
            "SELECT id, pipeline_id FROM pipeline_datasets WHERE table_id = $1 AND retired_at IS NULL",
        )
        .bind(rights.table_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| no_dataset(full_name))?;
        Ok(Found {
            id,
            pipeline_id,
            rights,
        })
    }

    /// How the dataset `full_name` stands.
    ///
    /// # Errors
    /// Not found without `SELECT` or `BROWSE` on it.
    pub(crate) async fn dataset_state(
        &self,
        caller: &Caller,
        ws: Uuid,
        full_name: &str,
    ) -> Result<DatasetState, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.found(&mut tx, caller, full_name).await?;
        if !(found.rights.select || found.rights.browse) {
            return Err(no_dataset(full_name));
        }
        let pipeline = by_id(&mut tx, found.pipeline_id).await?;
        let sees = self.may(caller, "read", ws, pipeline.owner).await?;
        let row = sqlx::query(STATE)
            .bind(found.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)?;
        let sources = sources(&mut tx, found.id).await?;
        tx.rollback().await.map_err(store_error)?;
        let last: Option<String> = row.try_get("last").map_err(sql_error)?;
        let stands = standing(&Facts {
            blocked: row.try_get("blocked").map_err(sql_error)?,
            last: last.as_deref(),
            running: row.try_get("running").map_err(sql_error)?,
            paused: row.try_get("paused").map_err(sql_error)?,
            last_good_us: row.try_get("last_good_us").map_err(sql_error)?,
            read_from_us: row.try_get("read_from_us").map_err(sql_error)?,
            sources,
            // The engine does not tell how far a stream is behind.
            lag_us: None,
            now_us: jiff::Timestamp::now().as_microsecond(),
        });
        let scd_type: Option<i16> = row.try_get("auto_cdc_type").map_err(sql_error)?;
        let keys = row.try_get("auto_cdc_keys").map_err(sql_error)?;
        let sequence_by = row.try_get("auto_cdc_sequence").map_err(sql_error)?;
        Ok(DatasetState {
            full_name: full_name.to_owned(),
            kind: row.try_get("kind").map_err(sql_error)?,
            state: stands.state.to_owned(),
            refreshing: stands.refreshing,
            filled: stands.filled,
            last_refresh_at: time(&row, "last_good_us")?,
            last_method: row.try_get("last_method").map_err(sql_error)?,
            seen_at: time(&row, "seen_us")?,
            auto_cdc: scd_type.map(|scd_type| DatasetAutoCdc::new(scd_type, keys, sequence_by)),
            pipeline: sees.then(|| DatasetPipeline {
                id: PipelineId::from_uuid(pipeline.id).to_string(),
                name: pipeline.name,
            }),
        })
    }

    /// A page of the dataset's refreshes of the last 30 days, newest first.
    ///
    /// # Errors
    /// Not found without `SELECT` on it; a page token of another list.
    pub(crate) async fn dataset_refreshes(
        &self,
        caller: &Caller,
        ws: Uuid,
        full_name: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<DatasetRefreshEntry>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match query.page_token.as_ref() {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(
                    after_of(key.as_slice())
                        .ok_or_else(|| bad_field("page_token", "is not valid"))?,
                )
            }
            None => None,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.readable_dataset(&mut tx, caller, full_name).await?;
        let mut rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{REFRESHES} AND u.queued_at > now() - $2 * interval '1 day' AND ($3::bigint IS NULL OR \
             (u.queued_at, u.id) < (timestamptz 'epoch' + $3 * interval '1 microsecond', $4)) \
             ORDER BY u.queued_at DESC, u.id DESC LIMIT $5"
        )))
        .bind(found.id)
        .bind(LISTED_DAYS)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let wanted = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > wanted;
        rows.truncate(wanted);
        let items = rows.iter().map(refresh).collect::<Result<Vec<_>, _>>()?;
        match rows.last() {
            Some(last) if more => {
                let at: i64 = last.try_get("queued_us").map_err(sql_error)?;
                let id: Uuid = last.try_get("update_id").map_err(sql_error)?;
                let token = encode(vec![json!(at), json!(id)], &filters, now);
                Ok(Page::with_next(items, token))
            }
            _ => Ok(Page::last(items)),
        }
    }

    /// What the run `update` did with the dataset.
    ///
    /// # Errors
    /// Not found without `SELECT` on it, or when that run did not have the dataset.
    pub(crate) async fn dataset_refresh(
        &self,
        caller: &Caller,
        ws: Uuid,
        full_name: &str,
        update: &str,
    ) -> Result<DatasetRefreshEntry, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.readable_dataset(&mut tx, caller, full_name).await?;
        let none = || {
            ApiError::new(
                ErrorCode::NotFound,
                format!("There is no refresh {update} of {full_name}."),
            )
        };
        let id = update.parse::<PipelineUpdateId>().map_err(|_| none())?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!("{REFRESHES} AND u.id = $2")))
            .bind(found.id)
            .bind(id.as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        refresh(&row.ok_or_else(none)?)
    }

    /// The use of the dataset over the last days.
    ///
    /// # Errors
    /// Not found unless the caller manages the table or its pipeline; a number of days that is not 1 to 90.
    pub(crate) async fn dataset_usage(
        &self,
        caller: &Caller,
        ws: Uuid,
        full_name: &str,
        query: &UsageQuery,
    ) -> Result<DatasetUsage, ApiError> {
        let days = query.days.unwrap_or(30);
        if !(1..=MOST_DAYS).contains(&days) {
            return Err(bad_field("days", "is a number from 1 to 90"));
        }
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.found(&mut tx, caller, full_name).await?;
        if !found.rights.manage {
            let pipeline = by_id(&mut tx, found.pipeline_id).await?;
            if !self.may(caller, "manage", ws, pipeline.owner).await? {
                return Err(no_dataset(full_name));
            }
        }
        let rows = sqlx::query(
            "SELECT day::text AS day, refresh_compute_ms, reads, \
             (extract(epoch FROM last_read_at) * 1000000)::bigint AS last_read_us FROM dataset_usage_daily \
             WHERE dataset_id = $1 AND day > (now() AT TIME ZONE 'UTC')::date - $2::integer ORDER BY day",
        )
        .bind(found.id)
        .bind(i32::try_from(days).unwrap_or(1))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let usage = rows
            .iter()
            .map(|row| {
                Ok(DatasetUsageDay {
                    day: row.try_get("day").map_err(sql_error)?,
                    refresh_compute_ms: row.try_get("refresh_compute_ms").map_err(sql_error)?,
                    reads: row.try_get("reads").map_err(sql_error)?,
                    last_read_at: time(row, "last_read_us")?,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(DatasetUsage { days, usage })
    }

    /// The dataset, for a caller with `SELECT` on it.
    async fn readable_dataset(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        full_name: &str,
    ) -> Result<Found, ApiError> {
        let found = self.found(tx, caller, full_name).await?;
        if found.rights.select {
            Ok(found)
        } else {
            Err(no_dataset(full_name))
        }
    }
}

/// The dataset `$1`, with what its runs say of it. `read_from_us` is when its last good refresh began to read.
///
/// The rows are read from the run's queueing on: `started_at` is when the platform saw the run under way, which can be
/// after the engine read its sources.
const STATE: &str = "SELECT d.kind, d.last_method, d.auto_cdc_type, d.auto_cdc_keys, \
     d.auto_cdc_sequence, jsonb_array_length(d.policy_block) > 0 AS blocked, \
     p.engine_state IS NOT DISTINCT FROM 'paused' AS paused, \
     (extract(epoch FROM d.last_good_refresh_at) * 1000000)::bigint AS last_good_us, \
     (extract(epoch FROM d.state_seen_at) * 1000000)::bigint AS seen_us, \
     EXISTS (SELECT 1 FROM table_refreshes r JOIN updates u ON u.org_id = r.org_id \
         AND u.workspace_id = r.workspace_id AND u.id = r.update_id WHERE r.dataset_id = d.id \
         AND u.ended_at IS NULL AND r.state IN ('queued', 'running')) AS running, \
     coalesce((SELECT r.state FROM table_refreshes r JOIN updates u ON u.org_id = r.org_id \
         AND u.workspace_id = r.workspace_id AND u.id = r.update_id WHERE r.dataset_id = d.id \
         AND r.state IN ('completed', 'failed') ORDER BY u.queued_at DESC, u.id DESC LIMIT 1), d.state) AS last, \
     (SELECT (extract(epoch FROM u.queued_at) * 1000000)::bigint \
         FROM table_refreshes r JOIN updates u ON u.org_id = r.org_id AND u.workspace_id = r.workspace_id \
         AND u.id = r.update_id WHERE r.dataset_id = d.id AND r.committed_at IS NOT NULL \
         ORDER BY r.committed_at DESC LIMIT 1) AS read_from_us \
     FROM pipeline_datasets d JOIN pipelines p ON p.org_id = d.org_id AND p.workspace_id = d.workspace_id \
         AND p.id = d.pipeline_id WHERE d.id = $1";

/// The refreshes of the dataset `$1`.
const REFRESHES: &str = "SELECT r.update_id, r.state, r.method, r.reason, r.error_class, \
     (extract(epoch FROM u.queued_at) * 1000000)::bigint AS queued_us, \
     (extract(epoch FROM r.started_at) * 1000000)::bigint AS started_us, \
     (extract(epoch FROM r.committed_at) * 1000000)::bigint AS committed_us, \
     (extract(epoch FROM r.ended_at) * 1000000)::bigint AS ended_us \
     FROM table_refreshes r JOIN updates u ON u.org_id = r.org_id AND u.workspace_id = r.workspace_id \
     AND u.id = r.update_id WHERE r.dataset_id = $1";

/// What is known of the sources the dataset reads now. Commits on a branch do not change what it reads.
async fn sources(tx: &mut TenantTx, dataset: Uuid) -> Result<Vec<SourceSeen>, ApiError> {
    let rows: Vec<(Option<Uuid>, Option<i64>)> = sqlx::query_as(
        "SELECT s.source_table_id, (SELECT (extract(epoch FROM max(c.at)) * 1000000)::bigint FROM commit_log c \
         WHERE c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.table_id = s.source_table_id \
         AND c.branch_id IS NULL) FROM dataset_sources s WHERE s.dataset_id = $1 AND s.retired_at IS NULL",
    )
    .bind(dataset)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(rows
        .into_iter()
        .map(|(table, commit)| match table {
            Some(_) => SourceSeen::Commit(commit),
            None => SourceSeen::Outside,
        })
        .collect())
}

fn refresh(row: &PgRow) -> Result<DatasetRefreshEntry, ApiError> {
    let id: Uuid = row.try_get("update_id").map_err(sql_error)?;
    Ok(DatasetRefreshEntry {
        id: PipelineUpdateId::from_uuid(id).to_string(),
        state: row.try_get("state").map_err(sql_error)?,
        queued_at: time_text(row.try_get("queued_us").map_err(sql_error)?)?,
        started_at: time(row, "started_us")?,
        committed_at: time(row, "committed_us")?,
        ended_at: time(row, "ended_us")?,
        method: row.try_get("method").map_err(sql_error)?,
        reason: row.try_get("reason").map_err(sql_error)?,
        error_class: row.try_get("error_class").map_err(sql_error)?,
    })
}
