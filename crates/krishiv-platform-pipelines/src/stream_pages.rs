// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Reading the streams of pipelines: how each table that is read from a database stands, and what happened to it.
//!
//! Everything comes from the platform's record, so a page reaches neither the source nor the engine. A stream is shown
//! to whoever may read its pipeline and see its target: a person who may not change the pipeline needs a right on the
//! table. Any other stream is not found.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, IngestStreamId, Page, PageSize, PageToken, PipelineId,
    PipelineUpdateId, PlatformId as _, ResyncRequestId, TableId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::api::PipelinePrincipal;
use crate::checks::{after_of, bad_field, internal, principal, sql_error};
use crate::deploy::subject_of;
use crate::pipelines::{PageQuery, Pipelines, Row, Which, find};
use crate::runs::time;

/// A table whose changes a pipeline reads from a database, and how far it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct IngestStream {
    /// `ist_…`.
    pub id: String,
    /// The pipeline that reads it.
    pub pipeline_id: String,
    /// The connection it is read through.
    pub connection_id: String,
    /// The table in the source, as `schema.table`.
    pub source_object: String,
    /// The dataset it is written to.
    pub target_table: String,
    /// The id of that table; `null` before the first run made it.
    pub target_table_id: Option<String>,
    /// `snapshot_then_changes`, or `changes` without a first copy.
    pub mode: String,
    /// `pending`, `snapshotting`, `streaming`, `paused`, `degraded`, `failed`, `resync_pending`, `resyncing` or
    /// `removed`. More words may come.
    pub state: String,
    /// The position in the source's log that it has taken in, as the source writes it. For people only.
    pub position: Option<String>,
    /// When its newest change was written to the target.
    pub last_commit_at: Option<String>,
    /// How old the newest change is that it has taken in, in seconds.
    pub lag_seconds: Option<i64>,
    /// How much of the source's log it has still to take in, in bytes.
    pub lag_bytes: Option<i64>,
    /// The rows of the first copy that are written.
    pub rows_copied: i64,
    /// The rows that the first copy has, as the source estimates them.
    pub rows_total: Option<i64>,
    /// Why it stopped or has trouble.
    pub last_error: Option<IngestError>,
    /// The sync again that somebody confirmed and that is not over.
    pub pending_resync_id: Option<String>,
    /// When something here changed last.
    pub updated_at: String,
}

/// Why a stream stopped. The source's own message is never kept, as it can quote a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct IngestError {
    /// The error class.
    pub class: String,
    /// The source's SQLSTATE.
    pub sqlstate: Option<String>,
    /// The constraint it concerns.
    pub constraint: Option<String>,
    /// The table it concerns.
    pub table: Option<String>,
}

/// Something that happened to a stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub(crate) struct IngestEvent {
    /// Its number in the stream, from 1.
    pub seq: i64,
    /// When it happened.
    pub at: String,
    /// What happened: `created`, `state`, `detached` or `unpublished`. More words may come.
    pub kind: String,
    /// The state before it.
    pub before: Option<String>,
    /// The state after it.
    pub after: Option<String>,
    /// Who did it; `null` when the platform or the engine did.
    pub actor: Option<PipelinePrincipal>,
    /// The run it happened in.
    pub update_id: Option<String>,
}

/// The query of the list of streams.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    pipeline_id: Option<String>,
    state: Option<String>,
}

/// The longest state that a filter may name.
const LONGEST_STATE: usize = 64;

const STREAM_SELECT: &str = "SELECT s.id, s.owner_id, s.connection_id, s.source_object, s.target_table, s.target_table_id, s.mode, s.state, \
     s.position_display, (extract(epoch FROM s.position_commit) * 1000000)::bigint AS commit_us, s.lag_seconds, \
     s.lag_bytes, s.rows_copied, s.rows_total, s.last_error_class, s.last_error_sqlstate, s.last_error_constraint, \
     s.last_error_table, (SELECT r.id FROM resync_requests r WHERE r.org_id = s.org_id \
     AND r.workspace_id = s.workspace_id AND r.stream_id = s.id AND r.state IN ('confirmed', 'running')) AS resync_id, \
     (extract(epoch FROM s.updated_at) * 1000000)::bigint AS updated_us, \
     (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_us \
     FROM ingest_streams s JOIN pipelines p ON p.org_id = s.org_id AND p.workspace_id = s.workspace_id \
     AND p.id = s.owner_id";

fn shown(row: &PgRow) -> Result<IngestStream, ApiError> {
    let updated: i64 = row.try_get("updated_us").map_err(sql_error)?;
    let commit = time(row, "commit_us")?;
    let read = || -> Result<IngestStream, sqlx::Error> {
        let id: Uuid = row.try_get("id")?;
        let pipeline: Uuid = row.try_get("owner_id")?;
        let connection: Uuid = row.try_get("connection_id")?;
        let table: Option<Uuid> = row.try_get("target_table_id")?;
        let resync: Option<Uuid> = row.try_get("resync_id")?;
        let class: Option<String> = row.try_get("last_error_class")?;
        let last_error = match class {
            Some(class) => Some(IngestError {
                class,
                sqlstate: row.try_get("last_error_sqlstate")?,
                constraint: row.try_get("last_error_constraint")?,
                table: row.try_get("last_error_table")?,
            }),
            None => None,
        };
        Ok(IngestStream {
            id: IngestStreamId::from_uuid(id).to_string(),
            pipeline_id: PipelineId::from_uuid(pipeline).to_string(),
            connection_id: ConnectionId::from_uuid(connection).to_string(),
            source_object: row.try_get("source_object")?,
            target_table: row.try_get("target_table")?,
            target_table_id: table.map(|id| TableId::from_uuid(id).to_string()),
            mode: row.try_get("mode")?,
            state: row.try_get("state")?,
            position: row.try_get("position_display")?,
            last_commit_at: commit,
            lag_seconds: row.try_get("lag_seconds")?,
            lag_bytes: row.try_get("lag_bytes")?,
            rows_copied: row.try_get("rows_copied")?,
            rows_total: row.try_get("rows_total")?,
            last_error,
            pending_resync_id: resync.map(|id| ResyncRequestId::from_uuid(id).to_string()),
            updated_at: String::new(),
        })
    };
    let mut stream = read().map_err(sql_error)?;
    stream.updated_at = time_text(updated)?;
    Ok(stream)
}

/// The stream `id` as a caller is shown it.
pub(crate) async fn stream_by_id(tx: &mut TenantTx, id: Uuid) -> Result<IngestStream, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{STREAM_SELECT} WHERE s.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    shown(&row)
}

/// The place of an event in the list: its number.
fn number_of(key: &[Value]) -> Option<i64> {
    match key {
        [Value::Number(seq)] => seq.as_i64().filter(|seq| *seq > 0),
        _ => None,
    }
}

impl Pipelines {
    /// Which of `targets`, datasets of `row`, `caller` may see; all of them where none is given.
    async fn targets_seen(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        row: &Row,
        targets: &[String],
    ) -> Result<Option<BTreeSet<String>>, ApiError> {
        if self.may(caller, "write", ws, row.owner).await?
            || self.holds(caller, "manage", ws).await?
        {
            return Ok(None);
        }
        let Ok(deploys) = self.deploys() else {
            return Ok(Some(BTreeSet::new()));
        };
        let subject = subject_of(caller.org_id, ws, row);
        let seen = deploys
            .tables
            .visible(tx, caller, &subject, targets)
            .await?;
        Ok(Some(seen.into_iter().collect()))
    }

    /// The pipeline of the stream `stream`, where `caller` may see both. Any other is not found, and nothing tells
    /// why.
    pub(crate) async fn stream_of(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        stream: Uuid,
        which: Which,
    ) -> Result<Row, ApiError> {
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT owner_id, target_table FROM ingest_streams WHERE id = $1 AND owner_kind = 'pipeline'",
        )
        .bind(stream)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let Some((pipeline, target)) = found else {
            return Err(ApiError::not_found());
        };
        let pipeline = PipelineId::from_uuid(pipeline).to_string();
        let row = self
            .readable(tx, caller, ws, &pipeline, which)
            .await
            .map_err(|e| {
                if e.code() == ErrorCode::NotFound {
                    ApiError::not_found()
                } else {
                    e
                }
            })?;
        let seen = self
            .targets_seen(tx, caller, ws, &row, std::slice::from_ref(&target))
            .await?;
        if seen.is_some_and(|seen| !seen.contains(&target)) {
            return Err(ApiError::not_found());
        }
        Ok(row)
    }

    /// The streams of the pipelines that `caller` may read, newest first. Those that were removed are only listed when
    /// the query asks for that state.
    pub(crate) async fn streams(
        &self,
        caller: &Caller,
        ws: Uuid,
        query: &StreamsQuery,
        raw: Option<&str>,
    ) -> Result<Page<IngestStream>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let pipeline = query
            .pipeline_id
            .as_deref()
            .map(|text| {
                text.parse::<PipelineId>()
                    .map(|id| id.as_uuid())
                    .map_err(|_| bad_field("pipeline_id", "is not the id of a pipeline"))
            })
            .transpose()?;
        if let Some(state) = &query.state
            && (state.is_empty() || state.len() > LONGEST_STATE || state.contains('\0'))
        {
            return Err(bad_field("state", "is not a state of a stream"));
        }
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(after_of(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
            None => None,
        };
        let only = (!self.holds(caller, "read", ws).await?).then_some(caller.principal_id);
        let (after_us, after_id) = after.unzip();
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{STREAM_SELECT} WHERE p.deleted_at IS NULL AND s.owner_kind = 'pipeline' \
             AND ($1::uuid IS NULL OR p.owner_principal = $1) AND ($2::uuid IS NULL OR s.owner_id = $2) \
             AND (CASE WHEN $3::text IS NULL THEN s.state <> 'removed' ELSE s.state = $3 END) \
             AND ($4::bigint IS NULL OR (s.created_at, s.id) < \
             (timestamptz 'epoch' + $4 * interval '1 microsecond', $5::uuid)) \
             ORDER BY s.created_at DESC, s.id DESC LIMIT $6"
        )))
        .bind(only)
        .bind(pipeline)
        .bind(&query.state)
        .bind(after_us)
        .bind(after_id)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > size;
        rows.truncate(size);
        let token = match rows.last().filter(|_| more) {
            Some(last) => {
                let at: i64 = last.try_get("created_us").map_err(sql_error)?;
                let id: Uuid = last.try_get("id").map_err(sql_error)?;
                Some(encode(
                    vec![json!(at), json!(id.to_string())],
                    &filters,
                    now,
                ))
            }
            None => None,
        };
        let items = rows.iter().map(shown).collect::<Result<Vec<_>, _>>()?;
        let items = self.only_seen(&mut tx, caller, ws, items).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// Takes out of a page what `caller` may not see of the pipelines in it. The page is then shorter than asked.
    async fn only_seen(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        items: Vec<IngestStream>,
    ) -> Result<Vec<IngestStream>, ApiError> {
        let mut targets: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for item in &items {
            targets
                .entry(item.pipeline_id.clone())
                .or_default()
                .push(item.target_table.clone());
        }
        let mut seen = BTreeMap::new();
        for (pipeline, targets) in targets {
            // Deleted since the list was read.
            let Some(row) = find(tx, &pipeline, Which::Live).await? else {
                continue;
            };
            let names = self.targets_seen(tx, caller, ws, &row, &targets).await?;
            seen.insert(pipeline, names);
        }
        Ok(items
            .into_iter()
            .filter(|item| match seen.get(&item.pipeline_id) {
                Some(Some(names)) => names.contains(&item.target_table),
                Some(None) => true,
                None => false,
            })
            .collect())
    }

    /// One stream.
    pub(crate) async fn stream(
        &self,
        caller: &Caller,
        ws: Uuid,
        stream: &str,
    ) -> Result<IngestStream, ApiError> {
        let id = stream_id(stream)?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        self.stream_of(&mut tx, caller, ws, id, Which::Live).await?;
        let stream = stream_by_id(&mut tx, id).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(stream)
    }

    /// What happened to a stream, newest first.
    pub(crate) async fn stream_events(
        &self,
        caller: &Caller,
        ws: Uuid,
        stream: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<IngestEvent>, ApiError> {
        let id = stream_id(stream)?;
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let before = match &query.page_token {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(number_of(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
            None => None,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        self.stream_of(&mut tx, caller, ws, id, Which::Live).await?;
        let mut rows = sqlx::query(
            "SELECT e.seq, (extract(epoch FROM e.at) * 1000000)::bigint AS at_us, e.kind, e.before, e.after, e.actor, \
             e.update_id, c.kind AS actor_kind, c.name AS actor_name \
             FROM ingest_events e LEFT JOIN principals c ON c.org_id = e.org_id AND c.id = e.actor \
             WHERE e.stream_id = $1 AND ($2::bigint IS NULL OR e.seq < $2) ORDER BY e.seq DESC LIMIT $3",
        )
        .bind(id)
        .bind(before)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > size;
        rows.truncate(size);
        let items = rows.iter().map(event).collect::<Result<Vec<_>, _>>()?;
        Ok(match items.last().filter(|_| more) {
            Some(last) => {
                let token = encode(vec![json!(last.seq)], &filters, now);
                Page::with_next(items, token)
            }
            None => Page::last(items),
        })
    }
}

fn event(row: &PgRow) -> Result<IngestEvent, ApiError> {
    let at = time(row, "at_us")?.ok_or_else(|| internal("an event of a stream has no time"))?;
    let read = || -> Result<IngestEvent, sqlx::Error> {
        let actor: Option<Uuid> = row.try_get("actor")?;
        let kind: Option<String> = row.try_get("actor_kind")?;
        let name: Option<String> = row.try_get("actor_name")?;
        let run: Option<Uuid> = row.try_get("update_id")?;
        Ok(IngestEvent {
            seq: row.try_get("seq")?,
            at,
            kind: row.try_get("kind")?,
            before: row.try_get("before")?,
            after: row.try_get("after")?,
            actor: actor.map(|id| principal(id, kind.as_deref(), name)),
            update_id: run.map(|id| PipelineUpdateId::from_uuid(id).to_string()),
        })
    };
    read().map_err(sql_error)
}

/// The id that `text` is. Anything else names no stream.
pub(crate) fn stream_id(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<IngestStreamId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_events_goes_on_at_a_number() {
        assert_eq!(number_of(&[json!(7)]), Some(7));
        for bad in [
            vec![],
            vec![json!(0)],
            vec![json!(-3)],
            vec![json!("7")],
            vec![json!(7), json!(8)],
        ] {
            assert_eq!(number_of(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_the_id_of_a_stream_names_one() {
        let id = Uuid::from_u128(7);
        assert_eq!(
            stream_id(&IngestStreamId::from_uuid(id).to_string()).ok(),
            Some(id)
        );
        for other in ["", "public.orders", &PipelineId::from_uuid(id).to_string()] {
            assert!(stream_id(other).is_err(), "{other}");
        }
    }
}
