// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Reading what happened in the runs of a pipeline, and removing what is too old to keep.

use krishiv_platform_api::{
    Caller,
    page::{decode, encode, filters_of},
    store_error,
};
use krishiv_platform_types::{ApiError, Page, PageSize, PipelineUpdateId, PlatformId as _};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::{
    api::PipelineEvent,
    checks::{after_of, bad_field, internal, sql_error},
    pipelines::{PageQuery, Pipelines, Which},
    run_state::asked_whole,
    runs::time,
};

/// How many days a run and its events are kept.
const KEPT_DAYS: i32 = 30;

/// How many rows one statement removes, so that none holds its locks for long.
const TRIM_BATCH: i64 = 5_000;

/// How many times one call looks for old rows; the next call goes on.
const TRIM_ROUNDS: u32 = 20;

/// The runs `u` that are over for `$1` days and that nothing needs any more. What stays however old it is: a run that
/// the engine may still be at, the last run of a pipeline, and its last completed run that was of all its datasets
/// together, which says how old the data is.
macro_rules! old_runs {
    () => {
        concat!(
            "FROM updates u WHERE u.ended_at < now() - make_interval(days => $1) \
         AND ((u.asked_at IS NULL AND u.engine_run_id IS NULL) OR u.settled_at IS NOT NULL) \
         AND EXISTS (SELECT FROM updates n WHERE n.org_id = u.org_id AND n.workspace_id = u.workspace_id \
             AND n.pipeline_id = u.pipeline_id AND (n.ended_at, n.id) > (u.ended_at, u.id)) \
         AND (u.state <> 'completed' OR NOT ",
            asked_whole!("u"),
            " OR u.started_at IS NULL \
             OR EXISTS (SELECT FROM updates n WHERE n.org_id = u.org_id AND n.workspace_id = u.workspace_id \
                 AND n.pipeline_id = u.pipeline_id AND n.state = 'completed' AND ",
            asked_whole!("n"),
            " \
                 AND n.ended_at IS NOT NULL \
                 AND (n.started_at, n.id) > (u.started_at, u.id))) \
         ORDER BY u.ended_at LIMIT $2"
        )
    };
}

/// The events that are older than `$1` days. The last one of a run that is not over stays: the next event of the run
/// takes its number from it.
macro_rules! old_events {
    () => {
        "FROM pipeline_events e WHERE e.at < now() - make_interval(days => $1) \
         AND (EXISTS (SELECT FROM updates u WHERE u.org_id = e.org_id AND u.workspace_id = e.workspace_id \
                 AND u.id = e.update_id AND u.ended_at IS NOT NULL) \
             OR EXISTS (SELECT FROM pipeline_events n WHERE n.org_id = e.org_id \
                 AND n.workspace_id = e.workspace_id AND n.update_id = e.update_id AND n.seq > e.seq)) \
         ORDER BY e.at LIMIT $2"
    };
}

/// The events of streams that are over `$1` days old. A stream counts its events itself, so all of them may go.
macro_rules! old_stream_events {
    () => {
        "FROM ingest_events e WHERE e.at < now() - make_interval(days => $1) ORDER BY e.at LIMIT $2"
    };
}

/// The place of an event in the list: its time, its run and its number in the run.
fn place(key: &[Value]) -> Option<(i64, Uuid, i64)> {
    let (first, last) = key.split_at_checked(2)?;
    let (at, update) = after_of(first)?;
    match last {
        [Value::Number(seq)] => Some((at, update, seq.as_i64()?)),
        _ => None,
    }
}

impl Pipelines {
    /// What happened in the runs of a pipeline, newest first.
    pub(crate) async fn events(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<PipelineEvent>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match query.page_token.as_ref() {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(place(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
            None => None,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let sight = self.sight(&mut tx, caller, ws, &row).await?;
        let seen: Option<Vec<&str>> = sight
            .datasets
            .as_ref()
            .map(|names| names.iter().map(String::as_str).collect());
        // Events of datasets that the caller may not see are left out here, so that a page is full where there is more.
        let mut rows = sqlx::query(
            "SELECT e.update_id, e.seq, e.kind, e.source, e.dataset_name, e.detail, \
             (extract(epoch FROM e.at) * 1000000)::bigint AS at_us \
             FROM pipeline_events e JOIN updates u ON u.org_id = e.org_id AND u.workspace_id = e.workspace_id \
             AND u.id = e.update_id WHERE u.pipeline_id = $1 \
             AND ($2::text[] IS NULL OR e.dataset_name IS NULL OR e.dataset_name = ANY($2)) \
             AND ($3::bigint IS NULL OR (e.at, e.update_id, e.seq) < \
             (timestamptz 'epoch' + $3 * interval '1 microsecond', $4, $5)) \
             ORDER BY e.at DESC, e.update_id DESC, e.seq DESC LIMIT $6",
        )
        .bind(row.id)
        .bind(seen)
        .bind(after.map(|(at, _, _)| at))
        .bind(after.map(|(_, update, _)| update))
        .bind(after.map(|(_, _, seq)| seq))
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let size = usize::try_from(size)
            .map_err(|_| internal("a value of an event has no stored form"))?;
        let more = rows.len() > size;
        rows.truncate(size);
        let mut items = Vec::with_capacity(rows.len());
        let mut last = None;
        for r in &rows {
            let update: Uuid = r.try_get("update_id").map_err(sql_error)?;
            let seq: i64 = r.try_get("seq").map_err(sql_error)?;
            let at: i64 = r.try_get("at_us").map_err(sql_error)?;
            last = Some((at, update, seq));
            let run = PipelineUpdateId::from_uuid(update);
            items.push(PipelineEvent {
                id: format!("{run}:{seq}"),
                run,
                seq,
                at: time(r, "at_us")?.ok_or_else(|| internal("an event of a run has no time"))?,
                kind: r.try_get("kind").map_err(sql_error)?,
                source: r.try_get("source").map_err(sql_error)?,
                dataset: r.try_get("dataset_name").map_err(sql_error)?,
                detail: r.try_get("detail").map_err(sql_error)?,
            });
        }
        Ok(match last.filter(|_| more) {
            Some((at, update, seq)) => Page::with_next(
                items,
                encode(vec![json!(at), json!(update), json!(seq)], &filters, now),
            ),
            None => Page::last(items),
        })
    }

    /// Removes the events that are too old, and gives how many.
    ///
    /// # Errors
    /// The database refused.
    pub async fn trim_events(&self) -> Result<u64, ApiError> {
        self.trim(
            concat!(
                "SELECT DISTINCT org_id, workspace_id FROM (SELECT e.org_id, e.workspace_id ",
                old_events!(),
                ") old"
            ),
            concat!(
                "DELETE FROM pipeline_events WHERE (org_id, workspace_id, update_id, seq) IN \
                 (SELECT e.org_id, e.workspace_id, e.update_id, e.seq ",
                old_events!(),
                " FOR UPDATE OF e SKIP LOCKED)"
            ),
        )
        .await
    }

    /// Removes the events of streams that are too old, and gives how many.
    ///
    /// # Errors
    /// The database refused.
    pub async fn trim_stream_events(&self) -> Result<u64, ApiError> {
        self.trim(
            concat!(
                "SELECT DISTINCT org_id, workspace_id FROM (SELECT e.org_id, e.workspace_id ",
                old_stream_events!(),
                ") old"
            ),
            concat!(
                "DELETE FROM ingest_events WHERE (org_id, workspace_id, stream_id, seq) IN \
                 (SELECT e.org_id, e.workspace_id, e.stream_id, e.seq ",
                old_stream_events!(),
                " FOR UPDATE OF e SKIP LOCKED)"
            ),
        )
        .await
    }

    /// Removes the runs that are too old, with their datasets and events, and gives how many.
    ///
    /// # Errors
    /// The database refused.
    pub async fn trim_runs(&self) -> Result<u64, ApiError> {
        self.trim(
            concat!(
                "SELECT DISTINCT org_id, workspace_id FROM (SELECT u.org_id, u.workspace_id ",
                old_runs!(),
                ") old"
            ),
            concat!(
                "DELETE FROM updates WHERE (org_id, workspace_id, id) IN (SELECT u.org_id, u.workspace_id, u.id ",
                old_runs!(),
                " FOR UPDATE OF u SKIP LOCKED)"
            ),
        )
        .await
    }

    /// Runs `delete` in each workspace that `find` gives, until nothing is left. Both take the days that a row is kept
    /// and how many rows to look at.
    ///
    /// The workspaces are found over every organization; the rows of each are removed in its own transaction, as row
    /// security lets a statement without a workspace remove nothing.
    async fn trim(&self, find: &'static str, delete: &'static str) -> Result<u64, ApiError> {
        let mut removed = 0;
        for _ in 0..TRIM_ROUNDS {
            let mut tx = self.store.cross_organization().await.map_err(store_error)?;
            let found: Vec<(Uuid, Uuid)> = sqlx::query_as(find)
                .bind(KEPT_DAYS)
                .bind(TRIM_BATCH)
                .fetch_all(&mut *tx)
                .await
                .map_err(sql_error)?;
            tx.rollback().await.map_err(store_error)?;
            let mut round = 0;
            for (org, ws) in found {
                let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
                round += sqlx::query(delete)
                    .bind(KEPT_DAYS)
                    .bind(TRIM_BATCH)
                    .execute(&mut *tx)
                    .await
                    .map_err(sql_error)?
                    .rows_affected();
                tx.commit().await.map_err(store_error)?;
            }
            // Nothing left, or another process holds what is.
            if round == 0 {
                break;
            }
            removed += round;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_has_a_time_a_run_and_a_number() {
        let id = Uuid::now_v7();
        assert_eq!(place(&[json!(5), json!(id), json!(2)]), Some((5, id, 2)));
        for bad in [
            vec![],
            vec![json!(5), json!(id)],
            vec![json!(5), json!(id), json!("2")],
            vec![json!(-5), json!(id), json!(2)],
            vec![json!(5), json!(id), json!(2), json!(3)],
        ] {
            assert_eq!(place(&bad), None, "{bad:?}");
        }
    }
}
