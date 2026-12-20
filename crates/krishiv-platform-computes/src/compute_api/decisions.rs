// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/decisions` (T8 RT2-a1): what Auto changed
//! on the compute, newest first, a TA4.3 page. Whoever may `USE` the compute reads it; hidden or deleted is `404`. Each
//! item is `{at, knob, from, to, reason, signals}`; `signals` holds aggregates only. Rows are kept 30 days.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::page;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError};
use krishiv_platform_types::{ApiError, PageSize, PageToken};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::act::find;
use super::read::workspace;
use super::wire::Privilege;
use super::{ComputeApi, caller, internal, invalid};

/// One change Auto made.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AutoDecision {
    /// When (RFC 3339).
    pub at: String,
    /// `idle_timeout` or `concurrency`.
    pub knob: String,
    /// The value in effect before (seconds for `idle_timeout`).
    pub from: i64,
    /// Auto's new value.
    pub to: i64,
    /// `idle_unused`, `idle_returned`, `install_max`, `queue_wait`, `spill` or `oom`.
    pub reason: String,
    /// The aggregates the decision read (no query, statement or principal).
    #[schema(value_type = Object)]
    pub signals: Value,
}

/// A page of decisions.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AutoDecisionList {
    /// Newest first.
    pub items: Vec<AutoDecision>,
    /// The next page's token, or null on the last page.
    pub next_page_token: Option<String>,
}

/// The page's query.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecisionsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// `GET /api/v1/w/{ws}/computes/{compute}/decisions`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<DecisionsQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let size = i64::from(PageSize::new(query.page_size).map_err(HttpError)?.get());
    let filters = page::filters_of(raw.as_deref());
    let now = Timestamp::now();
    let after: Option<(i64, Uuid)> = match &query.page_token {
        Some(token) => {
            let key = page::decode(token, &filters, now).map_err(HttpError)?;
            let us = key.first().and_then(Value::as_i64);
            let id = key
                .get(1)
                .and_then(Value::as_str)
                .and_then(|t| t.parse::<Uuid>().ok());
            match (us, id) {
                (Some(us), Some(id)) => Some((us, id)),
                _ => return Err(internal("a page token without its key")),
            }
        }
        None => None,
    };
    let compute_id = find(&api, &caller, workspace_id, &name).await?;
    let rights = api
        .access
        .privileges(&caller, workspace_id, compute_id)
        .await
        .map_err(HttpError)?;
    if !rights.contains(&Privilege::Use) {
        return Err(HttpError(ApiError::not_found()));
    }
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let rows = sqlx::query!(
        "SELECT id, (extract(epoch FROM decided_at) * 1000000)::bigint AS \"at_us!\", knob, from_value, to_value, \
                reason, signals \
         FROM compute_auto_decisions \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND ($4::bigint IS NULL \
                OR (decided_at, id) < (to_timestamp($4::bigint / 1000000.0), $5::uuid)) \
         ORDER BY decided_at DESC, id DESC LIMIT $6",
        caller.org_id,
        workspace_id,
        compute_id,
        after.map(|(us, _)| us),
        after.map(|(_, id)| id),
        size + 1,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal(krishiv_platform_store::StoreError::from(e)))?;
    tx.rollback().await.map_err(internal)?;
    let more = i64::try_from(rows.len()).is_ok_and(|n| n > size);
    let mut items = Vec::new();
    let mut last = None;
    for r in rows
        .into_iter()
        .take(usize::try_from(size).unwrap_or(usize::MAX))
    {
        let at = Timestamp::from_microsecond(r.at_us).map_err(internal)?;
        last = Some((r.at_us, r.id));
        items.push(AutoDecision {
            at: at.to_string(),
            knob: r.knob,
            from: r.from_value,
            to: r.to_value,
            reason: r.reason,
            signals: r.signals,
        });
    }
    let next_page_token = last.filter(|_| more).map(|(us, id)| {
        page::encode(vec![json!(us), json!(id.to_string())], &filters, now)
            .as_str()
            .to_owned()
    });
    Ok(ApiJson(AutoDecisionList {
        items,
        next_page_token,
    })
    .into_response())
}
