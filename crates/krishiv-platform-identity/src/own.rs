// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the caller's own profile, sessions and tokens (section 6 row 3, ID1-3): `GET` and `PATCH
//! /api/v1/me` ([`me::ME`], [`me::ME_UPDATE`]; the read and the write are [`crate::profile`]'s), `POST
//! /api/v1/auth/sign-out` ([`auth::SIGN_OUT`]), `GET`/`POST /api/v1/me/tokens` and `DELETE
//! /api/v1/me/tokens/{token}` ([`me::TOKENS`], [`me::TOKEN_CREATE`], [`me::TOKEN_DELETE`]), `GET
//! /api/v1/me/sessions`, `DELETE /api/v1/me/sessions/{session}` and `POST /api/v1/me/sessions:revoke-all`
//! ([`me::SESSIONS`], [`me::SESSION_DELETE`], [`me::SESSIONS_REVOKE_ALL`]), and `POST
//! /api/v1/me/credentials/recovery:regenerate` ([`me::RECOVERY_REGENERATE`]).
//!
//! Each reads the request's [`Signed`] from the authentication layer ([`crate::authn`]) and works in a transaction
//! under its organization; a change writes its audit record in the same transaction. Only a console session makes a
//! token (section 3, "A credential is made or removed only from a console session"): a token is `403`
//! [`SESSION_REQUIRED`]. A token changes something here only with scope `write` (section 3: `read` is `GET`s, `run`
//! adds job runs): else `403` [`TOKEN_SCOPE`].
//!
//! [`OwnPrincipal`] is the access check of the `/me/` routes until the access module's decision (ID1-6) is
//! composed: every signed-in caller may use their own principal, and it decides nothing else.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{IF_MATCH, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiJson, ApiQuery, Caller, ETag, HttpError, IfMatch, RouteEntry, page};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{
    AuditRecord, Client, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable,
    write_record,
};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId,
    ServicePrincipalId, SessionId, SupportId, TokenId,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::authn::Signed;
use crate::common::{NewToken, Presented, TokenKind, TokenScope};
use crate::credential::CredentialError;
use crate::credential::recovery::RegenerateRefused;
use crate::routes::{AuthApi, Caller as From, action, commit, internal, store_failure};
use crate::session::{self, Stage};
use crate::token::{self, Refused};
use crate::{auth, me, profile};

/// The class of `403` when a token asks for what only a console session does (section 3).
pub const SESSION_REQUIRED: &str = "KRISHIV_SESSION_REQUIRED";

/// The class of `400` when a console session asks `DELETE /me/tokens/current` to end the token it does not have.
pub const NOT_A_TOKEN: &str = "KRISHIV_NOT_A_TOKEN";

/// The class of `403` when a token's scope does not cover a change (section 3: `read` and `run` change nothing here;
/// the frame's access gate answers it first, from the request's `TokenCap`).
pub use krishiv_platform_api::TOKEN_SCOPE;

/// The class of `409` when new recovery codes are asked for by a person with no second step for them to replace.
pub const NO_SECOND_STEP: &str = "KRISHIV_NO_SECOND_STEP";

/// The class of `403` when a service principal or an agent changes its own name (an organization admin's to change).
pub const NAME_ADMIN_ONLY: &str = "KRISHIV_NAME_ADMIN_ONLY";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &auth::SIGN_OUT,
        &me::ME,
        &me::ME_UPDATE,
        &me::TOKENS,
        &me::TOKEN_CREATE,
        &me::TOKEN_DELETE_CURRENT,
        &me::TOKEN_DELETE,
        &me::SESSIONS,
        &me::SESSION_DELETE,
        &me::SESSIONS_REVOKE_ALL,
        &me::RECOVERY_REGENERATE,
        &me::DEVICE_REQUEST,
        &me::DEVICE_APPROVE,
        &me::DEVICE_DENY,
    ]
}

/// Mounts [`entries`]; the router needs an access check first (the `/me/` entries need a grant).
///
/// # Errors
/// [`krishiv_platform_api::MountError`] as `ApiRouter::mount`.
pub fn mount<S>(
    router: krishiv_platform_api::ApiRouter<S>,
) -> Result<krishiv_platform_api::ApiRouter<S>, krishiv_platform_api::MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: axum::extract::FromRef<S>,
{
    router
        .mount(&auth::SIGN_OUT, sign_out)?
        .mount(&me::ME, get_me)?
        .mount(&me::ME_UPDATE, update_me)?
        .mount(&me::TOKENS, list_tokens)?
        .mount(&me::TOKEN_CREATE, create_token)?
        .mount(&me::TOKEN_DELETE_CURRENT, delete_current_token)?
        .mount(&me::TOKEN_DELETE, delete_token)?
        .mount(&me::SESSIONS, list_sessions)?
        .mount(&me::SESSION_DELETE, delete_session)?
        .mount(&me::SESSIONS_REVOKE_ALL, revoke_all)?
        .mount(&me::RECOVERY_REGENERATE, regenerate_recovery)
        .and_then(crate::device_routes::mount_me)
}

/// The access check of the `/me/` routes until the decision (ID1-6) is composed: `use` on `principal` (the
/// caller's own, which the handlers take from the [`Caller`], never from the path) for any signed-in caller;
/// anything else is refused, so a route that needs another grant is never served by this check. A token's scope
/// and workspace limit are applied by the frame's access gate before any check (the request's `TokenCap`), and
/// again by this module's handlers (`may_change`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OwnPrincipal;

impl AccessCheck for OwnPrincipal {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if verb == "use" && resource_kind == "principal" {
                Ok(())
            } else {
                Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "Nothing grants this yet.",
                ))
            }
        })
    }
}

/// What every change here needs from the request.
pub(crate) struct Context {
    pub(crate) signed: Signed,
    pub(crate) from: From,
    pub(crate) support: Option<String>,
}

impl Context {
    pub(crate) fn new(
        signed: Signed,
        headers: &HeaderMap,
        peer: Option<Extension<ConnectInfo<SocketAddr>>>,
        support: Option<Extension<SupportId>>,
    ) -> Self {
        Self {
            signed,
            from: From::of(headers, peer),
            support: support.map(|Extension(s)| s.to_string()),
        }
    }

    /// The caller's id as a record names it.
    fn principal(&self) -> String {
        if self.signed.is_service() {
            ServicePrincipalId::from_uuid(self.signed.principal_id).to_string()
        } else {
            PersonId::from_uuid(self.signed.principal_id).to_string()
        }
    }

    /// Writes `entry`'s record of a change to `object`, allowed.
    pub(crate) async fn record(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        object: Object<'_>,
        details: &[(&str, &str)],
    ) -> Result<(), HttpError> {
        self.write(tx, RecordTable::Organization, entry, object, details)
            .await
    }

    /// Writes `entry`'s record on the compute `compute` (its id's text) to the workspace of `tx`, allowed.
    pub(crate) async fn record_on_compute(
        &self,
        tx: &mut TenantTx,
        entry: &'static RouteEntry,
        compute: &str,
    ) -> Result<(), HttpError> {
        let object = Object {
            kind: "compute",
            id: Some(compute),
            name: None,
        };
        self.write(tx, RecordTable::Workspace, entry, object, &[])
            .await
    }

    async fn write(
        &self,
        tx: &mut TenantTx,
        table: RecordTable,
        entry: &'static RouteEntry,
        object: Object<'_>,
        details: &[(&str, &str)],
    ) -> Result<(), HttpError> {
        let principal = self.principal();
        let mut record =
            AuditRecord::new(Uuid::new_v4(), table, action(entry), RecordOutcome::Allowed);
        record.principal = Some(Party {
            id: &principal,
            name: None,
            kind: if self.signed.is_service() {
                PrincipalKind::Service
            } else {
                PrincipalKind::Person
            },
        });
        let token = self.signed.token().map(|t| t.to_string());
        record.token_id = token.as_deref();
        // The record's `session_id` is an engine session's; a console session is `client` `console`.
        record.client = Some(match self.signed.token_kind {
            None => Client::Console,
            Some(TokenKind::Cli) => Client::Cli,
            Some(TokenKind::Personal | TokenKind::Service) => Client::Api,
        });
        record.object = Some(object);
        record.details = details;
        record.client_ip = self.from.address;
        record.user_agent = self.from.user_agent.as_deref();
        record.support_id = self.support.as_deref();
        write_record(tx, &record)
            .await
            .map(|_| ())
            .map_err(|e| store_failure(&e))
    }
}

/// The [`Signed`] of a route that needs a principal: the access check ran, so the layer found one.
pub(crate) fn signed(signed: Option<Extension<Signed>>) -> Result<Signed, HttpError> {
    signed
        .map(|Extension(s)| s)
        .ok_or_else(|| HttpError(ApiError::new(ErrorCode::Unauthenticated, "Sign in first.")))
}

/// A change by a token needs scope `write`.
pub(crate) fn may_change(signed: &Signed) -> Result<(), HttpError> {
    match signed.scope {
        None | Some(TokenScope::Write) => Ok(()),
        Some(TokenScope::Read | TokenScope::Run) => Err(HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "This token's scope does not allow changes.",
            )
            .with_class(TOKEN_SCOPE, None)
            .with_hint("Use a console session or a token with scope `write`."),
        )),
    }
}

pub(crate) fn session_required() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "Only a console session can do this, not a token.",
        )
        .with_class(SESSION_REQUIRED, None)
        .with_hint("Sign in to the console and do it there."),
    )
}

pub(crate) fn credential_failure(error: CredentialError) -> HttpError {
    match error {
        CredentialError::Store(e) => {
            store_failure(&krishiv_platform_store::StoreError::Database(e))
        }
        _ => internal("a credential operation failed"),
    }
}

pub(crate) async fn open(api: &AuthApi, org_id: Uuid) -> Result<TenantTx, HttpError> {
    api.store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))
}

/// `204` that also clears the session cookie.
fn no_content_clearing() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    match HeaderValue::from_str(&session::clear_cookie()) {
        Ok(value) => {
            response.headers_mut().append(SET_COOKIE, value);
            response
        }
        Err(_) => internal("the clearing cookie is not a header value").into_response(),
    }
}

/// `POST /api/v1/auth/sign-out`: ends the request's session, full or restricted, records it, and clears the
/// cookie. Without a live session (none, an ended one, a token) it ends nothing, records nothing and still clears
/// the cookie, so the browser's state matches the server's.
async fn sign_out(
    State(api): State<AuthApi>,
    signed: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let Some(Extension(signed)) = signed else {
        return Ok(no_content_clearing());
    };
    let Some(id) = signed.session() else {
        return Ok(no_content_clearing());
    };
    let context = Context::new(signed, &headers, peer, support);
    let mut tx = open(&api, context.signed.org_id).await?;
    let ended = session::end(
        &mut tx,
        context.signed.org_id,
        context.signed.principal_id,
        id,
    )
    .await
    .map_err(credential_failure)?;
    if ended {
        let text = id.to_string();
        let stage = match context.signed.stage {
            Some(Stage::Enrol) => "enrol",
            _ => "full",
        };
        context
            .record(
                &mut tx,
                &auth::SIGN_OUT,
                Object {
                    kind: "session",
                    id: Some(&text),
                    name: None,
                },
                &[("stage", stage)],
            )
            .await?;
    }
    commit(tx).await?;
    Ok(no_content_clearing())
}

/// The caller with its version as the `ETag`; a negative version is a broken row, answered `500`.
fn me_answer(me: me::Me) -> Result<Response, HttpError> {
    let tag = u64::try_from(me.version)
        .map(ETag)
        .map_err(|_| internal("the caller's version is negative"))?;
    Ok((tag, ApiJson(me)).into_response())
}

/// `GET /api/v1/me`: the caller, also to an `enrol` session.
async fn get_me(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let me = profile::get(api.store(), signed.org_id, signed.principal_id)
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    me_answer(me)
}

/// `PATCH /api/v1/me`: the caller's theme, name or time zone under `If-Match`. A patch of no field writes nothing
/// and records nothing. The record names the fields changed.
async fn update_me(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(patch): ApiJson<me::MePatch>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    // A read token is refused before its `If-Match` is read.
    may_change(&context.signed)?;
    let if_match = IfMatch::parse(headers.get(IF_MATCH)).map_err(HttpError)?;
    let (org_id, principal_id) = (context.signed.org_id, context.signed.principal_id);
    let mut tx = open(&api, org_id).await?;
    let (me, wrote) = profile::update(&mut tx, org_id, principal_id, &if_match, &patch)
        .await
        .map_err(me_refusal)?
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if wrote {
        let fields = [
            ("theme", patch.theme.is_some()),
            ("name", patch.name.is_some()),
            ("time_zone", patch.time_zone.is_some()),
        ]
        .into_iter()
        .filter_map(|(field, set)| set.then_some(field))
        .collect::<Vec<_>>()
        .join(",");
        let kind = if context.signed.is_service() {
            "service_principal"
        } else {
            "person"
        };
        context
            .record(
                &mut tx,
                &me::ME_UPDATE,
                Object {
                    kind,
                    id: Some(&me.id),
                    name: Some(&me.name),
                },
                &[("fields", &fields)],
            )
            .await?;
    }
    commit(tx).await?;
    me_answer(me)
}

/// A refused patch of the caller as its answer.
fn me_refusal(error: profile::MeError) -> HttpError {
    let field = |field: &str, problem: String| {
        ApiError::invalid_fields(
            format!("The {field} is refused."),
            vec![FieldProblem {
                field: field.to_owned(),
                problem,
            }],
        )
    };
    HttpError(match error {
        profile::MeError::NameAdminOnly => ApiError::new(
            ErrorCode::PermissionDenied,
            "An organization admin changes a service principal's name.",
        )
        .with_class(NAME_ADMIN_ONLY, None),
        error @ profile::MeError::TimeZone(_) => field("time_zone", error.to_string()),
        profile::MeError::Invalid {
            field: name,
            problem,
        } => field(name, problem),
        profile::MeError::StaleVersion => ApiError::stale_version(),
        profile::MeError::Store(e) => return store_failure(&e),
    })
}

/// A list's query: paging only.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// One request's page: its size, the `(created_at, id)` it starts after, and the list's filters.
pub(crate) struct Paging {
    pub(crate) size: u32,
    pub(crate) after: Option<(String, Uuid)>,
    pub(crate) filters: String,
}

pub(crate) fn paging(query: &ListQuery, raw: Option<&str>) -> Result<Paging, HttpError> {
    let size = PageSize::new(query.page_size)?.get();
    let filters = page::filters_of(raw);
    let after = match &query.page_token {
        None => None,
        Some(token) => {
            let key = page::decode(token, &filters, jiff::Timestamp::now())?;
            let at = key.first().and_then(Value::as_str).map(str::to_owned);
            let id = key
                .get(1)
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            match (at, id) {
                (Some(at), Some(id)) => Some((at, id)),
                _ => {
                    return Err(HttpError(ApiError::invalid_fields(
                        "The page token is not one this server wrote.",
                        vec![FieldProblem {
                            field: "page_token".to_owned(),
                            problem: "is not valid".to_owned(),
                        }],
                    )));
                }
            }
        }
    };
    Ok(Paging {
        size,
        after,
        filters,
    })
}

pub(crate) fn next_token(next: Option<(String, Uuid)>, filters: &str) -> Option<PageToken> {
    next.map(|(at, id)| {
        page::encode(
            vec![Value::String(at), Value::String(id.to_string())],
            filters,
            jiff::Timestamp::now(),
        )
    })
}

/// `GET /api/v1/me/tokens`: the caller's live tokens, oldest first.
async fn list_tokens(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<crate::common::Token>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.map(|(created_at, id)| token::After { created_at, id });
    let mut tx = open(&api, signed.org_id).await?;
    let page = token::list(
        &mut tx,
        signed.org_id,
        signed.principal_id,
        after.as_ref(),
        size,
    )
    .await
    .map_err(credential_failure)?;
    commit(tx).await?;
    Ok(ApiJson(Page {
        items: page.tokens,
        next_page_token: next_token(page.next.map(|a| (a.created_at, a.id)), &filters),
    }))
}

/// `POST /api/v1/me/tokens`: a personal token, its secret in this answer once.
async fn create_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewToken>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    let mut tx = open(&api, context.signed.org_id).await?;
    let created = token::create_mine(
        &mut tx,
        context.signed.org_id,
        context.signed.principal_id,
        context.signed.presented,
        &body,
    )
    .await
    .map_err(credential_failure)?
    .map_err(token_refusal)?;
    let id = created.token.id.to_string();
    let scope = match created.token.scope {
        TokenScope::Read => "read",
        TokenScope::Run => "run",
        TokenScope::Write => "write",
    };
    context
        .record(
            &mut tx,
            &me::TOKEN_CREATE,
            Object {
                kind: "token",
                id: Some(&id),
                name: Some(&created.token.name),
            },
            &[("kind", "personal"), ("scope", scope)],
        )
        .await?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, ApiJson(created)).into_response())
}

pub(crate) fn token_refusal(refused: Refused) -> HttpError {
    let field = |name: &str, problem: &str, message: &str| {
        HttpError(ApiError::invalid_fields(
            message,
            vec![FieldProblem {
                field: name.to_owned(),
                problem: problem.to_owned(),
            }],
        ))
    };
    match refused {
        Refused::SessionRequired => session_required(),
        Refused::EndsInThePast => field(
            "expires_at",
            "is not in the future",
            "The token's end is not in the future.",
        ),
        Refused::PastLongest { max_days } => field(
            "expires_at",
            &format!("is more than {max_days} days away"),
            &format!("A token lives at most {max_days} days in this organization."),
        ),
        Refused::NotATime => field(
            "expires_at",
            "is not an RFC 3339 time with an offset",
            "The token's end is not a time.",
        ),
        Refused::Name => field(
            "name",
            "must be 1 to 255 characters with no control character",
            "The token's name is refused.",
        ),
        Refused::UnknownWorkspace { id } => field(
            "workspaces",
            &format!(
                "names {}, which is not a workspace of this organization",
                krishiv_platform_types::WorkspaceId::from_uuid(id)
            ),
            "A workspace the token is limited to does not exist.",
        ),
        Refused::NoEndForThisKind => field(
            "expires_at",
            "is required",
            "Only a service token may have no end.",
        ),
    }
}

/// `DELETE /api/v1/me/tokens/{token}`: ends one of the caller's tokens (the request's own too).
async fn delete_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    may_change(&context.signed)?;
    let Path(text) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let id: TokenId = text.parse().map_err(|_| HttpError(ApiError::not_found()))?;
    end_token(&api, &context, &me::TOKEN_DELETE, id).await
}

/// `DELETE /api/v1/me/tokens/current`: ends the token the request presents (the CLI's sign-out: `/auth/token`
/// answers no token id); a console session is refused `400` ([`NOT_A_TOKEN`]) and keeps its session.
async fn delete_current_token(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<StatusCode, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    let Presented::Token(id) = context.signed.presented else {
        return Err(HttpError(
            ApiError::new(
                ErrorCode::InvalidRequest,
                "The request presents a console session, not a token.",
            )
            .with_class(NOT_A_TOKEN, None)
            .with_hint("Sign out with `POST /api/v1/auth/sign-out`."),
        ));
    };
    may_change(&context.signed)?;
    end_token(&api, &context, &me::TOKEN_DELETE_CURRENT, id).await
}

/// Ends the caller's token `id` and records it as `entry`; another principal's token and no token are `404`.
async fn end_token(
    api: &AuthApi,
    context: &Context,
    entry: &'static RouteEntry,
    id: TokenId,
) -> Result<StatusCode, HttpError> {
    let mut tx = open(api, context.signed.org_id).await?;
    let deleted = token::delete(
        &mut tx,
        context.signed.org_id,
        context.signed.principal_id,
        id,
    )
    .await
    .map_err(credential_failure)?;
    let Some(name) = deleted else {
        // Another principal's token and no token answer alike (hidden means absent).
        return Err(HttpError(ApiError::not_found()));
    };
    let id_text = id.to_string();
    context
        .record(
            &mut tx,
            entry,
            Object {
                kind: "token",
                id: Some(&id_text),
                name: Some(&name),
            },
            &[],
        )
        .await?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/me/sessions`: the caller's live sessions, oldest first, the request's marked `current`.
async fn list_sessions(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<ApiJson<Page<me::Session>>, HttpError> {
    let signed = signed(signed_in)?;
    let Paging {
        size,
        after,
        filters,
    } = paging(&query, raw.as_deref())?;
    let after = after.map(|(created_at, id)| session::After { created_at, id });
    // A token's request has no current session; the nil id marks none.
    let current = signed
        .session()
        .unwrap_or_else(|| SessionId::from_uuid(Uuid::nil()));
    let mut tx = open(&api, signed.org_id).await?;
    let page = session::list(
        &mut tx,
        signed.org_id,
        signed.principal_id,
        current,
        after.as_ref(),
        size,
    )
    .await
    .map_err(credential_failure)?;
    commit(tx).await?;
    Ok(ApiJson(Page {
        items: page.sessions,
        next_page_token: next_token(page.next.map(|a| (a.created_at, a.id)), &filters),
    }))
}

/// `DELETE /api/v1/me/sessions/{session}`: ends one of the caller's sessions; ending the request's own also clears
/// its cookie.
async fn delete_session(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    may_change(&context.signed)?;
    let Path(text) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    let id: SessionId = text.parse().map_err(|_| HttpError(ApiError::not_found()))?;
    let mut tx = open(&api, context.signed.org_id).await?;
    let ended = session::end(
        &mut tx,
        context.signed.org_id,
        context.signed.principal_id,
        id,
    )
    .await
    .map_err(credential_failure)?;
    if !ended {
        return Err(HttpError(ApiError::not_found()));
    }
    let id_text = id.to_string();
    let current = context.signed.session() == Some(id);
    context
        .record(
            &mut tx,
            &me::SESSION_DELETE,
            Object {
                kind: "session",
                id: Some(&id_text),
                name: None,
            },
            &[("current", if current { "true" } else { "false" })],
        )
        .await?;
    commit(tx).await?;
    if current {
        Ok(no_content_clearing())
    } else {
        Ok(StatusCode::NO_CONTENT.into_response())
    }
}

/// `POST /api/v1/me/sessions:revoke-all`: sign out everywhere (section 3 rule 5): every session and CLI token of the
/// caller and every sign-in waiting for its second step, this request's session too; personal and service tokens
/// stay (a person deletes those on the Security page). Clears the cookie when a session asked.
async fn revoke_all(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    may_change(&context.signed)?;
    let mut tx = open(&api, context.signed.org_id).await?;
    let ended = session::end_all(&mut tx, context.signed.org_id, context.signed.principal_id)
        .await
        .map_err(credential_failure)?;
    let principal = context.principal();
    let count = ended.to_string();
    context
        .record(
            &mut tx,
            &me::SESSIONS_REVOKE_ALL,
            Object {
                kind: "principal",
                id: Some(&principal),
                name: None,
            },
            &[("ended", &count)],
        )
        .await?;
    commit(tx).await?;
    if context.signed.session().is_some() {
        Ok(no_content_clearing())
    } else {
        Ok(StatusCode::NO_CONTENT.into_response())
    }
}

/// `POST /api/v1/me/credentials/recovery:regenerate`: ten new recovery codes for the caller, the old ones ended, in
/// one transaction with its audit record (`credential.update`, object the caller, `kind` `recovery`). A token is
/// `403` [`SESSION_REQUIRED`]; a person with no passkey or one-time code is `409` [`NO_SECOND_STEP`].
async fn regenerate_recovery(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, support);
    let mut tx = open(&api, context.signed.org_id).await?;
    let codes = match crate::credential::recovery::regenerate(
        &mut tx,
        context.signed.org_id,
        context.signed.principal_id,
        context.signed.presented,
    )
    .await
    .map_err(credential_failure)?
    {
        Ok(codes) => codes,
        Err(RegenerateRefused::SessionRequired) => return Err(session_required()),
        Err(RegenerateRefused::NoSecondStep) => {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "Recovery codes replace a lost passkey or one-time code, and you have neither.",
                )
                .with_class(NO_SECOND_STEP, None)
                .with_hint("Add a passkey or a one-time code first."),
            ));
        }
    };
    let principal = context.principal();
    context
        .record(
            &mut tx,
            &me::RECOVERY_REGENERATE,
            Object {
                kind: "principal",
                id: Some(&principal),
                name: None,
            },
            &[("kind", "recovery")],
        )
        .await?;
    commit(tx).await?;
    Ok((
        StatusCode::OK,
        ApiJson(me::RecoveryCodes {
            recovery_codes: codes,
        }),
    )
        .into_response())
}
