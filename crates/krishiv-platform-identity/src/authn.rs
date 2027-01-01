// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The authentication layer of the public listener: finds the console session or the bearer token a request
//! presents, on every request, and tells the later layers who sent it.
//!
//! **What it reads.** A request with an `Authorization` header is a token's: `Bearer <text>` is looked up with
//! [`token::find`] and the cookie is never read, because the frame skips the `Origin` check for such a
//! request, so a cookie must not ride along with it. Otherwise the [`session::COOKIE`] cookie is looked up
//! with [`session::find`]. Each lookup runs in a transaction under the organization the text names
//! (`tenancy.md` section 4 rule 7) and commits the `last_seen_at` / `last_used_at` move, which the lookup
//! makes at most once a minute.
//!
//! **What it tells.** A live credential inserts [`Signed`] (identity's own handlers read it: which session or token,
//! the stage, the scope) and the frame's [`Caller`]. A text that names nothing live (unknown, deleted, ended, its
//! person deactivated, malformed) inserts nothing: the request goes on as one without a credential, so a public
//! route such as `/auth/password` still answers a browser holding a stale cookie, and every route that needs a
//! principal answers `401` (section 8 row 6: a deleted token fails on the next request).
//!
//! **A token's cap travels with it** (Fable 6f0e991 P2). Section 3: a token's `scope` and workspace limit cap its
//! holder's grants. For a token the layer also inserts the frame's [`TokenCap`], which the access gate applies
//! before any `AccessCheck` (a scope that does not cover the route, or a workspace outside the limit, is `403`
//! class `KRISHIV_TOKEN_SCOPE`); the check then decides with the holder's grants. A session inserts none.
//! It inserts the frame's [`CallerToken`] too, so a write that rechecks its caller in its own transaction sees a token
//! revoked after the request was let in.
//!
//! **A restricted session** (`enrol`, section 6a rule 1) gets its [`Caller`], [`Signed`] and the frame's
//! [`Restricted`] marker. What it reaches is the route table's (section 6a rule 2): the router answers it `403`
//! with class `KRISHIV_SECOND_FACTOR_REQUIRED` on a credentialed route without [`krishiv_platform_api::RouteEntry::enrol`] (the five
//! entries of `me.rs` that read the caller and enrol a second step have it), and removes its [`Caller`] on a public
//! route, where it counts as no session. [`Signed`] stays, so sign-out ends it; any other public handler that
//! reads [`Signed`] checks its stage first.
//!
//! **Made for somebody else.** All tabs of a browser share the cookie, so a page one person left open would change
//! things as the person who signed in after them. A page names who it writes for in [`EXPECTED_PERSON_HEADER`]; a
//! cookie session's state-changing request that names anybody else, or nobody this can read, is answered `403`
//! class [`OTHER_PERSON`] here: before any handler, and before the request's `Idempotency-Key` is used. Without the
//! header nothing changes, and a token, which a browser never sends by itself, is not checked. The routes under
//! [`SIGN_IN_PATHS`] are left out: they are how one person follows another.

use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, COOKIE, USER_AGENT};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{
    Caller, CallerClient, CallerService, CallerSession, CallerToken, CapScope,
    EXPECTED_PERSON_HEADER, HttpError, OTHER_PERSON, Restricted, TokenCap,
};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId as _, SessionId, TokenId};
use uuid::Uuid;

use crate::common::{Presented, TokenKind, TokenScope};
use crate::credential::CredentialError;
use crate::routes::{AuthApi, store_failure};
use crate::session::{self, Stage};
use crate::token;

/// Signing in and out, setup, invitations and device codes: [`EXPECTED_PERSON_HEADER`] is not read there.
const SIGN_IN_PATHS: &str = "/api/v1/auth/";

/// The credential a request presented and what it found: inserted into the request's extensions by
/// [`authenticate`] for a live session or token. An `enrol` session has one on every route (sign-out reads it),
/// but on a public route it counts as no session (section 6a rule 2): a public handler other than sign-out that
/// reads this checks [`Signed::stage`] first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed {
    /// The organization.
    pub org_id: Uuid,
    /// The person or service principal.
    pub principal_id: Uuid,
    /// The session or the token.
    pub presented: Presented,
    /// A session's stage; `None` for a token.
    pub stage: Option<Stage>,
    /// A token's kind; `None` for a session.
    pub token_kind: Option<TokenKind>,
    /// A token's scope (section 3: it caps the holder's grants); `None` for a session, which has the holder's.
    pub scope: Option<TokenScope>,
    /// The workspaces a token is limited to; empty for a session and for a token of every workspace.
    pub workspaces: Vec<Uuid>,
    /// A token's end ([`token::Live::expires_at`]); `None` for a session and a token without end. A signed token made
    /// for this caller ends no later (token exchange note [R 6]).
    pub expires_at: Option<jiff::Timestamp>,
}

impl Signed {
    /// The request's session; `None` for a token.
    #[must_use]
    pub fn session(&self) -> Option<SessionId> {
        match self.presented {
            Presented::Session(id) => Some(id),
            Presented::Token(_) => None,
        }
    }

    /// Whether the caller is a service principal (a service or exchange token's) rather than a person (a session's,
    /// a personal or CLI token's).
    #[must_use]
    pub fn is_service(&self) -> bool {
        self.token_kind.is_some_and(TokenKind::is_service)
    }

    /// The request's token; `None` for a session.
    #[must_use]
    pub fn token(&self) -> Option<TokenId> {
        match self.presented {
            Presented::Token(id) => Some(id),
            Presented::Session(_) => None,
        }
    }
}

/// The layer: `ApiRouter::authenticate(axum::middleware::from_fn_with_state(api, authenticate))`.
pub async fn authenticate(
    State(api): State<AuthApi>,
    mut request: Request,
    next: Next,
) -> Response {
    let signed = match find(api.store(), request.headers()).await {
        Ok(signed) => signed,
        Err(e) => return failure(e).into_response(),
    };
    if let Some(signed) = signed {
        if made_for_another(&signed, &request) {
            return other_person().into_response();
        }
        if signed.stage == Some(Stage::Enrol) {
            request.extensions_mut().insert(Restricted);
        }
        request.extensions_mut().insert(Caller {
            org_id: signed.org_id,
            principal_id: signed.principal_id,
        });
        request.extensions_mut().insert(match signed.token_kind {
            None => CallerClient::Console,
            Some(TokenKind::Cli) => CallerClient::Cli,
            Some(TokenKind::Personal | TokenKind::Service | TokenKind::Exchange) => {
                CallerClient::Api
            }
        });
        if let Some(token) = signed.token() {
            request.extensions_mut().insert(CallerToken(token));
        }
        if let Some(scope) = signed.scope {
            request.extensions_mut().insert(TokenCap {
                scope: match scope {
                    TokenScope::Read => CapScope::Read,
                    TokenScope::Run => CapScope::Run,
                    TokenScope::Write => CapScope::Write,
                },
                workspaces: signed.workspaces.as_slice().into(),
            });
        }
        if let Some(session) = signed.session() {
            request
                .extensions_mut()
                .insert(CallerSession(session.as_uuid()));
        }
        if signed.is_service() {
            request.extensions_mut().insert(CallerService);
        }
        request.extensions_mut().insert(signed);
    }
    next.run(request).await
}

/// Whether `request` would change something as `signed` although it was made for another person. A value that is no
/// person's id names nobody, so it is another one.
fn made_for_another(signed: &Signed, request: &Request) -> bool {
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if safe || signed.session().is_none() || request.uri().path().starts_with(SIGN_IN_PATHS) {
        return false;
    }
    request
        .headers()
        .get_all(EXPECTED_PERSON_HEADER)
        .iter()
        .any(|value| {
            let person = value
                .to_str()
                .ok()
                .and_then(|text| text.parse::<PersonId>().ok());
            person.is_none_or(|id| id.as_uuid() != signed.principal_id)
        })
}

fn other_person() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "Somebody else is signed in now. Nothing was changed.",
        )
        .with_class(OTHER_PERSON, None)
        .with_hint("Load the page again to go on as the person who is signed in."),
    )
}

/// Why a lookup failed: the database, not the credential.
enum Failure {
    Store(krishiv_platform_store::StoreError),
    Credential(CredentialError),
}

fn failure(error: Failure) -> HttpError {
    match error {
        Failure::Store(e) => store_failure(&e),
        Failure::Credential(CredentialError::Store(e)) => {
            store_failure(&krishiv_platform_store::StoreError::Database(e))
        }
        Failure::Credential(_) => crate::routes::internal("a credential check failed"),
    }
}

/// The live credential of `headers`; `None` when it presents none or one that names nothing live.
async fn find(store: &Store, headers: &HeaderMap) -> Result<Option<Signed>, Failure> {
    if let Some(value) = headers.get(AUTHORIZATION) {
        let Some(text) = value.to_str().ok().and_then(bearer) else {
            return Ok(None);
        };
        let Some((_, org_id)) = token::parse(text) else {
            return Ok(None);
        };
        let client = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
        let mut tx = store.organization(org_id).await.map_err(Failure::Store)?;
        let live = token::find(&mut tx, text, client)
            .await
            .map_err(Failure::Credential)?;
        tx.commit().await.map_err(Failure::Store)?;
        return Ok(live.map(|t| Signed {
            org_id: t.org_id,
            principal_id: t.principal_id,
            presented: Presented::Token(t.id),
            stage: None,
            token_kind: Some(t.kind),
            scope: Some(t.scope),
            workspaces: t.workspaces,
            expires_at: t.expires_at,
        }));
    }
    let Some(text) = cookie(headers, session::COOKIE) else {
        return Ok(None);
    };
    let Some(org_id) = session::org_of(text) else {
        return Ok(None);
    };
    let mut tx = store.organization(org_id).await.map_err(Failure::Store)?;
    let live = session::find(&mut tx, text)
        .await
        .map_err(Failure::Credential)?;
    tx.commit().await.map_err(Failure::Store)?;
    Ok(live.map(|s| Signed {
        org_id: s.org_id,
        principal_id: s.principal_id,
        presented: Presented::Session(s.id),
        stage: Some(s.stage),
        token_kind: None,
        scope: None,
        workspaces: Vec::new(),
        expires_at: None,
    }))
}

/// The text of `Bearer <text>` (the scheme in any case, RFC 9110 section 11.1).
fn bearer(value: &str) -> Option<&str> {
    let (scheme, text) = value.split_once(' ')?;
    let text = text.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !text.is_empty()).then_some(text)
}

/// The value of the first cookie `name` among the request's `Cookie` headers.
pub(crate) fn cookie<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(k, v)| (k == name).then_some(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn bearer_takes_the_scheme_in_any_case_and_nothing_else() {
        assert_eq!(bearer("Bearer kpat_x"), Some("kpat_x"));
        assert_eq!(bearer("bearer  kpat_x "), Some("kpat_x"));
        assert_eq!(bearer("Basic kpat_x"), None);
        assert_eq!(bearer("Bearer "), None);
        assert_eq!(bearer("Bearer"), None);
    }

    #[test]
    fn the_session_cookie_is_found_among_others() {
        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_static("a=1; krishiv_session=kses_x"),
        );
        headers.append(COOKIE, HeaderValue::from_static("krishiv_session=second"));
        assert_eq!(cookie(&headers, session::COOKIE), Some("kses_x"));
        assert_eq!(cookie(&headers, "krishiv_step"), None);
    }
}
