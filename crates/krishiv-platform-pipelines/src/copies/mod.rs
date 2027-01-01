// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Copies of a pipeline: what a copy's row says, the list of a pipeline's copies, and the end
//! date of a copy (each update moves it, and its owner can move it by hand).
//!
//! A copy is a pipeline of its own with `copy_of` set. It never outlives its end date: a copy of a
//! person ends 14 days after its last update and at most 90 days after it was made, a copy of a
//! pull request 30 days after its last update.

mod diff;
mod end;
pub(crate) mod graph;
mod make;
mod names;
mod record;

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency;
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{Caller, HttpError, store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Change;
use krishiv_platform_types::{ApiError, ErrorCode, Page, PageSize, PipelineId, PlatformId as _};
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::api::{Pipeline, PipelineCopy, PipelineSample};
use crate::checks::{after_of, bad_field, internal, sql_error};
use crate::pipelines::{
    PageQuery, Pipelines, ROW_SELECT, Row, Target, Which, by_id, denied, stored,
};
use crate::record::By;
use crate::routes::EXTEND;

pub(crate) use diff::Copied;
pub use end::Ended;
pub use graph::{NOT_COPYABLE, NOTHING_TO_BUILD};
pub use record::{COPY_OF_COPY, MAX_COPIES};

/// The columns of a copy on its pipeline's row.
#[derive(Debug, Clone)]
pub(crate) struct CopyRow {
    /// The pipeline it is a copy of.
    pub(crate) of: Uuid,
    /// `per_user` or `per_pr`.
    pub(crate) kind: String,
    /// The pull request of a `per_pr` copy.
    pub(crate) pr: Option<i32>,
    /// What part of the production rows it reads, when not all of them.
    pub(crate) sampled: Option<Value>,
    pub(crate) last_update_us: i64,
    pub(crate) expires_us: i64,
}

impl CopyRow {
    /// Whether its end date has passed: it starts no run any more.
    pub(crate) fn is_over(&self) -> bool {
        self.expires_us <= jiff::Timestamp::now().as_microsecond()
    }

    /// The copy's columns, or `None` for a pipeline that is not a copy.
    pub(crate) fn of(row: &PgRow) -> Result<Option<Self>, sqlx::Error> {
        let Some(of) = row.try_get::<Option<Uuid>, _>("copy_of")? else {
            return Ok(None);
        };
        Ok(Some(Self {
            of,
            kind: row.try_get("copy_kind")?,
            pr: row.try_get("pr_ref")?,
            sampled: row.try_get("sampled")?,
            last_update_us: row.try_get("last_update_us")?,
            expires_us: row.try_get("expires_us")?,
        }))
    }

    /// The part of the production rows it reads, `None` for all of them.
    fn sample(&self) -> Result<Option<PipelineSample>, ApiError> {
        self.sampled
            .clone()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| internal("a copy's sample cannot be read"))
    }

    /// What the API says about the copy.
    pub(crate) fn answer(self) -> Result<PipelineCopy, ApiError> {
        let sampled = self.sample()?;
        let pr = self
            .pr
            .map(u32::try_from)
            .transpose()
            .map_err(|_| internal("a copy's pull request cannot be read"))?;
        Ok(PipelineCopy {
            of: PipelineId::from_uuid(self.of).to_string(),
            kind: self.kind,
            pr,
            sampled,
            last_update_at: time_text(self.last_update_us)?,
            expires_at: time_text(self.expires_us)?,
        })
    }
}

/// The refusal of what only a copy has.
fn not_a_copy() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This pipeline is not a copy.")
}

/// Notes an update of the pipeline when it is a copy, and moves its end date. An update never
/// brings an end date forward that somebody has moved by hand.
pub(crate) async fn touch(tx: &mut TenantTx, id: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipelines SET last_update_at = now(), expires_at = greatest(expires_at, \
         CASE copy_kind WHEN 'per_user' \
         THEN least(now() + interval '14 days', copied_at + interval '90 days') \
         ELSE now() + interval '30 days' END) \
         WHERE id = $1 AND copy_of IS NOT NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

impl Pipelines {
    /// The live copies of a pipeline, newest first. A reader without `read` on the workspace sees
    /// their own copies only, as in the list of pipelines.
    pub(crate) async fn copies(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<Pipeline>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            Some(token) => Some(
                after_of(decode(token, &filters, now)?.as_slice())
                    .ok_or_else(|| bad_field("page_token", "is not valid"))?,
            ),
            None => None,
        };
        let all = self.holds(caller, "read", ws).await?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let source = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let text = format!(
            "{ROW_SELECT} WHERE p.copy_of = $1 AND p.deleted_at IS NULL \
             AND ($2::uuid IS NULL OR p.owner_principal = $2) \
             AND ($3::bigint IS NULL OR (p.created_at, p.id) < \
             (to_timestamp($3::bigint / 1000000.0), $4::uuid)) \
             ORDER BY p.created_at DESC, p.id DESC LIMIT $5"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(source.id)
            .bind((!all).then_some(caller.principal_id))
            .bind(after.map(|(at, _)| at))
            .bind(after.map(|(_, id)| id))
            .bind(i64::from(size) + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut rows = rows
            .iter()
            .map(Row::of)
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let size = usize::try_from(size).map_err(|_| internal("a page size does not fit"))?;
        let more = rows.len() > size;
        rows.truncate(size);
        let next = match rows.last() {
            Some(last) if more => Some(encode(
                vec![json!(last.created_us), json!(last.id.to_string())],
                &filters,
                now,
            )),
            _ => None,
        };
        let items = rows
            .into_iter()
            .map(Row::answer)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match next {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// Moves a copy's end date 14 days on, never past 90 days after the copy was made.
    pub(crate) async fn extend(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .extend_in(attempt.tx(), &by, ws, pipeline, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &EXTEND, target.object(), made).await?;
        Ok(answer.into_response())
    }

    async fn extend_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<idempotency::StoredAnswer, ApiError> {
        let row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(&by.caller, "manage", ws, row.owner).await? {
            return Err(denied("You may not change this copy."));
        }
        let Some(copy) = &row.copy else {
            return Err(not_a_copy());
        };
        let moved = sqlx::query(
            "UPDATE pipelines SET version = version + 1, updated_at = now(), \
             expires_at = least(expires_at + interval '14 days', copied_at + interval '90 days') \
             WHERE id = $1 AND expires_at < copied_at + interval '90 days'",
        )
        .bind(row.id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        if moved.rows_affected() == 0 {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "A copy lasts at most 90 days, and this one already ends then.",
            ));
        }
        let before = time_text(copy.expires_us)?;
        let now = by_id(tx, row.id).await?;
        let after = match &now.copy {
            Some(copy) => time_text(copy.expires_us)?,
            None => return Err(internal("a copy lost its source while it was extended")),
        };
        let change = Change {
            field: "expires_at",
            before: Some(&before),
            after: Some(&after),
            secret: false,
        };
        by.pipeline(tx, &EXTEND, (now.id, &now.name), &[change], &[])
            .await?;
        let answer = stored(StatusCode::OK, &now.answer()?, ws, false)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}
