// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/auth/totp` ([`auth::TOTP`]): the second step after a password by an authenticator app's code (six
//! digits) or a recovery code, with the `krishiv_step` cookie. A recovery code is deleted in the transaction that
//! opens the session, and an app's code is accepted once ([`totp::accept`]), so neither works twice.
//!
//! The route is public and has the per-peer limit and, per person, the per-address one, keyed by the person the
//! step is for, so a new password sign-in does not start the count again. A wrong code counts a try on the step
//! ([`sign_in::fail`]) and answers the same `401` as a wrong password, after its `denied` record (no principal,
//! section 5.1 rule 3) is counted by section 5.4 under the key (source address, [`RECOVERY_NAME`]). An
//! organization that stopped taking passwords since the password step answers `403`, recorded and counted the
//! same way.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{FromRef, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome as RecordOutcome, Party as RecordParty, PrincipalKind, RecordTable,
    write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{StoreError, TenantTx, ways_in};
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId as _, SupportId};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::auth::{self, OneTimeCode, SignIn, SignInState};
use crate::authn::cookie;
use crate::credential::recovery;
use crate::credential::totp::{self, SeedOf};
use crate::passkey_routes::append_cookie;
use crate::routes::{
    AuthApi, Caller, PASSWORD_SIGN_IN_OFF, action, commit, failed_sign_in, internal, signed_in,
    store_failure,
};
use crate::session::{self, Origin, Stage};
use crate::sign_in::{self, STEP_COOKIE};
use crate::totp_routes::unavailable;

/// What section 5.4's (source address, name tried) key of a failed recovery code hashes in place of a name: no
/// name is typed.
pub const RECOVERY_NAME: &str = "recovery_code";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&auth::TOTP]
}

/// Mounts [`entries`] on a router whose state gives an [`AuthApi`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router.mount(&auth::TOTP, second_step)
}

/// `POST /api/v1/auth/totp`.
async fn second_step(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<OneTimeCode>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::TOTP.path, from.address) {
        return Ok(refused.into_response());
    }
    let support = support.map(|Extension(s)| s.to_string());
    let support = support.as_deref();
    // Six digits are an authenticator app's code; anything else is a recovery code.
    let typed = body.code.expose().trim();
    let method = if totp::is_code(typed) {
        "totp"
    } else {
        "recovery_code"
    };
    let Some(org_id) = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
        .map(|identity| identity.org_id)
    else {
        return Err(not_set_up(&api, method, &from, support).await);
    };
    let mut tx = open(&api, org_id).await?;
    if !set_up(&mut tx, org_id).await? {
        drop(tx);
        return Err(not_set_up(&api, method, &from, support).await);
    }
    let Some(step) = cookie(&headers, STEP_COOKIE) else {
        return step_ended(tx, &api, method, &from, support).await;
    };
    let Some(principal_id) = sign_in::find(&mut tx, step).await.map_err(database)? else {
        return step_ended(tx, &api, method, &from, support).await;
    };
    let person = PersonId::from_uuid(principal_id).to_string();
    if let Err(refused) = api.limits().address(auth::TOTP.path, &person) {
        return Ok(refused.into_response());
    }
    if !sign_in::password_allowed(&mut tx, org_id)
        .await
        .map_err(database)?
    {
        let record = failed_record("password_sign_in_off", method, &from, support);
        denied(tx, &record, &from, api.denial_minute()).await?;
        return Err(HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "This organization signs in without a password.",
            )
            .with_class(PASSWORD_SIGN_IN_OFF, None),
        ));
    }
    // A code of a kind the organization does not allow counts as a wrong one.
    let allowed = ways_in::allowed(&mut tx, org_id).await.map_err(database)?;
    let used = if totp::is_code(typed) && allowed.totp {
        let stored = totp::stored(&mut tx, org_id, principal_id)
            .await
            .map_err(database)?;
        match stored {
            None => false,
            Some((credential_id, sealed)) => {
                // The secrets store takes its own connection, so this transaction ends first.
                drop(tx);
                let Some(sealer) = api.seed_sealer() else {
                    return Err(unavailable(totp::SeedUnavailable("none".to_owned())));
                };
                let of = SeedOf {
                    org_id,
                    principal_id,
                    credential_id,
                };
                let seed = sealer.open(of, &sealed).await.map_err(unavailable)?;
                tx = open(&api, org_id).await?;
                // The step may have run out of tries meanwhile.
                if sign_in::find(&mut tx, step)
                    .await
                    .map_err(database)?
                    .is_none()
                {
                    return step_ended(tx, &api, method, &from, support).await;
                }
                // The settings may have changed meanwhile too.
                let (now_method, now) = ways_in::policy(&mut tx, org_id).await.map_err(database)?;
                let allowed_now = now_method == sign_in::PASSWORD_METHOD && now.totp;
                match totp::matching_step(&seed, typed, api.now()).filter(|_| allowed_now) {
                    Some(at) => totp::accept(&mut tx, org_id, credential_id, at)
                        .await
                        .map_err(database)?,
                    None => false,
                }
            }
        }
    } else if !totp::is_code(typed) && allowed.recovery {
        recovery::redeem(&mut tx, org_id, principal_id, typed)
            .await
            .map_err(|_| internal("a credential check failed"))?
    } else {
        false
    };
    if !used {
        let live = sign_in::fail(&mut tx, step).await.map_err(database)?;
        let record = failed_record("wrong_code", method, &from, support);
        denied(tx, &record, &from, api.denial_minute()).await?;
        return if live { Err(failed_sign_in()) } else { over() };
    }
    if sign_in::finish(&mut tx, step)
        .await
        .map_err(database)?
        .is_none()
    {
        // The step ended under us: dropping the transaction keeps the code unused.
        drop(tx);
        let tx = open(&api, org_id).await?;
        return step_ended(tx, &api, method, &from, support).await;
    }
    let address = from.address.map(|a| a.to_string());
    let origin = Origin {
        client: from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let session = session::open(&mut tx, org_id, principal_id, Stage::Full, &origin)
        .await
        .map_err(|_| internal("a session could not be opened"))?;
    let details = [("method", method), ("state", "signed_in")];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::TOTP),
        RecordOutcome::Allowed,
    );
    record.principal = Some(RecordParty {
        id: &person,
        name: None,
        kind: PrincipalKind::Person,
    });
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    api.limits().succeeded(auth::TOTP.path, &person);
    let mut response = signed_in(
        SignIn {
            state: SignInState::SignedIn,
            second_steps: Vec::new(),
        },
        &session::set_cookie(&session.text, session.stage),
    );
    append_cookie(&mut response, &sign_in::clear_step_cookie())?;
    Ok(response)
}

/// No live step: recorded and counted, then the failed sign-in's `401` with the step cookie cleared.
async fn step_ended(
    tx: TenantTx,
    api: &AuthApi,
    method: &str,
    from: &Caller,
    support: Option<&str>,
) -> Result<Response, HttpError> {
    let record = failed_record("step_ended", method, from, support);
    denied(tx, &record, from, api.denial_minute()).await?;
    over()
}

/// The answer once the step is over: its cookie goes with the `401`.
fn over() -> Result<Response, HttpError> {
    let mut response = failed_sign_in().into_response();
    append_cookie(&mut response, &sign_in::clear_step_cookie())?;
    Ok(response)
}

/// A refused attempt's record: no principal (section 5.1 rule 3).
fn failed_record<'a>(
    reason: &'a str,
    method: &str,
    from: &'a Caller,
    support: Option<&'a str>,
) -> AuditRecord<'a> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::TOTP),
        RecordOutcome::Denied {
            chain: None,
            reason_class: Some(reason),
        },
    );
    record.details = if method == "totp" {
        &[("method", "totp"), ("state", "failed")]
    } else {
        &[("method", "recovery_code"), ("state", "failed")]
    };
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    record
}

/// Section 5.4's key of a recovery code sign-in.
fn recovery_key() -> [u8; 32] {
    Sha256::digest(RECOVERY_NAME.as_bytes()).into()
}

/// Counts a refused attempt, writes its record unless the count folds it, and commits: before the answer.
async fn denied(
    mut tx: TenantTx,
    record: &AuditRecord<'_>,
    from: &Caller,
    minute: Timestamp,
) -> Result<(), HttpError> {
    let counted = match from.address {
        Some(source_address) => count_denial(
            &mut tx,
            &Denial::SignIn {
                source_address,
                name_hash: recovery_key(),
            },
            minute,
            record.id,
        )
        .await
        .map_err(|e| store_failure(&e))?,
        None => Verdict::Write,
    };
    if counted == Verdict::Write {
        write_record(&mut tx, record)
            .await
            .map_err(|e| store_failure(&e))?;
    }
    commit(tx).await
}

/// An attempt with no organization yet: recorded in `install_audit_records` before the `401`.
async fn not_set_up(
    api: &AuthApi,
    method: &str,
    from: &Caller,
    support: Option<&str>,
) -> HttpError {
    let record = failed_record("not_set_up", method, from, support);
    match api
        .store()
        .record_install_sign_in(&record, from.address, &recovery_key())
        .await
    {
        Ok(_) => failed_sign_in(),
        Err(e) => store_failure(&e),
    }
}

/// Whether the organization's row exists (the setup link was redeemed).
async fn set_up(tx: &mut TenantTx, org_id: Uuid) -> Result<bool, HttpError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
        .bind(org_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(database)
}

async fn open(api: &AuthApi, org_id: Uuid) -> Result<TenantTx, HttpError> {
    api.store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))
}

fn database(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::Database(error))
}
