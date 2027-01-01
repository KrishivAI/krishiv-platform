// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in through an organization's OIDC provider, its second half (section 6 the callback row, section 6a rule 5
//! (d); ID1-4 part 1a slice 2b): `GET /api/v1/auth/oidc/{provider}/callback` ([`auth::OIDC_CALLBACK`]), where the
//! provider sends the browser back with a code.
//!
//! **What is checked before the provider is asked**, each a refusal of its own ([`Refusal`]): a `state` this
//! install signed and that has not lapsed ([`open_state`]); its organization the install's (`tenancy.md` section 4
//! rule 7; the open edition has one); its provider the one of the path; the `__Host-krishiv_oidc` cookie present and
//! hashing to the one in `state` (D 5); its `next` passing [`check_next`] again (a reader of `install_settings` can
//! sign a `state`, so nothing in it is taken on the MAC alone; [`crate::oidc_sign_in`]'s module doc); no `error`
//! from the provider and a `code`; the provider still enabled (read once here, before the exchange, as the spec
//! row words it; a provider disabled during the exchange is not read again by the bind).
//!
//! **Then the token exchange** ([`OidcClient::redeem`](crate::oidc_sign_in::OidcClient::redeem), with the cookie's
//! value as the PKCE `code_verifier`), and two checks of the answer here, whatever the client checked: `iss` is the
//! provider's issuer and the nonce hashes to the one in `state`.
//!
//! **The bind (section 2 rule 3), in one transaction with the session and the record.** A subject already bound signs
//! its person in when that person is `active`, uses up their live one-use link and ends their `enrol` sessions: a
//! person who wants a password again asks an admin for a new link. An unknown subject binds to the one `pending`
//! person whose `email_key` is the token's email, who has no subject yet, when the token says `email_verified: true`,
//! or has no `email_verified` and the provider owns its email domains (an explicit `false` binds nobody); the bind
//! writes `(issuer, subject)`, makes the person `active` and voids their unused invitation code (the person is in; a
//! later `:accept` would act on an active person). Anything else binds nobody and creates nothing. The pending row is
//! locked and read again under the lock, so two subjects with one address bind one person once: the second callback
//! waits on the lock, finds the person no longer `pending` and its own subject bound to nobody, and is
//! [`Refusal::NotAdded`] (a second subject binds nothing). The same new subject in two callbacks at once (two
//! browsers) binds once, and the second, finding the person no longer `pending`, reads the subject again and signs the
//! person in as for a subject already bound. [`Refusal::Raced`] is left for one subject arriving with two different
//! pending addresses, whose second insert conflicts on `(org_id, issuer, subject)`. The bind looks the subject up and
//! writes it under the provider row's issuer, which the token's was checked against.
//!
//! **What the browser gets.** A sign-in is a `full` session (section 6a rule 4: an OIDC sign-in is never `enrol`,
//! the provider owns the second step) and `303` to `next`, else `/`. A refusal is `303` to the sign-in page:
//! `/login?error=not_added` for a subject that binds to no person and for a deactivated person, the same for both
//! (section 6a rule 5 (d)), `/login?error=unavailable` when the provider does not answer, and
//! `/login?error=start_again` for every other refusal, a token the client refuses included
//! ([`Refusal::TokenRefused`]: a bad signature or a token of another client is no outage). Every redirect clears
//! the cookie. The client's error behind `unavailable` or `token_refused` (a wrong client secret, a used code) is
//! never sent: the frame logs it beside the support id ([`AnswerCause`]). An unknown or malformed provider id, and
//! an install before `init`, are `404` as at `:begin`.
//!
//! **The records.** A sign-in writes `session.sign_in` `allowed` with the person, `method = oidc` and whether this
//! callback bound them; a refusal writes it `denied` with the [`Refusal`]'s word and no person (section 5.1 rule 3),
//! counted by section 5.4 by its source address: the name tried is not known before the token, so the OIDC
//! refusals of one address share one key.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{AnswerCause, ApiQuery, HttpError};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, OidcProviderId, PersonId, PlatformId as _, SupportId};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth;
use crate::authn::cookie;
use crate::oidc_sign_in::{
    COOKIE, IdClaims, OidcClientError, TokenRequest, check_next, clear_cookie, hash, open_state,
    redirect_uri,
};
use crate::org::OidcProvider;
use crate::routes::{AuthApi, Caller, action, commit, internal, store_failure};
use crate::session::{self, Origin, Stage};

/// Where a refusal sends the browser when no person binds, or the person is deactivated.
pub const NOT_ADDED: &str = "/login?error=not_added";

/// Where a refusal sends the browser when the provider gave nothing.
pub const UNAVAILABLE: &str = "/login?error=unavailable";

/// Where every other refusal sends the browser.
pub const START_AGAIN: &str = "/login?error=start_again";

/// The query the provider sends back (OpenID Connect Core 1.0 sections 3.1.2.5 and 3.1.2.6). Other parameters
/// (`iss`, `scope`, `session_state`, ...) are ignored.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Why a callback signed nobody in: the audit record's reason word. The browser is told only [`Refusal::location`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No `state`, a malformed query, a `state` this install did not sign or that has lapsed, or no key.
    State,
    /// The `state` names another organization.
    Organization,
    /// The `state` names another provider than the path.
    Provider,
    /// The cookie is absent or does not hash to the one in `state`.
    Cookie,
    /// The `state`'s `next` is not a path of this origin.
    Next,
    /// The provider sent `error` (the person declined, or the provider refused).
    ProviderError,
    /// No `code`.
    NoCode,
    /// The provider is disabled or deleted since `:begin`.
    ProviderOff,
    /// The token exchange gave nothing: the provider did not answer.
    Unreachable,
    /// The provider answered with a token the client refuses (its signature, `aud`, `azp` or `exp`).
    TokenRefused,
    /// The ID token's `iss` is not the provider's issuer.
    Issuer,
    /// The ID token's nonce is absent or not the one `:begin` sent.
    Nonce,
    /// No person binds: an unknown subject with no pending person that rule 3 accepts.
    NotAdded,
    /// The subject's person is not `active`.
    Deactivated,
    /// Another callback bound the subject between the read and the write.
    Raced,
}

impl Refusal {
    /// The reason word of the audit record.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::State => "state_invalid",
            Self::Organization => "state_organization",
            Self::Provider => "state_provider",
            Self::Cookie => "cookie_mismatch",
            Self::Next => "next_refused",
            Self::ProviderError => "provider_error",
            Self::NoCode => "no_code",
            Self::ProviderOff => "provider_disabled",
            Self::Unreachable => "provider_unreachable",
            Self::TokenRefused => "token_refused",
            Self::Issuer => "issuer_mismatch",
            Self::Nonce => "nonce_mismatch",
            Self::NotAdded => "not_added",
            Self::Deactivated => "deactivated",
            Self::Raced => "subject_raced",
        }
    }

    /// Where the browser goes.
    #[must_use]
    pub const fn location(self) -> &'static str {
        match self {
            Self::NotAdded | Self::Deactivated => NOT_ADDED,
            Self::Unreachable => UNAVAILABLE,
            _ => START_AGAIN,
        }
    }
}

/// What a callback that got as far as the provider learned: the provider row and the checked claims.
struct Redeemed {
    provider: OidcProvider,
    claims: IdClaims,
    next: Option<String>,
}

/// The person a callback signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signed {
    /// The person.
    pub principal_id: Uuid,
    /// Whether this callback bound the subject (the person was `pending`).
    pub bound: bool,
}

/// Why a callback stopped: a refusal the browser is told of, or a failure of this side.
enum Stop {
    Refused(Refusal),
    /// A refusal for a reason the browser is not told and the frame logs (the OIDC client's error).
    RefusedFor(Refusal, Cause),
    Failed(HttpError),
}

impl From<Refusal> for Stop {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// `GET /api/v1/auth/oidc/{provider}/callback` (the module doc).
pub(crate) async fn callback(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    query: Result<ApiQuery<CallbackQuery>, HttpError>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::OIDC_CALLBACK.path, from.address) {
        return Ok(refused.into_response());
    }
    let not_found = || HttpError(ApiError::not_found());
    let provider_id: OidcProviderId = path
        .ok()
        .and_then(|Path(text)| text.parse().ok())
        .ok_or_else(not_found)?;
    let org_id = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?
        .org_id;
    let support = support.map(|Extension(s)| s.to_string());
    let query = query.map(|ApiQuery(q)| q).ok();

    let redeemed = match redeem(&api, org_id, provider_id, &headers, query).await {
        Ok(redeemed) => redeemed,
        Err(Stop::Refused(refusal)) => {
            return refuse(
                &api,
                org_id,
                provider_id,
                refusal,
                &from,
                support.as_deref(),
            )
            .await;
        }
        Err(Stop::RefusedFor(refusal, cause)) => {
            let mut answer = refuse(
                &api,
                org_id,
                provider_id,
                refusal,
                &from,
                support.as_deref(),
            )
            .await?;
            answer.extensions_mut().insert(AnswerCause {
                code: refusal.reason(),
                cause,
            });
            return Ok(answer);
        }
        Err(Stop::Failed(e)) => return Err(e),
    };

    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let signed = match bind(&mut tx, org_id, &redeemed.provider, &redeemed.claims).await {
        Ok(Ok(signed)) => signed,
        Ok(Err(refusal)) => {
            // The transaction is dropped (rolled back), so a refusal leaves nothing; the refusal's record goes in a
            // transaction of its own.
            drop(tx);
            return refuse(
                &api,
                org_id,
                provider_id,
                refusal,
                &from,
                support.as_deref(),
            )
            .await;
        }
        Err(_) => return Err(internal("the sign-in did not finish")),
    };
    let address = from.address.map(|a| a.to_string());
    let origin = Origin {
        client: from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let opened = session::open(&mut tx, org_id, signed.principal_id, Stage::Full, &origin)
        .await
        .map_err(|_| internal("the session did not open"))?;

    let person = PersonId::from_uuid(signed.principal_id).to_string();
    let provider_text = provider_id.to_string();
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::OIDC_CALLBACK),
        RecordOutcome::Allowed,
    );
    record.principal = Some(Party {
        id: &person,
        name: None,
        kind: PrincipalKind::Person,
    });
    record.object = Some(Object {
        kind: "oidc_provider",
        id: Some(&provider_text),
        name: Some(&redeemed.provider.name),
    });
    let details = [
        ("method", "oidc"),
        ("state", "signed_in"),
        ("bound", if signed.bound { "true" } else { "false" }),
    ];
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support.as_deref();
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;

    let location = redeemed.next.as_deref().unwrap_or("/");
    see_other(
        location,
        Some(&session::set_cookie(&opened.text, opened.stage)),
    )
}

/// The checks before the bind (the module doc's first two paragraphs), in their order.
async fn redeem(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: OidcProviderId,
    headers: &HeaderMap,
    query: Option<CallbackQuery>,
) -> Result<Redeemed, Stop> {
    let query = query.ok_or(Refusal::State)?;
    let key = api
        .store()
        .oidc_state_key()
        .await
        .map_err(|e| Stop::Failed(store_failure(&e)))?
        .ok_or(Refusal::State)?;
    let state = query.state.as_deref().ok_or(Refusal::State)?;
    let claims =
        open_state(&key, state, jiff::Timestamp::now().as_second()).ok_or(Refusal::State)?;
    if claims.org_id != org_id.to_string() {
        return Err(Refusal::Organization.into());
    }
    if claims.provider_id != provider_id.as_uuid().to_string() {
        return Err(Refusal::Provider.into());
    }
    let verifier = cookie(headers, COOKIE)
        .filter(|value| hash(value) == claims.cookie_hash)
        .ok_or(Refusal::Cookie)?;
    if claims
        .next
        .as_deref()
        .is_some_and(|next| check_next(next).is_err())
    {
        return Err(Refusal::Next.into());
    }
    if query.error.is_some() {
        return Err(Refusal::ProviderError.into());
    }
    let code = query.code.as_deref().ok_or(Refusal::NoCode)?;

    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| Stop::Failed(store_failure(&e)))?;
    let provider = crate::oidc_provider::get(&mut tx, org_id, provider_id)
        .await
        .map_err(|_| Stop::Failed(internal("the provider did not load")))?;
    commit(tx).await.map_err(Stop::Failed)?;
    let provider = provider.filter(|p| p.enabled).ok_or(Refusal::ProviderOff)?;

    // The organization's transaction is closed while the provider is asked.
    let redirect = redirect_uri(&api.origin(), provider_id);
    let request = TokenRequest {
        org_id: krishiv_platform_types::OrgId::from_uuid(org_id),
        issuer: &provider.issuer,
        client_id: &provider.client_id,
        client_secret_ref: &provider.client_secret_ref,
        code,
        redirect_uri: &redirect,
        code_verifier: verifier,
    };
    let id = api.oidc().redeem(&request).await.map_err(|e| {
        // Only the length of the client's word: it can carry a provider's text, which can have an id's form.
        let (refusal, cause) = match &e {
            OidcClientError::Unreachable(why) => (
                Refusal::Unreachable,
                Cause::new("the provider cannot be reached: ").length_of(why),
            ),
            OidcClientError::Refused(why) => (
                Refusal::TokenRefused,
                Cause::new("the provider's answer is refused: ").length_of(why),
            ),
        };
        Stop::RefusedFor(refusal, cause)
    })?;
    if id.issuer != provider.issuer {
        return Err(Refusal::Issuer.into());
    }
    if id.nonce.as_deref().map(hash).as_deref() != Some(claims.nonce_hash.as_str()) {
        return Err(Refusal::Nonce.into());
    }
    Ok(Redeemed {
        provider,
        claims: id,
        next: claims.next,
    })
}

/// Section 2 rule 3 in the caller's organization transaction (the module doc): the person a subject signs in, or
/// why none. A refusal may follow writes ([`Refusal::Raced`] comes after the subject's insert): a caller rolls the
/// transaction back on any refusal.
///
/// # Errors
/// A database refusal.
pub async fn bind(
    conn: &mut PgConnection,
    org_id: Uuid,
    provider: &OidcProvider,
    claims: &IdClaims,
) -> Result<Result<Signed, Refusal>, sqlx::Error> {
    // The provider's issuer, which `redeem`'s caller checked the token's against: a later caller cannot bind
    // under an issuer the provider row does not have.
    let issuer = provider.issuer.as_str();
    if let Some(known) = bound_person(conn, org_id, issuer, &claims.subject).await? {
        return Ok(known);
    }

    // The provider mark stands in for an absent claim only; an explicit `false` never binds (spec section 2
    // rule 3 and its test row F 19).
    let verified = match claims.email_verified {
        Some(verified) => verified,
        None => provider.owns_email_domains,
    };
    let Some(email) = claims.email.as_deref().filter(|_| verified) else {
        return Ok(Err(Refusal::NotAdded));
    };
    // Locked, and `state` read again under the lock: a second callback for the same address waits here and then
    // finds the person `active`.
    let pending: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.id FROM principals p \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'pending' AND p.email_key = $2 \
           AND NOT EXISTS (SELECT 1 FROM oidc_subjects s WHERE s.org_id = p.org_id AND s.principal_id = p.id) \
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(krishiv_platform_types::names::email_key(email))
    .fetch_optional(&mut *conn)
    .await?;
    let Some(principal_id) = pending else {
        // Another callback for this subject may have bound the person while this one waited on the lock (one
        // person finishing a first sign-in in two browsers): this statement sees its commit, so answer as for a
        // subject already bound.
        return Ok(bound_person(conn, org_id, issuer, &claims.subject)
            .await?
            .unwrap_or(Err(Refusal::NotAdded)));
    };
    let inserted = sqlx::query(
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, $2, $3, $4) \
         ON CONFLICT DO NOTHING",
    )
    .bind(org_id)
    .bind(issuer)
    .bind(&claims.subject)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    if inserted.rows_affected() == 0 {
        return Ok(Err(Refusal::Raced));
    }
    // The locked read above keeps the person `pending`; the guard keeps the update right should that read change
    // (the caller drops the transaction on a refusal, so the subject's insert goes with it).
    let activated = sqlx::query(
        "UPDATE principals SET state = 'active', version = version + 1 \
         WHERE org_id = $1 AND id = $2 AND state = 'pending'",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    if activated.rows_affected() == 0 {
        return Ok(Err(Refusal::Raced));
    }
    sqlx::query(
        "UPDATE invitations SET used_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND kind = 'invite' AND used_at IS NULL",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    // A session their invitation opened under another sign-in setting must not go on as the active person's.
    session::end_enrol(conn, org_id, principal_id).await?;
    Ok(Ok(Signed {
        principal_id,
        bound: true,
    }))
}

/// The person `(issuer, subject)` is bound to, locked: signed in when `active`, with their live one-use link used up
/// and their `enrol` sessions ended, else [`Refusal::Deactivated`], with nothing written; `None` when the subject is
/// bound to nobody.
async fn bound_person(
    conn: &mut PgConnection,
    org_id: Uuid,
    issuer: &str,
    subject: &str,
) -> Result<Option<Result<Signed, Refusal>>, sqlx::Error> {
    let known: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT p.id, p.state FROM oidc_subjects s \
         JOIN principals p ON p.org_id = s.org_id AND p.id = s.principal_id \
         WHERE s.org_id = $1 AND s.issuer = $2 AND s.subject = $3 \
         FOR UPDATE OF p",
    )
    .bind(org_id)
    .bind(issuer)
    .bind(subject)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((principal_id, state)) = known else {
        return Ok(None);
    };
    if state != "active" {
        return Ok(Some(Err(Refusal::Deactivated)));
    }
    crate::invitation::void(conn, org_id, principal_id).await?;
    session::end_enrol(conn, org_id, principal_id).await?;
    Ok(Some(Ok(Signed {
        principal_id,
        bound: false,
    })))
}

/// A refusal: its `denied` record (no person; counted by section 5.4), committed before the `303` to the sign-in
/// page.
async fn refuse(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: OidcProviderId,
    refusal: Refusal,
    from: &Caller,
    support: Option<&str>,
) -> Result<Response, HttpError> {
    let provider_text = provider_id.to_string();
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::OIDC_CALLBACK),
        RecordOutcome::Denied {
            chain: None,
            reason_class: Some(refusal.reason()),
        },
    );
    record.object = Some(Object {
        kind: "oidc_provider",
        id: Some(&provider_text),
        name: None,
    });
    let details = [("method", "oidc"), ("state", "failed")];
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let counted = match from.address {
        Some(source_address) => count_denial(
            &mut tx,
            &Denial::SignIn {
                source_address,
                name_hash: Sha256::digest(b"oidc").into(),
            },
            api.denial_minute(),
            record.id,
        )
        .await
        .map_err(|e| store_failure(&e))?,
        None => Verdict::Write,
    };
    if counted == Verdict::Write {
        write_record(&mut tx, &record)
            .await
            .map_err(|e| store_failure(&e))?;
    }
    commit(tx).await?;
    see_other(refusal.location(), None)
}

/// `303` to `location`, clearing the sign-in's cookie, and setting `session` when given.
fn see_other(location: &str, session: Option<&str>) -> Result<Response, HttpError> {
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(
        LOCATION,
        HeaderValue::from_str(location)
            .map_err(|_| internal("the redirect is not a header value"))?,
    );
    headers.append(
        SET_COOKIE,
        HeaderValue::from_str(&clear_cookie())
            .map_err(|_| internal("the clearing cookie is not a header value"))?,
    );
    if let Some(session) = session {
        headers.append(
            SET_COOKIE,
            HeaderValue::from_str(session)
                .map_err(|_| internal("the session cookie is not a header value"))?,
        );
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_added_and_deactivated_read_the_same() {
        assert_eq!(
            Refusal::NotAdded.location(),
            Refusal::Deactivated.location()
        );
        assert_eq!(Refusal::NotAdded.location(), NOT_ADDED);
        assert_eq!(Refusal::Unreachable.location(), UNAVAILABLE);
        for other in [
            Refusal::State,
            Refusal::Organization,
            Refusal::Provider,
            Refusal::Cookie,
            Refusal::Next,
            Refusal::ProviderError,
            Refusal::NoCode,
            Refusal::ProviderOff,
            Refusal::Issuer,
            Refusal::Nonce,
            Refusal::Raced,
            Refusal::TokenRefused,
        ] {
            assert_eq!(other.location(), START_AGAIN, "{other:?}");
        }
    }

    #[test]
    fn the_reason_words_differ() {
        let all = [
            Refusal::State,
            Refusal::Organization,
            Refusal::Provider,
            Refusal::Cookie,
            Refusal::Next,
            Refusal::ProviderError,
            Refusal::NoCode,
            Refusal::ProviderOff,
            Refusal::Unreachable,
            Refusal::TokenRefused,
            Refusal::Issuer,
            Refusal::Nonce,
            Refusal::NotAdded,
            Refusal::Deactivated,
            Refusal::Raced,
        ];
        let mut words: Vec<_> = all.iter().map(|r| r.reason()).collect();
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), all.len());
    }
}
