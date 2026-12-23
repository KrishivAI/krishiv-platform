// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/computes/{compute}/events`: what happened to the compute (members made, ready, drained,
//! failed), newest first by `seq`, a TA4.3 page. Whoever may `USE` the compute reads it; hidden or deleted is `404`.

use std::collections::HashMap;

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
use super::wire::{ComputePrincipal, Privilege};
use super::{ComputeApi, caller, internal, invalid};

/// One thing that happened to a compute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeEvent {
    /// Its number on the compute, from 1.
    pub seq: i64,
    /// What happened, for a program (`MemberCreated`, `MemberFailed`).
    pub reason: String,
    /// What happened, for a person.
    pub message: String,
    /// Who did it: null for the platform's own work.
    pub actor: Option<ComputePrincipal>,
    /// When (RFC 3339).
    #[schema(format = DateTime)]
    pub at: String,
}

/// A page of events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ComputeEventList {
    /// Newest first.
    pub items: Vec<ComputeEvent>,
    /// The next page's token, or null on the last page.
    pub next_page_token: Option<String>,
}

/// The page's query.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// `GET /api/v1/w/{ws}/computes/{compute}/events`.
pub(super) async fn list(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<EventsQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let Path((ws, name)) = path.map_err(|r| invalid(r.body_text()))?;
    let workspace_id = workspace(&ws)?;
    let size = i64::from(PageSize::new(query.page_size).map_err(HttpError)?.get());
    let filters = page::filters_of(raw.as_deref());
    let now = Timestamp::now();
    let before: Option<i64> = match &query.page_token {
        Some(token) => {
            let key = page::decode(token, &filters, now).map_err(HttpError)?;
            let seq = key.first().and_then(Value::as_i64);
            Some(seq.ok_or_else(|| internal("a page token without its key"))?)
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
    let mut rows = sqlx::query!(
        "SELECT seq, reason, message, actor, (extract(epoch FROM at) * 1000000)::bigint AS \"at_us!\" \
         FROM compute_events \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND ($4::bigint IS NULL OR seq < $4) \
         ORDER BY seq DESC LIMIT $5",
        caller.org_id,
        workspace_id,
        compute_id,
        before,
        size + 1,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal(krishiv_platform_store::StoreError::from(e)))?;
    tx.rollback().await.map_err(internal)?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    rows.truncate(size);
    let mut named: HashMap<Uuid, ComputePrincipal> = HashMap::new();
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        // The platform's own work is written as `platform`, a principal's as its id.
        let actor = match r.actor.parse::<Uuid>() {
            Ok(id) => Some(match named.get(&id) {
                Some(p) => p.clone(),
                None => {
                    let p = api
                        .access
                        .principal(caller.org_id, id)
                        .await
                        .map_err(HttpError)?;
                    named.insert(id, p.clone());
                    p
                }
            }),
            Err(_) => None,
        };
        items.push(ComputeEvent {
            seq: r.seq,
            reason: r.reason,
            message: r.message,
            actor,
            at: Timestamp::from_microsecond(r.at_us)
                .map_err(internal)?
                .to_string(),
        });
    }
    let next_page_token = items.last().filter(|_| more).map(|e| {
        page::encode(vec![json!(e.seq)], &filters, now)
            .as_str()
            .to_owned()
    });
    Ok(ApiJson(ComputeEventList {
        items,
        next_page_token,
    })
    .into_response())
}
