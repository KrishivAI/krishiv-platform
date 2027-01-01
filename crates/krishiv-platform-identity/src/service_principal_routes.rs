// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the organization's service principals (`/org/service-principals`; ID1-5): `GET`/`POST /api/v1/org/service-principals`
//! ([`org::SERVICE_PRINCIPALS`], [`org::SERVICE_PRINCIPAL_CREATE`]), `GET`/`PATCH`/`DELETE
//! /api/v1/org/service-principals/{service_principal}` ([`org::SERVICE_PRINCIPAL`],
//! [`org::SERVICE_PRINCIPAL_UPDATE`], [`org::SERVICE_PRINCIPAL_DELETE`]) and `POST ...:deactivate` /
//! `...:reactivate` ([`org::SERVICE_PRINCIPAL_DEACTIVATE`], [`org::SERVICE_PRINCIPAL_REACTIVATE`]), over
//! [`crate::service_principal`]'s reads and changes.
//!
//! **Who.** An organization admin: each entry asks the role, and the router's access check decides it before a
//! handler runs. A change by a token needs scope `write`, as on the `/me/` routes.
//!
//! **A change** runs in one organization transaction with its audit record (`service_principal.create`,
//! `.update`, `.deactivate`, `.reactivate`, `.delete`; object `service_principal` with its id and name, no
//! details), so the row and the record commit together. A rename to the same name, a deactivate of a deactivated
//! one and a reactivate of an active one write nothing: the row is answered as it is, with no record.
//! A change that is allowed and then refused or fails leaves one record with the outcome `failed`
//! (`krishiv_platform_api::audited::Attempt`); an unknown service principal leaves none.
//!
//! **The answers.** A service principal with its `ETag` (the version; `If-Match` on `PATCH` and `DELETE`, `412`
//! on another); `201` with `Location` for an add, `204` for a delete. An add honours `Idempotency-Key`: its
//! answer is stored in the add's own transaction, so a repeat of the key replays it. An
//! unknown or malformed `{service_principal}` is `404`. A delete of one that still holds grants, role bindings or
//! memberships is `409` [`PRINCIPAL_IN_USE`], `details.holdings` naming the tables, nothing changed.
//!
//! **Its tokens** (`GET`/`POST .../{service_principal}/tokens`, `DELETE .../tokens/{token}`;
//! [`org::SERVICE_TOKENS`], [`org::SERVICE_TOKEN_CREATE`], [`org::SERVICE_TOKEN_DELETE`]): an organization admin
//! or a holder of `MANAGE` on the service principal (the entries' holder, which the access check decides). A
//! token is made only from a console session (`403 session_required` for a token, as `POST /me/tokens`), for an
//! active service principal (a deactivated one is `409` [`PRINCIPAL_DEACTIVATED`]), under the row's lock, so a
//! concurrent `:deactivate` cannot leave a live token behind. The secret is in the `201` answer once. Its record is
//! `token.create` with details `kind` `service`, `scope` and `service_principal`; a delete's is `token.delete`.
//! A list and a delete of another principal's token answer like no token (`404`).
//!
//! **Its trust rules** (`GET`/`POST .../{service_principal}/trust-rules`, `DELETE .../trust-rules/{rule}`;
//! [`org::TRUST_RULES`], [`org::TRUST_RULE_CREATE`], [`org::TRUST_RULE_DELETE`]) are handled in
//! [`crate::trust_rule_routes`].
//!
//! **Managed service principals** (`principals.managed_by`, phase 3) do not exist yet, so no handler refuses one.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, RawQuery, State};
use axum::http::header::IF_MATCH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, ETag, HttpError, IfMatch, MountError, RouteEntry,
};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PlatformId as _, ServicePrincipalId, TokenId,
};
use serde_json::{Map, Value};

use crate::authn::Signed;
use crate::common::{NewToken, Token, TokenKind, TokenScope};
use crate::org::{self, Named, ServicePrincipal};
use crate::own::{
    Context, ListQuery, Paging, asked_name, credential_failure, may_change, next_token, open,
    paging, signed, token_refusal,
};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::service_principal::{self, Refused};
use crate::token;
use crate::trust_rule_routes;

/// The class of `409` when a deleted service principal still holds grants, role bindings or memberships.
pub const PRINCIPAL_IN_USE: &str = "KRISHIV_PRINCIPAL_IN_USE";

/// The class of `409` when a token is asked for a deactivated service principal.
pub const PRINCIPAL_DEACTIVATED: &str = "KRISHIV_PRINCIPAL_DEACTIVATED";
/// The class of a `409` for a name another service principal of the organization has.
pub const SERVICE_PRINCIPAL_NAME_TAKEN: &str = "KRISHIV_SERVICE_PRINCIPAL_NAME_TAKEN";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &org::SERVICE_PRINCIPALS,
        &org::SERVICE_PRINCIPAL_CREATE,
        &org::SERVICE_PRINCIPAL,
        &org::SERVICE_PRINCIPAL_UPDATE,
        &org::SERVICE_PRINCIPAL_DEACTIVATE,
        &org::SERVICE_PRINCIPAL_REACTIVATE,
        &org::SERVICE_PRINCIPAL_DELETE,
        &org::SERVICE_TOKENS,
        &org::SERVICE_TOKEN_CREATE,
        &org::SERVICE_TOKEN_DELETE,
        &org::TRUST_RULES,
        &org::TRUST_RULE_CREATE,
        &org::TRUST_RULE_DELETE,
    ]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization admin role and the
/// authentication layer ([`crate::authn`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&org::SERVICE_PRINCIPALS, list)?
        .mount(&org::SERVICE_PRINCIPAL_CREATE, create)?
        .mount(&org::SERVICE_PRINCIPAL, get)?
        .mount(&org::SERVICE_PRINCIPAL_UPDATE, update)?
        .mount(&org::SERVICE_PRINCIPAL_DEACTIVATE, deactivate)?
        .mount(&org::SERVICE_PRINCIPAL_REACTIVATE, reactivate)?
        .mount(&org::SERVICE_PRINCIPAL_DELETE, delete)?
        .mount(&org::SERVICE_TOKENS, list_tokens)?
        .mount(&org::SERVICE_TOKEN_CREATE, create_token)?
        .mount(&org::SERVICE_TOKEN_DELETE, delete_token)?
        .mount(&org::TRUST_RULES, trust_rule_routes::list)?
        .mount(&org::TRUST_RULE_CREATE, trust_rule_routes::create)?
        .mount(&org::TRUST_RULE_DELETE, trust_rule_routes::delete)
}

/// The service principal of the path; `404` for one that is not a service principal id.
fn principal_id(
    path: Result<Path<String>, PathRejection>,
) -> Result<ServicePrincipalId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<ServicePrincipalId>().ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The service principal and the token of a `.../tokens/{token}` path; `404` for either malformed.
fn token_path(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(ServicePrincipalId, TokenId), HttpError> {
    path.ok()
        .and_then(|Path((sp, token))| Some((sp.parse().ok()?, token.parse().ok()?)))
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// A database refusal as its answer.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// The `ETag` of `principal`; a negative version is a broken row, answered `500` rather than hidden.
fn tag(principal: &ServicePrincipal) -> Result<ETag, HttpError> {
    u64::try_from(principal.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("service principal ")
                .plain(&principal.id.to_string())
                .words(" has version ")
                .plain(&principal.version.to_string()),
        )
    })
}

/// A service principal with its `ETag`, under `status`.
fn answer(status: StatusCode, principal: ServicePrincipal) -> Result<Response, HttpError> {
    let tag = tag(&principal)?;
    Ok((status, tag, ApiJson(principal)).into_response())
}

/// The address of `principal`, the `Location` of its add.
fn location(principal: &ServicePrincipal) -> String {
    format!("/api/v1/org/service-principals/{}", principal.id)
}

/// The holdings of a principal in plain words, for the in-use sentence; `details.holdings` keeps
/// the table names for programs.
pub(crate) fn holdings_words(tables: &[&str]) -> String {
    tables
        .iter()
        .map(|table| match *table {
            "org_grants" => "organization permissions",
            "org_role_bindings" => "organization roles",
            "team_members" => "team memberships",
            "grants" => "shares",
            "role_bindings" => "workspace roles",
            "workspace_members" => "workspace memberships",
            "agents" => "agents it owns",
            "owned" => "objects it owns",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A refusal as its answer.
fn refusal(refused: Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotFound => ApiError::not_found(),
        Refused::StaleVersion => ApiError::stale_version(),
        Refused::NameTaken(name) => ApiError::new(
            ErrorCode::Conflict,
            format!("A service principal named `{name}` exists."),
        )
        .with_class(SERVICE_PRINCIPAL_NAME_TAKEN, None)
        .with_hint("Choose another name."),
        Refused::Name { name, why } => why.into_api_error("service principal", "name", &name),
        Refused::InUse(tables) => {
            let named = holdings_words(&tables);
            let mut facts = Map::new();
            facts.insert(
                "holdings".to_owned(),
                Value::Array(tables.iter().map(|t| Value::from(*t)).collect()),
            );
            ApiError::new(
                ErrorCode::Conflict,
                format!("This service principal still has access that must be removed first: {named}."),
            )
            .with_class(PRINCIPAL_IN_USE, None)
            .with_hint(
                "Remove its roles and shares on each workspace's Access page and on the Organization page, take it \
                 out of its teams and workspaces and give the objects it owns another owner, then delete it; or \
                 deactivate it instead.",
            )
            .with_facts(facts)
        }
    })
}

/// `GET /api/v1/org/service-principals`: one page by name, then id.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<ServicePrincipal>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let mut tx = open(&api, signed.org_id).await?;
    let after = after.as_ref().map(|(key, id)| (key.as_str(), *id));
    let (items, more) = service_principal::list(&mut tx, signed.org_id, after, size)
        .await
        .map_err(db)?;
    commit(tx).await?;
    let next = if more {
        items.last().map(|p| {
            (
                krishiv_platform_types::names::name_key(&p.name),
                p.id.as_uuid(),
            )
        })
    } else {
        None
    };
    Ok(ApiJson(Page {
        items,
        next_page_token: next_token(next, &filters),
    }))
}

/// `GET /api/v1/org/service-principals/{service_principal}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let id = principal_id(path)?;
    let mut tx = open(&api, signed.org_id).await?;
    let found = service_principal::get(&mut tx, signed.org_id, id)
        .await
        .map_err(db)?;
    commit(tx).await?;
    found
        .ok_or_else(|| HttpError(ApiError::not_found()))
        .and_then(|p| answer(StatusCode::OK, p))
}

/// The record of a change to `principal`.
async fn record(
    context: &Context,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    principal: &ServicePrincipal,
) -> Result<(), HttpError> {
    let id = principal.id.to_string();
    context
        .record(
            tx,
            entry,
            Object {
                kind: "service_principal",
                id: Some(&id),
                name: Some(&principal.name),
            },
            &[],
        )
        .await
}

/// `POST /api/v1/org/service-principals`: makes a service principal, active; its answer is stored under the
/// request's key.
async fn create(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let made = service_principal::create(tx, org_id, &body)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        record(&context, tx, &org::SERVICE_PRINCIPAL_CREATE, &made).await?;
        let tag = tag(&made)?;
        let location = location(&made);
        let body = serde_json::to_value(&made).map_err(crate::routes::bad_json(
            "the service principal cannot be written as JSON",
        ))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, body)
            .location(location)
            .etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let object = Object {
        kind: "service_principal",
        id: None,
        name: asked_name(&body.name),
    };
    let stored = context
        .end(attempt, &org::SERVICE_PRINCIPAL_CREATE, object, &[], made)
        .await?;
    Ok(stored.into_response())
}

/// `PATCH /api/v1/org/service-principals/{service_principal}`: a rename.
async fn update(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(patch): ApiJson<Named>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = principal_id(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let (changed, wrote) = service_principal::rename(tx, org_id, id, &if_match, &patch)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        if wrote {
            record(&context, tx, &org::SERVICE_PRINCIPAL_UPDATE, &changed).await?;
        }
        Ok(changed)
    }
    .await;
    let object = Object {
        kind: "service_principal",
        id: Some(&sp),
        name: None,
    };
    let changed = context
        .end(attempt, &org::SERVICE_PRINCIPAL_UPDATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, changed)
}

/// Which state change a `:deactivate` or `:reactivate` makes.
#[derive(Clone, Copy)]
enum Turn {
    /// `:deactivate`.
    Off,
    /// `:reactivate`.
    On,
}

/// `POST ...:deactivate` or `...:reactivate`: the row as it is when nothing changed, with no record.
async fn turn(
    api: AuthApi,
    context: Context,
    path: Result<Path<String>, PathRejection>,
    turn: Turn,
) -> Result<Response, HttpError> {
    may_change(&context.signed)?;
    let id = principal_id(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let entry = match turn {
        Turn::Off => &org::SERVICE_PRINCIPAL_DEACTIVATE,
        Turn::On => &org::SERVICE_PRINCIPAL_REACTIVATE,
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let actor = context.signed.principal_id;
        let (principal, wrote) = match turn {
            Turn::Off => service_principal::deactivate(tx, org_id, id, actor).await,
            Turn::On => service_principal::reactivate(tx, org_id, id, actor).await,
        }
        .map_err(|e| store_failure(&e))?
        .map_err(refusal)?;
        if wrote {
            record(&context, tx, entry, &principal).await?;
        }
        Ok(principal)
    }
    .await;
    let object = Object {
        kind: "service_principal",
        id: Some(&sp),
        name: None,
    };
    let principal = context.end(attempt, entry, object, &[], made).await?;
    answer(StatusCode::OK, principal)
}

/// `POST /api/v1/org/service-principals/{service_principal}:deactivate`: its tokens and MCP token ids go.
async fn deactivate(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    turn(api, context, path, Turn::Off).await
}

/// `POST /api/v1/org/service-principals/{service_principal}:reactivate`: its old tokens stay deleted.
async fn reactivate(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    turn(api, context, path, Turn::On).await
}

/// `DELETE /api/v1/org/service-principals/{service_principal}`: refused while it holds rights (see the module
/// doc).
async fn delete(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = principal_id(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let gone = service_principal::delete(
            tx,
            org_id,
            id,
            &if_match,
            context.signed.principal_id,
            api.owned_kinds(),
        )
        .await
        .map_err(|e| store_failure(&e))?
        .map_err(refusal)?;
        record(&context, tx, &org::SERVICE_PRINCIPAL_DELETE, &gone).await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "service_principal",
        id: Some(&sp),
        name: None,
    };
    context
        .end(attempt, &org::SERVICE_PRINCIPAL_DELETE, object, &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/v1/org/service-principals/{service_principal}/tokens`: its live tokens, oldest first.
async fn list_tokens(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<Token>>, HttpError> {
    let signed = signed(signed_in)?;
    let id = principal_id(path)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.map(|(created_at, id)| token::After { created_at, id });
    let mut tx = open(&api, signed.org_id).await?;
    if service_principal::get(&mut tx, signed.org_id, id)
        .await
        .map_err(db)?
        .is_none()
    {
        return Err(HttpError(ApiError::not_found()));
    }
    let page = token::list(&mut tx, signed.org_id, id.as_uuid(), after.as_ref(), size)
        .await
        .map_err(credential_failure)?;
    commit(tx).await?;
    Ok(ApiJson(Page {
        items: page.tokens,
        next_page_token: next_token(page.next.map(|a| (a.created_at, a.id)), &filters),
    }))
}

/// `POST /api/v1/org/service-principals/{service_principal}/tokens`: a service token, its secret in this answer
/// once.
async fn create_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<NewToken>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let id = principal_id(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let principal = service_principal::held(tx, org_id, id)
            .await
            .map_err(db)?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        if principal.deactivated {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "The service principal is deactivated, so it cannot get a token.",
                )
                .with_class(PRINCIPAL_DEACTIVATED, None)
                .with_hint("Reactivate it first."),
            ));
        }
        let created = token::create_of_kind(
            tx,
            org_id,
            id.as_uuid(),
            TokenKind::Service,
            context.signed.presented,
            &body,
        )
        .await
        .map_err(credential_failure)?
        .map_err(token_refusal)?;
        let token_id = created.token.id.to_string();
        let scope = match created.token.scope {
            TokenScope::Read => "read",
            TokenScope::Run => "run",
            TokenScope::Write => "write",
        };
        context
            .record(
                tx,
                &org::SERVICE_TOKEN_CREATE,
                Object {
                    kind: "token",
                    id: Some(&token_id),
                    name: Some(&created.token.name),
                },
                &[
                    ("kind", "service"),
                    ("scope", scope),
                    ("service_principal", sp.as_str()),
                ],
            )
            .await?;
        Ok(created)
    }
    .await;
    let object = Object {
        kind: "token",
        id: None,
        name: asked_name(&body.name),
    };
    let created = context
        .end(
            attempt,
            &org::SERVICE_TOKEN_CREATE,
            object,
            &[("service_principal", sp.as_str())],
            made,
        )
        .await?;
    Ok((StatusCode::CREATED, ApiJson(created)).into_response())
}

/// `DELETE /api/v1/org/service-principals/{service_principal}/tokens/{token}`: ends one of its tokens.
async fn delete_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let (id, token_id) = token_path(path)?;
    let org_id = context.signed.org_id;
    let sp = id.to_string();
    let token_text = token_id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        if service_principal::get(tx, org_id, id)
            .await
            .map_err(db)?
            .is_none()
        {
            return Err(HttpError(ApiError::not_found()));
        }
        let Some(name) = token::delete(tx, org_id, id.as_uuid(), token_id)
            .await
            .map_err(credential_failure)?
        else {
            // Another principal's token and no token answer alike (hidden means absent).
            return Err(HttpError(ApiError::not_found()));
        };
        context
            .record(
                tx,
                &org::SERVICE_TOKEN_DELETE,
                Object {
                    kind: "token",
                    id: Some(&token_text),
                    name: Some(&name),
                },
                &[("service_principal", sp.as_str())],
            )
            .await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "token",
        id: Some(&token_text),
        name: None,
    };
    context
        .end(
            attempt,
            &org::SERVICE_TOKEN_DELETE,
            object,
            &[("service_principal", sp.as_str())],
            made,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
