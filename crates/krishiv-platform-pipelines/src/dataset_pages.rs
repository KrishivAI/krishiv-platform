// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! A materialized view or a streaming table by its own name: how it stands, its refreshes and its use.
//!
//! Everything is read from the database, so opening a page never starts a compute. A table that no pipeline fills, one
//! that is not there and one the caller has no right to are all the same: not found.

use std::collections::{BTreeMap, HashMap};

use krishiv_platform_api::page::{decode, encode, filters_of, no_longer_valid};
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PageToken, PipelineId, PipelineUpdateId, PlatformId as _,
    TableId, TagPolicyId,
};
use serde::Serialize;
use serde_json::json;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::checks::{after_of, bad_field, sql_error};
use crate::dataset_state::{Facts, SourceSeen, Standing, standing};
use crate::pipelines::{PageQuery, Pipelines, by_id, searched};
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
    /// The dataset as this pipeline names it: what a run of it alone is asked for with.
    pub dataset: String,
    /// Whether the caller may run the pipeline.
    pub may_run: bool,
}

/// A row filter or a column mask that reached a table the dataset is made from, and blocks its reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetBlock {
    /// The block's id, which its release names.
    #[schema(value_type = String)]
    pub block_id: Uuid,
    /// Since when.
    pub since: String,
    /// The table it reached (`tbl_…`), for a caller who may see that table.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source: Option<String>,
    /// That table's name, `catalog.schema.name`, for a caller who may see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source_name: Option<String>,
    /// The policy (`tgp_…`), for a caller who may see that table; it may be deleted since.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub policy: Option<String>,
    /// Whether the caller may release it: they manage the table it reached.
    pub may_release: bool,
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
    /// Its id in its pipeline, which the release of a block names.
    #[schema(value_type = String)]
    pub dataset_id: Uuid,
    /// What blocks its reads, oldest first. Empty when nothing does.
    pub blocks: Vec<DatasetBlock>,
    /// The pipeline that fills it, for a caller who may read that pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pipeline: Option<DatasetPipeline>,
}

/// A materialized view or a streaming table in the list of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetSummary {
    /// The table it fills (`tbl_…`).
    pub table: String,
    /// `catalog.schema.name`.
    pub full_name: String,
    /// `materialized_view` or `streaming_table`. More words may come.
    pub kind: String,
    /// How it stands, in the words of `get_dataset_state`.
    pub state: String,
    /// Whether a run refreshes it now or is about to.
    pub refreshing: bool,
    /// When its content was last committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_refresh_at: Option<String>,
    /// How that refresh was done, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_method: Option<String>,
    /// The pipeline that fills it, for a caller who may read that pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pipeline: Option<DatasetPipeline>,
    /// Its use, for a caller who manages it or its pipeline.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub usage: Option<DatasetUse>,
}

/// The use of a dataset in the last 30 days, added up over the days that are known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct DatasetUse {
    /// The processor time of its refreshes, in milliseconds. Absent when no day tells it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub refresh_compute_ms: Option<i64>,
    /// How many queries read it. Absent when no day tells it, which is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reads: Option<i64>,
    /// On how many of the days the number of reads is known.
    pub days_known: i64,
    /// When it was last read.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_read_at: Option<String>,
}

/// The query of the list of datasets.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DatasetsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    q: Option<String>,
    kind: Option<String>,
}

/// A dataset of a page of the list, before it is known how it stands.
#[derive(sqlx::FromRow)]
struct Listed {
    id: Uuid,
    table_id: Uuid,
    full_name: String,
    pipeline_id: Uuid,
    pipeline_name: String,
    owner_principal: Uuid,
    takes_runs: bool,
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
    /// Every reason for that, as the engine's codes, the main one first. Empty when the engine gave none.
    pub reasons: Vec<String>,
    /// Why, in the engine's words.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason_text: Option<String>,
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
        let may_run = sees
            && self.may(caller, "write", ws, pipeline.owner).await?
            && takes_runs(&mut tx, pipeline.id).await?;
        let mut facts = stand(&mut tx, &[found.id]).await?;
        let blocks = self.blocks(&mut tx, caller, found.id).await?;
        tx.rollback().await.map_err(store_error)?;
        let (row, stands) = facts
            .remove(&found.id)
            .ok_or_else(|| no_dataset(full_name))?;
        let dataset: String = row.try_get("name").map_err(sql_error)?;
        Ok(DatasetState {
            full_name: full_name.to_owned(),
            kind: row.try_get("kind").map_err(sql_error)?,
            state: stands.state.to_owned(),
            refreshing: stands.refreshing,
            filled: stands.filled,
            last_refresh_at: time(&row, "last_good_us")?,
            last_method: row.try_get("last_method").map_err(sql_error)?,
            seen_at: time(&row, "seen_us")?,
            dataset_id: found.id,
            blocks,
            pipeline: sees.then(|| DatasetPipeline {
                id: PipelineId::from_uuid(pipeline.id).to_string(),
                name: pipeline.name,
                dataset,
                may_run,
            }),
        })
    }

    /// A page of the materialized views and streaming tables whose tables the caller may see, by name.
    ///
    /// The rights are asked after the page is read, so a page can hold fewer than asked for, or none, and name a next
    /// one. Its token holds an id and no name: the last one read may be one the caller may not see.
    ///
    /// # Errors
    /// A filter or a page token that is not valid.
    pub(crate) async fn datasets(
        &self,
        caller: &Caller,
        ws: Uuid,
        query: &DatasetsQuery,
        raw: Option<&str>,
    ) -> Result<Page<DatasetSummary>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let q = query.q.as_deref().map(searched).transpose()?;
        if query
            .kind
            .as_deref()
            .is_some_and(|kind| !["materialized_view", "streaming_table"].contains(&kind))
        {
            return Err(bad_field("kind", "is materialized_view or streaming_table"));
        }
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match query.page_token.as_ref() {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                let id = match key.as_slice() {
                    [serde_json::Value::String(id)] => id.parse::<Uuid>().ok(),
                    _ => None,
                };
                Some(id.ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
            None => None,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let from: Option<String> = match after {
            Some(id) => Some(
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT {FULL_NAME} {NAMED} AND d.id = $1"
                )))
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(sql_error)?
                .ok_or_else(no_longer_valid)?,
            ),
            None => None,
        };
        let mut rows: Vec<Listed> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT * FROM (SELECT d.id, d.table_id, {FULL_NAME} AS full_name, d.pipeline_id, \
             p.name AS pipeline_name, p.owner_principal, {TAKES_RUNS} AS takes_runs {NAMED} AND ($1::text IS NULL OR d.kind = $1)) l \
             WHERE ($2::text IS NULL OR strpos(lower(full_name), lower($2)) > 0) \
             AND ($3::text IS NULL OR (full_name COLLATE \"C\", id) > ($3 COLLATE \"C\", $4::uuid)) \
             ORDER BY full_name COLLATE \"C\", id LIMIT $5"
        )))
        .bind(query.kind.as_deref())
        .bind(q)
        .bind(from)
        .bind(after)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let wanted = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > wanted;
        rows.truncate(wanted);
        let token = rows
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.id)], &filters, now));
        let items = self.summaries(&mut tx, caller, ws, rows).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// The datasets among `rows` whose tables the caller may see, with how each stands.
    async fn summaries(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        rows: Vec<Listed>,
    ) -> Result<Vec<DatasetSummary>, ApiError> {
        // An installation that cannot deploy has none: its list is empty, not refused.
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<String> = rows.iter().map(|row| row.full_name.clone()).collect();
        let rights = self.deploys()?.tables.rights_of(tx, caller, &names).await?;
        // The rights were asked by name: they count only for the same table.
        let seen: Vec<(Listed, TableRights)> = rows
            .into_iter()
            .zip(rights)
            .filter_map(|(row, rights)| {
                let rights = rights.filter(|r| r.table_id == row.table_id)?;
                (rights.browse || rights.select).then_some((row, rights))
            })
            .collect();
        if seen.is_empty() {
            return Ok(Vec::new());
        }
        let reads_all = self.holds(caller, "read", ws).await?;
        let writes_all = self.holds(caller, "write", ws).await?;
        let manages_all = self.holds(caller, "manage", ws).await?;
        let ids: Vec<Uuid> = seen.iter().map(|(row, _)| row.id).collect();
        let mut stands = stand(tx, &ids).await?;
        let mut used = uses(tx, &ids).await?;
        seen.into_iter()
            .filter_map(|(row, rights)| stands.remove(&row.id).map(|s| (row, rights, s)))
            .map(|(row, rights, (facts, standing))| {
                let own = row.owner_principal == caller.principal_id;
                let manages = rights.manage || own || manages_all;
                let dataset: String = facts.try_get("name").map_err(sql_error)?;
                Ok(DatasetSummary {
                    table: TableId::from_uuid(row.table_id).to_string(),
                    kind: facts.try_get("kind").map_err(sql_error)?,
                    state: standing.state.to_owned(),
                    refreshing: standing.refreshing,
                    last_refresh_at: time(&facts, "last_good_us")?,
                    last_method: facts.try_get("last_method").map_err(sql_error)?,
                    pipeline: (own || reads_all).then(|| DatasetPipeline {
                        id: PipelineId::from_uuid(row.pipeline_id).to_string(),
                        name: row.pipeline_name,
                        dataset,
                        may_run: row.takes_runs && (own || writes_all),
                    }),
                    usage: manages.then(|| used.remove(&row.id).unwrap_or_default()),
                    full_name: row.full_name,
                })
            })
            .collect()
    }

    /// The open blocks of the dataset `id`, with the names of the tables the caller may see.
    async fn blocks(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        id: Uuid,
    ) -> Result<Vec<DatasetBlock>, ApiError> {
        let rows: Vec<(Uuid, Uuid, i64, Option<String>, Uuid)> = sqlx::query_as(BLOCKS)
            .bind(id)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
        let tables = &self.deploys()?.tables;
        let mut blocks = Vec::with_capacity(rows.len());
        for (source, policy, since, name, block_id) in rows {
            let mut rights = None;
            if let Some(name) = &name {
                rights = tables.rights(tx, caller, name).await?;
            }
            // The name is looked up again for the rights: they count only for the same table.
            let seen =
                rights.filter(|r| r.table_id == source && (r.browse || r.select || r.manage));
            blocks.push(DatasetBlock {
                block_id,
                since: time_text(since)?,
                source: seen.map(|_| TableId::from_uuid(source).to_string()),
                source_name: seen.and(name),
                policy: seen.map(|_| TagPolicyId::from_uuid(policy).to_string()),
                may_release: seen.is_some_and(|r| r.manage),
            });
        }
        Ok(blocks)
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

/// The name of a dataset's table, `catalog.schema.name`, over [`NAMED`].
const FULL_NAME: &str = "c.name || '.' || s.name || '.' || o.name";

/// Whether the pipeline `p` takes a run: a continuous one and one in the trash refuse it.
const TAKES_RUNS: &str = "(p.mode <> 'continuous' AND p.deleted_at IS NULL)";

async fn takes_runs(tx: &mut TenantTx, pipeline: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {TAKES_RUNS} FROM pipelines p WHERE p.id = $1"
    )))
    .bind(pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// The datasets that fill a table of the catalog now.
const NAMED: &str = "FROM pipeline_datasets d JOIN pipelines p ON p.org_id = d.org_id \
     AND p.workspace_id = d.workspace_id AND p.id = d.pipeline_id JOIN objects o ON o.id = d.table_id \
     JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id WHERE d.retired_at IS NULL \
     AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL";

/// The datasets `$1`, with what their runs say of them. `read_from_us` is when its last good refresh began to read.
///
/// The rows are read from the run's queueing on: `started_at` is when the platform saw the run under way, which can be
/// after the engine read its sources.
const STATE: &str = "SELECT d.id, d.name, d.kind, d.last_method, \
     EXISTS (SELECT 1 FROM jsonb_array_elements(d.policy_block) b WHERE b->>'released_at' IS NULL) AS blocked, \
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
         AND p.id = d.pipeline_id WHERE d.id = ANY($1)";

/// The open blocks of the dataset `$1`: the table, the policy, since when, the table's name while it is there, and the
/// block's id.
const BLOCKS: &str = "SELECT (b->>'source')::uuid, (b->>'policy')::uuid, \
     (extract(epoch FROM (b->>'since')::timestamptz) * 1000000)::bigint, \
     (SELECT c.name || '.' || s.name || '.' || o.name FROM objects o JOIN schemas s ON s.id = o.schema_id \
         JOIN catalogs c ON c.id = s.catalog_id WHERE o.id = (b->>'source')::uuid AND o.deleted_at IS NULL \
         AND s.deleted_at IS NULL AND c.deleted_at IS NULL), (b->>'id')::uuid \
     FROM pipeline_datasets d CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) b \
     WHERE d.id = $1 AND b->>'released_at' IS NULL ORDER BY 3, 1, 2";

/// The refreshes of the dataset `$1`.
const REFRESHES: &str = "SELECT r.update_id, r.state, r.method, r.reason, r.reasons, r.reason_text, r.error_class, \
     (extract(epoch FROM u.queued_at) * 1000000)::bigint AS queued_us, \
     (extract(epoch FROM r.started_at) * 1000000)::bigint AS started_us, \
     (extract(epoch FROM r.committed_at) * 1000000)::bigint AS committed_us, \
     (extract(epoch FROM r.ended_at) * 1000000)::bigint AS ended_us \
     FROM table_refreshes r JOIN updates u ON u.org_id = r.org_id AND u.workspace_id = r.workspace_id \
     AND u.id = r.update_id WHERE r.dataset_id = $1";

/// How each of the datasets `ids` stands, with its row of [`STATE`].
async fn stand(
    tx: &mut TenantTx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (PgRow, Standing)>, ApiError> {
    let rows = sqlx::query(STATE)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
    let mut sources = sources(tx, ids).await?;
    let now_us = jiff::Timestamp::now().as_microsecond();
    let mut stands = HashMap::with_capacity(rows.len());
    for row in rows {
        let id: Uuid = row.try_get("id").map_err(sql_error)?;
        let last: Option<String> = row.try_get("last").map_err(sql_error)?;
        let standing = standing(&Facts {
            blocked: row.try_get("blocked").map_err(sql_error)?,
            last: last.as_deref(),
            running: row.try_get("running").map_err(sql_error)?,
            paused: row.try_get("paused").map_err(sql_error)?,
            last_good_us: row.try_get("last_good_us").map_err(sql_error)?,
            read_from_us: row.try_get("read_from_us").map_err(sql_error)?,
            sources: sources.remove(&id).unwrap_or_default(),
            // The engine does not tell how far a stream is behind.
            lag_us: None,
            now_us,
        });
        stands.insert(id, (row, standing));
    }
    Ok(stands)
}

/// What is known of the sources that each of the datasets reads now. Commits on a branch do not change what it reads.
async fn sources(
    tx: &mut TenantTx,
    datasets: &[Uuid],
) -> Result<BTreeMap<Uuid, Vec<SourceSeen>>, ApiError> {
    let rows: Vec<(Uuid, Option<Uuid>, Option<i64>)> = sqlx::query_as(
        "SELECT s.dataset_id, s.source_table_id, \
         (SELECT (extract(epoch FROM max(c.at)) * 1000000)::bigint FROM commit_log c \
         WHERE c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.table_id = s.source_table_id \
         AND c.branch_id IS NULL) FROM dataset_sources s WHERE s.dataset_id = ANY($1) AND NOT s.indirect \
         AND s.retired_at IS NULL",
    )
    .bind(datasets)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let mut sources: BTreeMap<Uuid, Vec<SourceSeen>> = BTreeMap::new();
    for (dataset, table, commit) in rows {
        sources.entry(dataset).or_default().push(match table {
            Some(_) => SourceSeen::Commit(commit),
            None => SourceSeen::Outside,
        });
    }
    Ok(sources)
}

/// The use of each of the datasets in the last 30 days. One that no day tells of has no entry.
async fn uses(tx: &mut TenantTx, datasets: &[Uuid]) -> Result<HashMap<Uuid, DatasetUse>, ApiError> {
    let rows = sqlx::query(
        "SELECT dataset_id, sum(refresh_compute_ms)::bigint AS compute, sum(reads)::bigint AS reads, \
         count(reads) AS known, (extract(epoch FROM max(last_read_at)) * 1000000)::bigint AS last_read_us \
         FROM dataset_usage_daily WHERE dataset_id = ANY($1) \
         AND day > (now() AT TIME ZONE 'UTC')::date - $2::integer GROUP BY dataset_id",
    )
    .bind(datasets)
    .bind(LISTED_DAYS)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    rows.iter()
        .map(|row| {
            let usage = DatasetUse {
                refresh_compute_ms: row.try_get("compute").map_err(sql_error)?,
                reads: row.try_get("reads").map_err(sql_error)?,
                days_known: row.try_get("known").map_err(sql_error)?,
                last_read_at: time(row, "last_read_us")?,
            };
            Ok((row.try_get("dataset_id").map_err(sql_error)?, usage))
        })
        .collect()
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
        reasons: row.try_get("reasons").map_err(sql_error)?,
        reason_text: row.try_get("reason_text").map_err(sql_error)?,
        error_class: row.try_get("error_class").map_err(sql_error)?,
    })
}
