// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the organization's OIDC providers (ID1-4): `GET`/`POST /api/v1/org/oidc-providers`
//! ([`org::OIDC_PROVIDERS`], [`org::OIDC_PROVIDER_CREATE`]) and `GET`/`PATCH`/`DELETE
//! /api/v1/org/oidc-providers/{provider}` ([`org::OIDC_PROVIDER`], [`org::OIDC_PROVIDER_UPDATE`],
//! [`org::OIDC_PROVIDER_DELETE`]), over [`crate::oidc_provider`]'s reads and changes.
//!
//! **Who.** An organization admin: each entry asks the role, and the router's access check decides it before a
//! handler runs. A change by a token needs scope `write` (section 3), as on the `/me/` routes.
//!
//! **A change** runs in one organization transaction with its audit record (`oidc_provider.create`, `.update`,
//! `.delete`; object `oidc_provider` with its id and name; details the issuer), so the row and the record commit
//! together. A `PATCH` that changes no field writes nothing and keeps the version.
//!
//! **The answers.** A provider with its `ETag` (the version; `If-Match` on `PATCH` and `DELETE`, `412` on
//! another); `201` with `Location` for an add, `204` for a delete. An add honours `Idempotency-Key` (`api.md`
//! section 1 item 4): its answer (status, body, `Location`, `ETag`; no secret, the body names only the secret's
//! reference) is stored in the add's own transaction, so a repeat of the key replays it. An unknown or malformed `{provider}` is `404`. A second
//! provider of an issuer is `409` [`ISSUER_TAKEN`]. Under `oidc_only`, a delete or a disable that would leave an
//! active organization admin with no way in is `409` [`ADMINS_WOULD_LOSE_ACCESS`], `details.admins` naming each
//! (`{id, name}`), nothing changed.
//!
//! **`POST .../{provider}:test`** ([`org::OIDC_PROVIDER_TEST`]) runs [`crate::oidc_sign_in::OidcClient::probe`]:
//! the provider's discovery and key set fetched afresh through `krishiv-platform-outbound`, each check `ok` or a
//! reason word. It changes nothing; it is recorded (`oidc_provider.test`). The provider is read in one
//! transaction and the record written in another, so no transaction stays open while the provider answers.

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
    ApiError, ErrorCode, FieldProblem, OidcProviderId, Page, PlatformId as _,
};
use serde_json::{Map, Value, json};

use crate::authn::Signed;
use crate::oidc_provider::{self, Refused};
use crate::oidc_sign_in::OidcClientError;
use crate::org::{self, NewOidcProvider, OidcProvider, OidcProviderPatch, ProviderTest};
use crate::own::{
    Context, ListQuery, Paging, asked_name, may_change, next_token, open, paging, signed,
};
use crate::routes::{AuthApi, commit, internal, store_failure};

/// The class of `409` when the organization has a provider of the issuer.
pub const ISSUER_TAKEN: &str = "KRISHIV_ISSUER_TAKEN";

/// The class of `409` when a change would leave an organization admin with no way in (section 6a rule 1a).
pub const ADMINS_WOULD_LOSE_ACCESS: &str = "KRISHIV_ADMINS_WOULD_LOSE_ACCESS";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &org::OIDC_PROVIDERS,
        &org::OIDC_PROVIDER_CREATE,
        &org::OIDC_PROVIDER,
        &org::OIDC_PROVIDER_UPDATE,
        &org::OIDC_PROVIDER_DELETE,
        &org::OIDC_PROVIDER_TEST,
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
        .mount(&org::OIDC_PROVIDERS, list)?
        .mount(&org::OIDC_PROVIDER_CREATE, create)?
        .mount(&org::OIDC_PROVIDER, get)?
        .mount(&org::OIDC_PROVIDER_UPDATE, update)?
        .mount(&org::OIDC_PROVIDER_DELETE, delete)?
        .mount(&org::OIDC_PROVIDER_TEST, test)
}

/// The provider of the path; `404` for one that is not a provider id.
fn provider_id(path: Result<Path<String>, PathRejection>) -> Result<OidcProviderId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse::<OidcProviderId>().ok())
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

/// A probe failure as a log cause: the client's word only in the form of an id or an enum, never a provider's text.
fn probe_cause(error: &OidcClientError) -> Cause {
    match error {
        OidcClientError::Unreachable(why) => {
            Cause::new("the provider cannot be reached: ").plain(why)
        }
        OidcClientError::Refused(why) => {
            Cause::new("the provider's answer is refused: ").plain(why)
        }
    }
}

/// A database refusal as its answer.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// The `ETag` of `provider`; a negative version is a broken row, answered `500` rather than hidden.
fn tag(provider: &OidcProvider) -> Result<ETag, HttpError> {
    u64::try_from(provider.version).map(ETag).map_err(|_| {
        internal(
            Cause::new("oidc provider ")
                .plain(&provider.id.to_string())
                .words(" has version ")
                .plain(&provider.version.to_string()),
        )
    })
}

/// A provider with its `ETag`, under `status`.
fn answer(status: StatusCode, provider: OidcProvider) -> Result<Response, HttpError> {
    let tag = tag(&provider)?;
    Ok((status, tag, ApiJson(provider)).into_response())
}

/// The address of `provider`, the `Location` of its add.
fn location(provider: &OidcProvider) -> String {
    format!("/api/v1/org/oidc-providers/{}", provider.id)
}

/// A refusal as its answer.
fn refusal(refused: Refused) -> HttpError {
    HttpError(match refused {
        Refused::NotFound => ApiError::not_found(),
        Refused::StaleVersion => ApiError::stale_version(),
        Refused::Invalid { field, problem } => ApiError::invalid_fields(
            format!("The {field} is refused."),
            vec![FieldProblem {
                field: field.to_owned(),
                problem,
            }],
        ),
        Refused::IssuerTaken => ApiError::new(
            ErrorCode::Conflict,
            "The organization has a provider of this issuer.",
        )
        .with_class(ISSUER_TAKEN, None)
        .with_hint("Change that provider instead of adding another."),
        Refused::AdminsWouldLoseAccess(admins) => {
            let count = admins.len();
            let list = admins
                .iter()
                .map(|a| json!({"id": a.id.to_string(), "name": a.name}))
                .collect::<Vec<_>>();
            let mut facts = Map::new();
            facts.insert("admins".to_owned(), Value::Array(list));
            ApiError::new(
                ErrorCode::Conflict,
                format!(
                    "{count} organization admin{} would have no way to sign in; `details.admins` names them.",
                    if count == 1 { "" } else { "s" }
                ),
            )
            .with_class(ADMINS_WOULD_LOSE_ACCESS, None)
            .with_hint(
                "Bind them to another enabled provider first, or change the sign-in setting.",
            )
            .with_facts(facts)
        }
    })
}

/// `GET /api/v1/org/oidc-providers`: one page by name, then id.
async fn list(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<OidcProvider>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let mut tx = open(&api, signed.org_id).await?;
    let after = after.as_ref().map(|(name, id)| (name.as_str(), *id));
    let (items, more) = oidc_provider::list(&mut tx, signed.org_id, after, size)
        .await
        .map_err(db)?;
    commit(tx).await?;
    let next = if more {
        items.last().map(|p| (p.name.clone(), p.id.as_uuid()))
    } else {
        None
    };
    Ok(ApiJson(Page {
        items,
        next_page_token: next_token(next, &filters),
    }))
}

/// `GET /api/v1/org/oidc-providers/{provider}`.
async fn get(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let id = provider_id(path)?;
    let mut tx = open(&api, signed.org_id).await?;
    let found = oidc_provider::get(&mut tx, signed.org_id, id)
        .await
        .map_err(db)?;
    commit(tx).await?;
    found
        .ok_or_else(|| HttpError(ApiError::not_found()))
        .and_then(|p| answer(StatusCode::OK, p))
}

/// The record of a change to `provider`.
async fn record(
    context: &Context,
    tx: &mut TenantTx,
    entry: &'static RouteEntry,
    provider: &OidcProvider,
) -> Result<(), HttpError> {
    let id = provider.id.to_string();
    context
        .record(
            tx,
            entry,
            Object {
                kind: "oidc_provider",
                id: Some(&id),
                name: Some(&provider.name),
            },
            &[("issuer", provider.issuer.as_str())],
        )
        .await
}

/// `POST /api/v1/org/oidc-providers`: adds a provider, enabled; its answer is stored under the request's key.
async fn create(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewOidcProvider>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let org_id = context.signed.org_id;
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let created = oidc_provider::create(tx, org_id, &body)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        record(&context, tx, &org::OIDC_PROVIDER_CREATE, &created).await?;
        let tag = tag(&created)?;
        let location = location(&created);
        let json = serde_json::to_value(&created)
            .map_err(|_| internal("the oidc provider cannot be written as JSON"))?;
        let stored = StoredAnswer::new(StatusCode::CREATED, json)
            .location(location)
            .etag(tag.text());
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let object = Object {
        kind: "oidc_provider",
        id: None,
        name: asked_name(&body.name),
    };
    let stored = context
        .end(attempt, &org::OIDC_PROVIDER_CREATE, object, &[], made)
        .await?;
    Ok(stored.into_response())
}

/// `PATCH /api/v1/org/oidc-providers/{provider}`.
async fn update(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    ApiJson(patch): ApiJson<OidcProviderPatch>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let id = provider_id(path)?;
    let org_id = context.signed.org_id;
    let provider = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let (changed, wrote) = oidc_provider::update_changed(tx, org_id, id, &if_match, &patch)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        if wrote {
            record(&context, tx, &org::OIDC_PROVIDER_UPDATE, &changed).await?;
        }
        Ok(changed)
    }
    .await;
    let object = Object {
        kind: "oidc_provider",
        id: Some(&provider),
        name: None,
    };
    let changed = context
        .end(attempt, &org::OIDC_PROVIDER_UPDATE, object, &[], made)
        .await?;
    answer(StatusCode::OK, changed)
}

/// `DELETE /api/v1/org/oidc-providers/{provider}`: its subjects stay bound.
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
    let id = provider_id(path)?;
    let org_id = context.signed.org_id;
    let provider = id.to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let gone = oidc_provider::delete(tx, org_id, id, &if_match)
            .await
            .map_err(db)?
            .map_err(refusal)?;
        record(&context, tx, &org::OIDC_PROVIDER_DELETE, &gone).await?;
        Ok(())
    }
    .await;
    let object = Object {
        kind: "oidc_provider",
        id: Some(&provider),
        name: None,
    };
    context
        .end(attempt, &org::OIDC_PROVIDER_DELETE, object, &[], made)
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /api/v1/org/oidc-providers/{provider}:test`: the provider's discovery and key set, fetched afresh.
async fn test(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    IdempotentRequest(reservation): IdempotentRequest,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    let id = provider_id(path)?;
    let org_id = context.signed.org_id;
    let mut tx = open(&api, org_id).await?;
    let provider = oidc_provider::get(&mut tx, org_id, id)
        .await
        .map_err(db)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    commit(tx).await?;
    let named = provider.id.to_string();
    // Before the change's transaction opens: the provider may take as long as the outbound deadline.
    let probed = api
        .oidc()
        .probe(&provider.issuer)
        .await
        .map_err(|e| internal(probe_cause(&e)));
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        let checks = probed?;
        record(&context, tx, &org::OIDC_PROVIDER_TEST, &provider).await?;
        let body = serde_json::to_value(ProviderTest { checks })
            .map_err(|_| internal("the provider test cannot be written as JSON"))?;
        let stored = StoredAnswer::new(StatusCode::OK, body);
        idempotency::store_answer(tx, reservation.as_ref(), &stored)
            .await
            .map_err(HttpError)?;
        Ok(stored)
    }
    .await;
    let object = Object {
        kind: "oidc_provider",
        id: Some(&named),
        name: Some(&provider.name),
    };
    let stored = context
        .end(attempt, &org::OIDC_PROVIDER_TEST, object, &[], made)
        .await?;
    Ok(stored.into_response())
}
