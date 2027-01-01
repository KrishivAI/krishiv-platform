// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET …/sandboxes` and `GET …/sandboxes/{sandbox}`.

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::page;
use krishiv_platform_api::sandboxes::SandboxKey;
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, HttpError};
use krishiv_platform_types::{
    ApiError, FieldProblem, OrgId, PageSize, PageToken, PersonId, PlatformId, ServicePrincipalId,
    WorkspaceId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::shown::{self, Asked};
use super::wire::SandboxList;
use super::{PROFILES, STATES, SandboxApi, caller, invalid, server, uuid_of, workspace};

const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");

/// `?page_size=&page_token=&profile=&owner=&state=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    profile: Option<String>,
    owner: Option<String>,
    state: Option<String>,
}

/// `GET …/sandboxes`.
pub(super) async fn list(
    State(api): State<SandboxApi>,
    caught: Option<Extension<Caller>>,
    Path(ws): Path<String>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let workspace = workspace(&ws)?;
    let size = PageSize::new(query.page_size).map_err(HttpError)?.get();
    word("profile", query.profile.as_deref(), &PROFILES)?;
    word("state", query.state.as_deref(), &STATES)?;
    let owner = query.owner.as_deref().map(owner_of).transpose()?;
    let now = api.clock.now();
    let filters = page::filters_of(raw.as_deref());
    let after = match &query.page_token {
        Some(token) => Some(place(
            &page::decode(token, &filters, now).map_err(HttpError)?,
        )?),
        None => None,
    };
    let asked = Asked {
        org: OrgId::from_uuid(caller.org_id),
        workspace,
        viewer: viewer(&api, &caller, workspace).await.map_err(HttpError)?,
        id: None,
        owner,
        profile: query.profile.as_deref(),
        state: query.state.as_deref(),
        after,
        limit: i64::from(size) + 1,
    };
    let mut shown = read(&api, &asked).await.map_err(HttpError)?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = shown.len() > size;
    shown.truncate(size);
    let next_page_token = shown.last().filter(|_| more).map(|last| {
        let (at, id) = last.place;
        page::encode(vec![json!(at), json!(id)], &filters, now)
            .as_str()
            .to_owned()
    });
    let items = shown.into_iter().map(|s| s.sandbox).collect();
    Ok(no_store(
        ApiJson(SandboxList {
            items,
            next_page_token,
        })
        .into_response(),
    ))
}

/// `GET …/sandboxes/{sandbox}`.
pub(super) async fn get(
    State(api): State<SandboxApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let key = key(&caller, path)?;
    let viewer = viewer(&api, &caller, key.workspace)
        .await
        .map_err(HttpError)?;
    let shown = read(&api, &Asked::one(&key, viewer))
        .await
        .map_err(HttpError)?;
    // Another person's sandbox and one that does not exist are the same answer.
    let shown = shown
        .into_iter()
        .next()
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    Ok(no_store(ApiJson(shown.sandbox).into_response()))
}

async fn read(api: &SandboxApi, asked: &Asked<'_>) -> Result<Vec<shown::Shown>, ApiError> {
    let mut tx = api
        .store
        .workspace(asked.org.as_uuid(), asked.workspace.as_uuid())
        .await
        .map_err(server)?;
    let shown = shown::read(&mut tx, asked).await.map_err(server)?;
    tx.rollback().await.map_err(server)?;
    Ok(shown)
}

/// The principal a caller's view is limited to: none when they manage the workspace.
async fn viewer(
    api: &SandboxApi,
    caller: &Caller,
    workspace: WorkspaceId,
) -> Result<Option<Uuid>, ApiError> {
    let manages = api.access.manages(caller, workspace).await?;
    Ok((!manages).then_some(caller.principal_id))
}

/// The sandbox a path names.
pub(super) fn key(
    caller: &Caller,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<SandboxKey, HttpError> {
    let Path((ws, id)) = path.map_err(|r| invalid(r.body_text()))?;
    Ok(SandboxKey {
        org: OrgId::from_uuid(caller.org_id),
        workspace: workspace(&ws)?,
        id: id.parse().map_err(|e| invalid(format!("{e}")))?,
    })
}

fn word(field: &'static str, given: Option<&str>, words: &[&str]) -> Result<(), HttpError> {
    match given {
        Some(given) if !words.contains(&given) => {
            Err(filter(field, format!("It is one of {}.", words.join(", "))))
        }
        _ => Ok(()),
    }
}

fn owner_of(text: &str) -> Result<Uuid, HttpError> {
    if let Ok(person) = text.parse::<PersonId>() {
        return Ok(person.as_uuid());
    }
    text.parse::<ServicePrincipalId>()
        .map(|id| id.as_uuid())
        .map_err(|_| {
            filter(
                "owner",
                "It is the id of a person (`usr_…`) or of a service principal (`sp_…`).".to_owned(),
            )
        })
}

fn filter(field: &'static str, problem: String) -> HttpError {
    HttpError(ApiError::invalid_fields(
        format!("The `{field}` filter is not valid."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem,
        }],
    ))
}

/// The place a page token holds. The token is signed by nobody, so anything else in it is the caller's mistake.
fn place(key: &[Value]) -> Result<(i64, Uuid), HttpError> {
    match key {
        [at, id] => at.as_i64().zip(uuid_of(id)),
        _ => None,
    }
    .ok_or_else(|| invalid("The page token is not valid."))
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, NO_STORE);
    response
}
