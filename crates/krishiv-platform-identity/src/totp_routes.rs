// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Enrolling an authenticator app: `POST /api/v1/me/credentials/totp:begin` ([`me::TOTP_ADD_BEGIN`]) answers a new
//! seed once, `:finish` ([`me::TOTP_ADD_FINISH`]) takes one code from the app and stores the seed, sealed. A person
//! has at most one. As for a passkey, the first second step answers the recovery codes and an `enrol` session is
//! replaced by a full one, and the enrolment writes the person's `credential.enrolled` notice in its transaction. The
//! sign-in by a code is [`crate::recovery_routes`]'s. An install without a secrets store answers `503`: a seed is
//! never stored unsealed.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{FromRef, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError, RouteEntry};
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_store::{StoreError, ways_in};
use krishiv_platform_types::{
    ApiError, CredentialId, ErrorCode, PersonId, PlatformId as _, Secret,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::authn::Signed;
use crate::credential::passkey::{self, PasskeyError};
use crate::credential::totp::{self, Pending, SeedOf, SeedSealer, SeedUnavailable};
use crate::me::{self, Credential, CredentialKind, Enrolled, TotpConfirm, TotpEnrolment};
use crate::notice_routes::credential_enrolled;
use crate::own::{Context, second_step_not_allowed, session_required, signed};
use crate::passkey_routes::{append_cookie, use_invitation};
use crate::routes::{AuthApi, field, internal, store_failure};
use crate::session::{self, Live, Origin, Stage};
use crate::sign_in::PASSWORD_METHOD;

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&me::TOTP_ADD_BEGIN, &me::TOTP_ADD_FINISH]
}

/// Mounts [`entries`] on a router whose state gives an [`AuthApi`]; both need an access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&me::TOTP_ADD_BEGIN, begin)?
        .mount(&me::TOTP_ADD_FINISH, finish)
}

/// Whether a session at `stage` may add an app. An `enrol` session may only under `password_and_second_step`: an app
/// would end it with a full session, for a person without a passkey (`passkey_only`) or one whom the provider has not
/// signed in (`oidc_only`).
async fn app_allowed(
    conn: &mut PgConnection,
    org_id: Uuid,
    stage: Option<Stage>,
) -> Result<bool, sqlx::Error> {
    let (method, allowed) = ways_in::policy(conn, org_id).await?;
    Ok(allowed.totp && (stage != Some(Stage::Enrol) || method == PASSWORD_METHOD))
}

/// `POST /api/v1/me/credentials/totp:begin`.
async fn begin(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if context.signed.session().is_none() {
        return Err(session_required());
    }
    let sealer = sealer(&api)?;
    let (org_id, principal_id) = (context.signed.org_id, context.signed.principal_id);
    let person = PersonId::from_uuid(principal_id).to_string();
    let object = || Object {
        kind: "principal",
        id: Some(&person),
        name: None,
    };
    // Each begin keeps a pending ceremony: the person's begins are throttled.
    if let Err(refused) = api.limits().address(me::TOTP_ADD_BEGIN.path, &person) {
        return Ok(refused.into_response());
    }
    // A begin that will be refused seals nothing. The refusal itself, and its record, come from the checks below.
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let stage = context.signed.stage;
    let eligible = app_allowed(&mut tx, org_id, stage)
        .await
        .map_err(database)?
        && totp::stored(&mut tx, org_id, principal_id)
            .await
            .map_err(database)?
            .is_none();
    drop(tx);
    let seed = totp::new_seed().map_err(|_| internal("the random source failed"))?;
    let credential_id = Uuid::new_v4();
    // Sealed before the transaction: the secrets store takes its own connection.
    let of = SeedOf {
        org_id,
        principal_id,
        credential_id,
    };
    let sealed = if eligible {
        Some(sealer.seal(of, &seed).await.map_err(unavailable)?)
    } else {
        None
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        if !app_allowed(tx, org_id, stage).await.map_err(database)? {
            return Err(second_step_not_allowed());
        }
        if totp::stored(tx, org_id, principal_id)
            .await
            .map_err(database)?
            .is_some()
        {
            return Err(already());
        }
        let account: String = sqlx::query_scalar(
            "SELECT COALESCE(email, name) FROM principals WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(principal_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(database)?;
        // Not eligible a moment ago and eligible now: the person asks again.
        let Some(sealed) = sealed else {
            return Err(ended());
        };
        let state = totp::state(&Pending {
            credential_id,
            sealed,
        });
        let id = passkey::begin(tx, org_id, "register", Some(principal_id), None, &state)
            .await
            .map_err(failed)?;
        context
            .record(tx, &me::TOTP_ADD_BEGIN, object(), &[("kind", "totp")])
            .await?;
        Ok(TotpEnrolment {
            challenge_id: id.to_string(),
            secret: Secret::new(totp::base32(&seed)),
            uri: Secret::new(totp::uri(&seed, &account)),
        })
    }
    .await;
    let enrolment = context
        .end(
            attempt,
            &me::TOTP_ADD_BEGIN,
            object(),
            &[("kind", "totp")],
            made,
        )
        .await?;
    Ok(ApiJson::<TotpEnrolment>(enrolment).into_response())
}

/// `POST /api/v1/me/credentials/totp:finish`: `201 Enrolled`. A wrong code leaves the enrolment open.
async fn finish(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<TotpConfirm>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let (Some(id), Some(stage)) = (context.signed.session(), context.signed.stage) else {
        return Err(session_required());
    };
    let sealer = sealer(&api)?;
    let caller = Live {
        org_id: context.signed.org_id,
        id,
        principal_id: context.signed.principal_id,
        stage,
    };
    let (org_id, principal_id) = (caller.org_id, caller.principal_id);
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let pending = totp::pending(&mut tx, org_id, principal_id, &body.challenge_id)
        .await
        .map_err(database)?;
    drop(tx);
    let Some(pending) = pending else {
        return Err(ended());
    };
    let of = SeedOf {
        org_id,
        principal_id,
        credential_id: pending.credential_id,
    };
    let seed = sealer
        .open(of, &pending.sealed)
        .await
        .map_err(unavailable)?;
    let Some(step) = totp::matching_step(&seed, body.code.expose().trim(), api.now()) else {
        return Err(field(
            "code",
            "not the app's current code",
            "The code is not right. Check the app and the device's clock.",
        ));
    };
    let address = context.from.address.map(|a| a.to_string());
    let origin = Origin {
        client: context.from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let object = || Object {
        kind: "credential",
        id: None,
        name: None,
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        // The method stays as read until the full session is open.
        ways_in::hold_methods(tx, org_id).await.map_err(database)?;
        if !app_allowed(tx, org_id, Some(stage))
            .await
            .map_err(database)?
        {
            return Err(second_step_not_allowed());
        }
        // Two `:finish` of one enrolment: the second finds it taken.
        if passkey::take(tx, org_id, &body.challenge_id)
            .await
            .map_err(failed)?
            .is_none()
        {
            return Err(ended());
        }
        let first = passkey::lock_to_enrol(tx, &caller).await.map_err(failed)?;
        let created_at: Option<String> = sqlx::query_scalar(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
             VALUES ($1, $2, $3, 'totp', $4) \
             ON CONFLICT (org_id, principal_id, kind) WHERE kind IN ('password', 'totp') DO NOTHING \
             RETURNING to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        )
        .bind(org_id)
        .bind(pending.credential_id)
        .bind(principal_id)
        .bind(&pending.sealed)
        .fetch_optional(&mut **tx)
        .await
        .map_err(database)?;
        let Some(created_at) = created_at else {
            return Err(already());
        };
        // The code just typed does not sign in a second time.
        totp::accept(tx, org_id, pending.credential_id, step)
            .await
            .map_err(database)?;
        let (recovery_codes, session) =
            passkey::complete_enrolment(tx, &caller, first, &origin)
                .await
                .map_err(failed)?;
        use_invitation(tx, &caller).await?;
        let credential_id = CredentialId::from_uuid(pending.credential_id);
        let credential = credential_id.to_string();
        context
            .record(
                tx,
                &me::TOTP_ADD_FINISH,
                Object {
                    kind: "credential",
                    id: Some(&credential),
                    name: None,
                },
                &[("kind", "totp")],
            )
            .await?;
        credential_enrolled(tx, &context.signed, &credential).await?;
        Ok((
            Enrolled {
                credential: Credential {
                    id: credential_id,
                    kind: CredentialKind::Totp,
                    name: None,
                    remaining: None,
                    created_at,
                    last_used_at: None,
                },
                recovery_codes,
            },
            session,
        ))
    }
    .await;
    let (enrolled, session) = context
        .end(
            attempt,
            &me::TOTP_ADD_FINISH,
            object(),
            &[("kind", "totp")],
            made,
        )
        .await?;
    let mut response = (StatusCode::CREATED, ApiJson(enrolled)).into_response();
    if let Some(session) = session {
        append_cookie(
            &mut response,
            &session::set_cookie(&session.text, session.stage),
        )?;
    }
    Ok(response)
}

/// The install's sealer, or `503` without one.
fn sealer(api: &AuthApi) -> Result<&dyn SeedSealer, HttpError> {
    api.seed_sealer()
        .ok_or_else(|| unavailable(SeedUnavailable("none is configured".to_owned())))
}

/// The `503` of an authenticator app on an install whose secrets store does not answer.
pub(crate) fn unavailable(_: SeedUnavailable) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "Authenticator apps are not available on this install.",
        )
        .with_hint("They need the secrets store. Use a passkey, or ask an administrator."),
    )
}

fn already() -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            "An authenticator app is already set up.",
        )
        .with_hint("Remove it first."),
    )
}

fn ended() -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::NotFound, "The enrolment has ended.").with_hint("Start again."),
    )
}

/// A shared enrolment step that failed.
fn failed(error: PasskeyError) -> HttpError {
    match error {
        PasskeyError::SessionEnded => {
            HttpError(ApiError::new(ErrorCode::Unauthenticated, "Sign in first."))
        }
        _ => internal("a credential operation failed"),
    }
}

fn database(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::Database(error))
}
