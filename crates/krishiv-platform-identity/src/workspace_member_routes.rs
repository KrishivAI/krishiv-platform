// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `/api/v1/w/{ws}/members`: the handlers of a workspace's members, for its admins; and
//! `/api/v1/w/{ws}/principals`, the search of principals any member may ask.
//!
//! The access gate in front of the member routes asks for `MANAGE` on the workspace. A change asks again in its own
//! transaction ([`krishiv_platform_api::workspace_admin::WorkspaceAdmin`]), so an admin whose right was revoked
//! meanwhile changes nothing; that refusal is recorded like the gate's. The search asks the gate for `USE` only, and
//! decides `MANAGE` itself when the caller asks for the whole organization.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, MountError, RouteEntry,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageToken, PlatformId as _, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::authn::Signed;
use crate::common::PrincipalKind;
use crate::org::{Member, NewMember};
use crate::own::{Context, ListQuery, may_change, next_token, paging, signed};
use crate::picker::{self, Scope};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::workspace::{
    MEMBER_ADD, MEMBER_INCLUDES, MEMBER_KINDS, MEMBER_REMOVE, MEMBERS, PRINCIPALS, PrincipalChoices,
};
use crate::workspace_member::{self, Filter, Refused};

/// The class of `409` when the principal is a member of the workspace already.
pub const WORKSPACE_MEMBER_EXISTS: &str = "KRISHIV_WORKSPACE_MEMBER_EXISTS";

/// The class of `403` when a member who is no admin of the workspace searches the whole organization.
pub const ADMIN_ONLY: &str = "KRISHIV_ADMIN_ONLY";

/// The entries [`mount`] serves.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&MEMBERS, &MEMBER_ADD, &MEMBER_REMOVE, &PRINCIPALS]
}

/// Mounts the routes of a workspace's members and the search of principals.
///
/// # Errors
///
/// [`MountError`] when the route table does not list one of [`entries`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&MEMBERS, list)?
        .mount(&MEMBER_ADD, add)?
        .mount(&MEMBER_REMOVE, remove)?
        .mount(&PRINCIPALS, find)
}

/// The query of the list: the filters and the page.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MembersQuery {
    q: Option<String>,
    kind: Option<String>,
    include: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The query of the search.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalsQuery {
    q: Option<String>,
    kind: Option<String>,
    scope: Option<String>,
}

/// The workspace of a path; `404` for a malformed id, as for one the caller cannot see.
fn workspace_of(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<WorkspaceId>()
        .map(|id| id.as_uuid())
        .map_err(|_| HttpError(ApiError::not_found()))
}

/// Refuses a `kind` the route table does not list.
fn known_kind(kind: Option<&str>) -> Result<(), HttpError> {
    if kind.is_none_or(|kind| MEMBER_KINDS.contains(&kind)) {
        return Ok(());
    }
    let problem = format!("One of: {}.", MEMBER_KINDS.join(", "));
    Err(HttpError(ApiError::invalid_fields(
        "The list has no such kind of member.",
        vec![FieldProblem {
            field: "kind".to_owned(),
            problem,
        }],
    )))
}

/// Refuses an `include` the route table does not list.
fn known_include(include: Option<&str>) -> Result<(), HttpError> {
    if include.is_none_or(|include| MEMBER_INCLUDES.contains(&include)) {
        return Ok(());
    }
    let problem = format!("One of: {}.", MEMBER_INCLUDES.join(", "));
    Err(HttpError(ApiError::invalid_fields(
        "The list has nothing of that name to include.",
        vec![FieldProblem {
            field: "include".to_owned(),
            problem,
        }],
    )))
}

/// The kind a name of `MEMBER_KINDS` means.
fn kind_of(name: &str) -> Option<PrincipalKind> {
    match name {
        "person" => Some(PrincipalKind::Person),
        "team" => Some(PrincipalKind::Team),
        "service_principal" => Some(PrincipalKind::ServicePrincipal),
        _ => None,
    }
}

/// Refuses a NUL in the search text: no name holds one, and the database does not take it.
fn searchable(q: Option<&str>) -> Result<(), HttpError> {
    if !q.is_some_and(|q| q.contains('\0')) {
        return Ok(());
    }
    Err(HttpError(ApiError::invalid_fields(
        "The search has a character no name can have.",
        vec![FieldProblem {
            field: "q".to_owned(),
            problem: "Remove the NUL character.".to_owned(),
        }],
    )))
}

fn caller_of(signed: &Signed) -> Caller {
    Caller {
        org_id: signed.org_id,
        principal_id: signed.principal_id,
    }
}

fn refusal(refused: &Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotMember => ApiError::not_found(),
        Refused::AlreadyMember => ApiError::new(
            ErrorCode::Conflict,
            "The principal is a member of the workspace already.",
        )
        .with_class(WORKSPACE_MEMBER_EXISTS, None),
        Refused::UnknownPrincipal => ApiError::invalid_fields(
            "A workspace's members are people, teams and service principals of your organization; give one's id.",
            vec![FieldProblem {
                field: "principal".to_owned(),
                problem: "No such principal in the organization.".to_owned(),
            }],
        ),
    })
}

/// Refuses a caller who no longer manages the workspace, asked under the locks of `tx`; the gate in front of the
/// route records that `403`.
async fn may_manage(
    api: &AuthApi,
    tx: &mut TenantTx,
    caller: Caller,
    workspace: Uuid,
) -> Result<(), HttpError> {
    let admin = api
        .workspace_admin()
        .ok_or_else(|| internal("no workspace admin decision is wired"))?;
    if admin
        .may_manage(tx, caller, workspace)
        .await
        .map_err(HttpError)?
    {
        return Ok(());
    }
    Err(HttpError(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "You do not have the access this needs.",
        )
        .with_hint("Ask an admin of the workspace or the organization."),
    ))
}

fn invalid(message: &str, field: &str, problem: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

/// The longest search, in characters: more than an e-mail address needs.
const LONGEST_SEARCH: usize = 320;

/// The text to search for, trimmed: not blank, not longer than [`LONGEST_SEARCH`], and [`searchable`].
fn searched(q: Option<&str>) -> Result<&str, HttpError> {
    searchable(q)?;
    q.map(str::trim)
        .filter(|q| !q.is_empty() && q.chars().count() <= LONGEST_SEARCH)
        .ok_or_else(|| {
            invalid(
                "Search for the start of a name or an e-mail address, of at most 320 characters.",
                "q",
                &format!("From 1 to {LONGEST_SEARCH} characters."),
            )
        })
}

/// `GET /api/v1/w/{ws}/principals`: the first matches by name. Every member may ask about the workspace; the whole
/// organization is for an admin of the workspace.
async fn find(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    ApiQuery(query): ApiQuery<PrincipalsQuery>,
) -> Result<Response, HttpError> {
    let caller = caller_of(&signed(signed_in)?);
    let Path(ws) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let workspace = workspace_of(&ws)?;
    let q = searched(query.q.as_deref())?;
    known_kind(query.kind.as_deref())?;
    let kind = query.kind.as_deref().and_then(kind_of);
    let scope = match query.scope.as_deref() {
        None => Scope::default(),
        Some(text) => Scope::parse(text).ok_or_else(|| {
            invalid(
                "The search has no such scope.",
                "scope",
                "One of: workspace, organization.",
            )
        })?,
    };
    if let Err(refused) = api.picker_limits().search(caller.principal_id) {
        return Ok(refused.into_response());
    }
    if scope == Scope::Organization && !manages(&api, caller, workspace).await? {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Only an admin of the workspace searches the whole organization.",
            )
            .with_class(ADMIN_ONLY, None)
            .with_hint("Search the workspace's members instead, or ask an admin."),
        ));
    }
    let items = picker::find(api.store(), caller.org_id, workspace, q, kind, scope)
        .await
        .map_err(|e| store_failure(&e))?;
    Ok(ApiJson(PrincipalChoices { items }).into_response())
}

/// Whether the caller manages the workspace now; the search writes nothing on it, so no lock is taken.
async fn manages(api: &AuthApi, caller: Caller, workspace: Uuid) -> Result<bool, HttpError> {
    let admin = api
        .workspace_admin()
        .ok_or_else(|| internal("no workspace admin decision is wired"))?;
    let mut tx = api
        .store()
        .workspace(caller.org_id, workspace)
        .await
        .map_err(|e| store_failure(&e))?;
    let allowed = admin
        .manages(&mut tx, caller, workspace)
        .await
        .map_err(HttpError)?;
    commit(tx).await?;
    Ok(allowed)
}

fn object(principal: &str) -> Object<'_> {
    Object {
        kind: "workspace_member",
        id: Some(principal),
        name: None,
    }
}

/// `GET /api/v1/w/{ws}/members`: one page by name, then id.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<MembersQuery>,
) -> Result<ApiJson<Page<Member>>, HttpError> {
    let caller = caller_of(&signed(signed_in)?);
    let Path(ws) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let workspace = workspace_of(&ws)?;
    known_kind(query.kind.as_deref())?;
    known_include(query.include.as_deref())?;
    searchable(query.q.as_deref())?;
    let wanted = ListQuery {
        page_size: query.page_size,
        page_token: query.page_token,
    };
    let paging = paging(&wanted, raw.as_deref())?;
    let after = paging.after.as_ref().map(|(key, id)| (key.as_str(), *id));
    let filter = Filter {
        q: query.q.as_deref(),
        kind: query.kind.as_deref(),
        through_teams: query.include.is_some(),
    };
    let mut tx = api
        .store()
        .workspace(caller.org_id, workspace)
        .await
        .map_err(|e| store_failure(&e))?;
    let (items, next) = workspace_member::page(
        &mut tx,
        (caller.org_id, workspace),
        filter,
        after,
        paging.size,
    )
    .await
    .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    Ok(ApiJson(Page {
        items,
        next_page_token: next_token(next, &paging.filters),
    }))
}

/// `POST /api/v1/w/{ws}/members`: adds a person, a team or a service principal.
#[expect(
    clippy::too_many_arguments,
    reason = "an axum handler takes one argument per extractor: the state, the caller, the request's facts, the path and the body"
)]
async fn add(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<NewMember>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let caller = caller_of(&context.signed);
    let Path(ws) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let workspace = workspace_of(&ws)?;
    let (principal, kinds) = workspace_member::principal_of(&body.principal)
        .ok_or_else(|| refusal(&Refused::UnknownPrincipal))?;
    let mut attempt = context.attempt_in_workspace(&api, workspace).await?;
    let made = async {
        let tx = attempt.tx();
        let known = workspace_member::lock_principal(tx, caller.org_id, principal, kinds)
            .await
            .map_err(|e| store_failure(&e))?;
        may_manage(&api, tx, caller, workspace).await?;
        if !known {
            return Err(refusal(&Refused::UnknownPrincipal));
        }
        let added = workspace_member::add(
            tx,
            (caller.org_id, workspace),
            principal,
            caller.principal_id,
        )
        .await
        .map_err(|e| store_failure(&e))?
        .map_err(|refused| refusal(&refused))?;
        if let Some(step) = api.member_step() {
            step.joined(tx, caller.org_id, workspace, principal)
                .await
                .map_err(HttpError)?;
        }
        context
            .record_in_workspace(tx, &MEMBER_ADD, object(&added.id), &[])
            .await?;
        let location = format!("/api/v1/w/{ws}/members/{}", added.id);
        let body = serde_json::to_value(&added).map_err(crate::routes::bad_json(
            "a workspace member cannot be written as JSON",
        ))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, body).location(location);
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let stored = context
        .end_in_workspace(attempt, &MEMBER_ADD, object(&body.principal), &[], made)
        .await?;
    Ok(stored.into_response())
}

/// `DELETE /api/v1/w/{ws}/members/{principal}`: ends a membership and the access it carried.
async fn remove(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let caller = caller_of(&context.signed);
    let Path((ws, text)) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let workspace = workspace_of(&ws)?;
    let (principal, kinds) =
        workspace_member::principal_of(&text).ok_or_else(|| refusal(&Refused::NotMember))?;
    let mut attempt = context.attempt_in_workspace(&api, workspace).await?;
    let made = async {
        let tx = attempt.tx();
        let known = workspace_member::lock_principal(tx, caller.org_id, principal, kinds)
            .await
            .map_err(|e| store_failure(&e))?;
        may_manage(&api, tx, caller, workspace).await?;
        if !known {
            return Err(refusal(&Refused::NotMember));
        }
        workspace_member::remove(
            tx,
            (caller.org_id, workspace),
            principal,
            caller.principal_id,
        )
        .await
        .map_err(|e| store_failure(&e))?
        .map_err(|refused| refusal(&refused))?;
        context
            .record_in_workspace(tx, &MEMBER_REMOVE, object(&text), &[])
            .await
    }
    .await;
    context
        .end_in_workspace(attempt, &MEMBER_REMOVE, object(&text), &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
