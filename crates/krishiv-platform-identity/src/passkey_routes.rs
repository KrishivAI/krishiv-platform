// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The passkey handlers (section 6a rules 2 to 5; ID1-2b's passkey half): `POST /api/v1/auth/passkey:begin` and
//! `:finish` ([`auth::PASSKEY_BEGIN`], [`auth::PASSKEY_FINISH`]), the passkey as the second step after a password
//! (with the `krishiv_step` cookie) or alone (without it), and `POST /api/v1/me/credentials/passkey:begin` and
//! `:finish` ([`me::PASSKEY_ADD_BEGIN`], [`me::PASSKEY_ADD_FINISH`]), registration from the caller's own console
//! session, an `enrol` one included. The ceremonies are [`crate::credential::passkey`]'s; this module reads the
//! request, writes the audit record in the ceremony's transaction and commits or rolls back as
//! [`PasskeyError::commits`] says.
//!
//! **The relying party** is [`AuthApi::with_passkeys`]'s; an install without one answers `503` on all four
//! routes. **The `/auth/` pair** is public: each has the per-peer rate limit and no per-address one (no address is
//! typed: the spec's "a passkey sign-in goes round it"). Its organization is the install's (`tenancy.md` section
//! 4 rule 7: the open edition has one). **Before setup** (no `init`, or no organization row until the setup link
//! is redeemed) both answer the failed sign-in's `401`: `:begin` writes nothing, `:finish` writes its failed
//! sign-in to `install_audit_records` (section 2 item 5). A failed `:finish` answers the same `401` as a wrong
//! password, after its `denied` record (no principal, section 5.1 rule 3; `kind` says second step or alone) is
//! counted by section 5.4 under the key (source address, [`PASSKEY_NAME`]) and committed; a `:finish` under
//! `oidc_only` is such a record too (`passkey_sign_in_off`) before its `403`. An answer that is not WebAuthn's JSON
//! form (`400` on `credential`) makes no record: section 5.1 rule 1 (b), a body that does not parse. **The `/me/`
//! pair** is session only (`403 session_required` for a token): a passkey is a credential, made only from a
//! console session. A registration also uses up the person's live invitation, if any (section 6a rule 3). The
//! enrolment writes the person's `credential.enrolled` notice in its transaction (section 6a rule 4).

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{FromRef, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party as RecordParty, PrincipalKind,
    RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{StoreError, TenantTx, ways_in};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId as _, SupportId};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::{self, PasskeyChallenge, PasskeyResponse, SignIn, SignInState};
use crate::authn::{Signed, cookie};
use crate::credential::passkey::{self, OIDC_ONLY, Party, PasskeyError, SignInOutcome};
use crate::me::{self, Enrolled, NewPasskey};
use crate::notice_routes::credential_enrolled;
use crate::own::{Context, second_step_not_allowed, session_ended, session_required, signed};
use crate::routes::{
    AuthApi, Caller, action, commit, failed_sign_in, field, internal, signed_in, store_failure,
};
use crate::session::{self, Live, Origin, Stage};
use crate::sign_in::{self, STEP_COOKIE};

/// The class of `403` when the organization signs in only through its identity provider (section 6a rule 3).
pub const PASSKEY_SIGN_IN_OFF: &str = "KRISHIV_PASSKEY_SIGN_IN_OFF";

/// The class of `400` when the authenticator's registration did not verify.
pub const PASSKEY_REFUSED: &str = "KRISHIV_PASSKEY_REFUSED";

/// The class of `409` when the passkey is already registered.
pub const PASSKEY_EXISTS: &str = "KRISHIV_PASSKEY_EXISTS";

/// What section 5.4's (source address, name tried) key of a failed passkey sign-in hashes in place of a name: no
/// name is typed, so a flood of refused passkeys from one address shares one key.
pub const PASSKEY_NAME: &str = "passkey";

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &auth::PASSKEY_BEGIN,
        &auth::PASSKEY_FINISH,
        &me::PASSKEY_ADD_BEGIN,
        &me::PASSKEY_ADD_FINISH,
    ]
}

/// Mounts [`entries`] on a router whose state gives an [`AuthApi`]; the `/me/` pair needs an access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&auth::PASSKEY_BEGIN, sign_in_begin)?
        .mount(&auth::PASSKEY_FINISH, sign_in_finish)?
        .mount(&me::PASSKEY_ADD_BEGIN, register_begin)?
        .mount(&me::PASSKEY_ADD_FINISH, register_finish)
}

/// `POST /api/v1/auth/passkey:begin`.
async fn sign_in_begin(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::PASSKEY_BEGIN.path, from.address) {
        return Ok(refused.into_response());
    }
    let party = party(&api)?;
    let Some(org_id) = install_org(&api).await? else {
        return Err(failed_sign_in());
    };
    let step = cookie(&headers, STEP_COOKIE);
    let mut tx = open(&api, org_id).await?;
    if !set_up(&mut tx, org_id).await? {
        return Err(failed_sign_in());
    }
    let challenge = match passkey::sign_in_begin(&mut tx, party, org_id, step).await {
        Ok(challenge) => challenge,
        Err(e) => return Err(refusal(e)),
    };
    let details = [
        ("method", "passkey"),
        (
            "kind",
            if step.is_some() {
                "second_step"
            } else {
                "alone"
            },
        ),
    ];
    let support = support.map(|Extension(s)| s.to_string());
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::PASSKEY_BEGIN),
        RecordOutcome::Allowed,
    );
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support.as_deref();
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    Ok(ApiJson::<PasskeyChallenge>(challenge).into_response())
}

/// `POST /api/v1/auth/passkey:finish`.
async fn sign_in_finish(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasskeyResponse>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::PASSKEY_FINISH.path, from.address) {
        return Ok(refused.into_response());
    }
    let party = party(&api)?;
    let support = support.map(|Extension(s)| s.to_string());
    let Some(org_id) = install_org(&api).await? else {
        return Err(not_set_up(&api, &from, support.as_deref()).await);
    };
    let step = cookie(&headers, STEP_COOKIE);
    let address = from.address.map(|a| a.to_string());
    let origin = Origin {
        client: from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let mut tx = open(&api, org_id).await?;
    if !set_up(&mut tx, org_id).await? {
        drop(tx);
        return Err(not_set_up(&api, &from, support.as_deref()).await);
    }
    let outcome = match passkey::sign_in_finish(&mut tx, party, org_id, step, &body, &origin).await
    {
        Ok(outcome) => outcome,
        Err(off @ (PasskeyError::PasskeySignInOff | PasskeyError::PasskeyNotAllowed)) => {
            // Section 5.1 rules 1 and 3: the refused attempt is recorded and counted before the `403`, as
            // `/auth/password`'s twin is.
            let details = [("method", "passkey"), ("state", "failed")];
            let record = failed_record("passkey_sign_in_off", &details, &from, support.as_deref());
            denied(tx, &record, &from, api.denial_minute()).await?;
            return Err(refusal(off));
        }
        Err(e) => return Err(finish_error(tx, e).await),
    };
    match outcome {
        SignInOutcome::SignedIn {
            principal_id,
            credential_id,
            session,
        } => {
            let person = PersonId::from_uuid(principal_id).to_string();
            let credential = credential_id.to_string();
            let mut record = AuditRecord::new(
                Uuid::new_v4(),
                RecordTable::Organization,
                action(&auth::PASSKEY_FINISH),
                RecordOutcome::Allowed,
            );
            record.principal = Some(RecordParty {
                id: &person,
                name: None,
                kind: PrincipalKind::Person,
            });
            record.object = Some(Object {
                kind: "credential",
                id: Some(&credential),
                name: None,
            });
            let details = [("method", "passkey"), ("state", "signed_in")];
            record.details = &details;
            record.client_ip = from.address;
            record.user_agent = from.user_agent.as_deref();
            record.support_id = support.as_deref();
            write_record(&mut tx, &record)
                .await
                .map_err(|e| store_failure(&e))?;
            commit(tx).await?;
            let mut response = signed_in(
                SignIn {
                    state: SignInState::SignedIn,
                    second_steps: Vec::new(),
                },
                &session::set_cookie(&session.text, session.stage),
            );
            if step.is_some() {
                append_cookie(&mut response, &sign_in::clear_step_cookie())?;
            }
            Ok(response)
        }
        SignInOutcome::Failed {
            failure,
            second_step,
            step_ended,
            ..
        } => {
            let kind = if second_step { "second_step" } else { "alone" };
            let details = [("method", "passkey"), ("state", "failed"), ("kind", kind)];
            let record = failed_record(failure.reason(), &details, &from, support.as_deref());
            denied(tx, &record, &from, api.denial_minute()).await?;
            if step_ended && step.is_some() {
                // The step is over: its cookie goes with the answer rather than lingering for five minutes.
                let mut response = failed_sign_in().into_response();
                append_cookie(&mut response, &sign_in::clear_step_cookie())?;
                return Ok(response);
            }
            Err(failed_sign_in())
        }
    }
}

/// A failed `:finish`'s record: no principal (section 5.1 rule 3), `denied` with the failure's word.
fn failed_record<'a>(
    reason: &'a str,
    details: &'a [(&'a str, &'a str)],
    from: &'a Caller,
    support: Option<&'a str>,
) -> AuditRecord<'a> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::PASSKEY_FINISH),
        RecordOutcome::Denied {
            chain: None,
            reason_class: Some(reason),
        },
    );
    record.details = details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    record
}

/// Section 5.4's key of a passkey sign-in: no name is typed, so [`PASSKEY_NAME`] stands in for it.
fn passkey_key() -> [u8; 32] {
    Sha256::digest(PASSKEY_NAME.as_bytes()).into()
}

/// Counts a refused `:finish` under (source address, [`PASSKEY_NAME`]), writes its record unless the count folds
/// it, and commits: in the transaction that took the ceremony (and counted a step's try), before the answer.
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
                name_hash: passkey_key(),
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

/// A `:finish` with no organization yet: a row of `install_audit_records` (section 2 item 5), counted by section
/// 5.4's install chain and committed before the failed sign-in's `401`; a record that cannot be written is
/// `unavailable`.
async fn not_set_up(api: &AuthApi, from: &Caller, support: Option<&str>) -> HttpError {
    let details = [("method", "passkey"), ("state", "failed")];
    // The table is a placeholder: `record_install_sign_in` writes to `install_audit_records` whatever it names.
    let record = failed_record("not_set_up", &details, from, support);
    match api
        .store()
        .record_install_sign_in(&record, from.address, &passkey_key())
        .await
    {
        Ok(_) => failed_sign_in(),
        Err(e) => store_failure(&e),
    }
}

/// Whether a session at `stage` may add a passkey. Under `oidc_only` an `enrol` session may not: the passkey would end
/// it with a full session for a person whom the provider has not signed in.
async fn passkey_allowed(
    conn: &mut PgConnection,
    org_id: Uuid,
    stage: Option<Stage>,
) -> Result<bool, sqlx::Error> {
    let (method, allowed) = ways_in::policy(conn, org_id).await?;
    Ok(allowed.passkey && (stage != Some(Stage::Enrol) || method != OIDC_ONLY))
}

/// `POST /api/v1/me/credentials/passkey:begin`.
async fn register_begin(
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
    let party = party(&api)?;
    let (org_id, principal_id) = (context.signed.org_id, context.signed.principal_id);
    let person = PersonId::from_uuid(principal_id).to_string();
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        if !passkey_allowed(tx, org_id, context.signed.stage)
            .await
            .map_err(database)?
        {
            return Err(second_step_not_allowed());
        }
        let challenge = passkey::register_begin(tx, party, org_id, principal_id)
            .await
            .map_err(refusal)?;
        context
            .record(
                tx,
                &me::PASSKEY_ADD_BEGIN,
                Object {
                    kind: "principal",
                    id: Some(&person),
                    name: None,
                },
                &[("kind", "passkey")],
            )
            .await?;
        Ok(challenge)
    }
    .await;
    let object = Object {
        kind: "principal",
        id: Some(&person),
        name: None,
    };
    let challenge = context
        .end(
            attempt,
            &me::PASSKEY_ADD_BEGIN,
            object,
            &[("kind", "passkey")],
            made,
        )
        .await?;
    Ok(ApiJson::<PasskeyChallenge>(challenge).into_response())
}

/// `POST /api/v1/me/credentials/passkey:finish`: `201 Enrolled`; an `enrol` caller's session is replaced by a full
/// one, whose cookie is set.
async fn register_finish(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewPasskey>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let (Some(id), Some(stage)) = (context.signed.session(), context.signed.stage) else {
        return Err(session_required());
    };
    let party = party(&api)?;
    let caller = Live {
        org_id: context.signed.org_id,
        id,
        principal_id: context.signed.principal_id,
        stage,
    };
    let address = context.from.address.map(|a| a.to_string());
    let origin = Origin {
        client: context.from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let mut attempt = context.attempt(&api).await?;
    let made = async {
        let tx = attempt.tx();
        // The method stays as read until the full session is open.
        ways_in::hold_methods(tx, caller.org_id)
            .await
            .map_err(database)?;
        if !passkey_allowed(tx, caller.org_id, Some(stage))
            .await
            .map_err(database)?
        {
            return Err(second_step_not_allowed());
        }
        let registered = match passkey::register_finish(tx, party, &caller, &body, &origin).await {
            Ok(registered) => registered,
            Err(e) => {
                // A refusal uses the ceremony up.
                if e.commits() {
                    attempt.keep().await?;
                }
                return Err(refusal(e));
            }
        };
        use_invitation(tx, &caller).await?;
        let credential = registered.credential.id.to_string();
        context
            .record(
                tx,
                &me::PASSKEY_ADD_FINISH,
                Object {
                    kind: "credential",
                    id: Some(&credential),
                    name: registered.credential.name.as_deref(),
                },
                &[("kind", "passkey")],
            )
            .await?;
        credential_enrolled(tx, &context.signed, &credential).await?;
        Ok(registered)
    }
    .await;
    let object = Object {
        kind: "credential",
        id: None,
        name: None,
    };
    let registered = context
        .end(
            attempt,
            &me::PASSKEY_ADD_FINISH,
            object,
            &[("kind", "passkey")],
            made,
        )
        .await?;
    let mut response = (
        StatusCode::CREATED,
        ApiJson(Enrolled {
            credential: registered.credential,
            recovery_codes: registered.recovery_codes,
        }),
    )
        .into_response();
    if let Some(session) = registered.session {
        append_cookie(
            &mut response,
            &session::set_cookie(&session.text, session.stage),
        )?;
    }
    Ok(response)
}

/// Uses up the person's live invitation, in the registration's transaction (section 6a rule 3). Under
/// `passkey_only` `:accept` leaves the code live until a passkey is registered; the setting is not read here,
/// since it can change between `:accept` and this call. Under the other values
/// `:accept` used the code already (and a reset ends the person's sessions), so the update is then a no-op.
/// A person who was still `pending` (their invitation, accepted under `passkey_only`) is `active` from here, and only
/// by a code still live: without one the answer is `401` and nothing is kept.
pub(crate) async fn use_invitation(tx: &mut TenantTx, caller: &Live) -> Result<(), HttpError> {
    let used: Vec<bool> = sqlx::query_scalar(
        "UPDATE invitations SET used_at = clock_timestamp() \
         WHERE org_id = $1 AND principal_id = $2 AND used_at IS NULL \
         RETURNING expires_at > clock_timestamp()",
    )
    .bind(caller.org_id)
    .bind(caller.principal_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| store_failure(&StoreError::Database(e)))?;
    let activated = sqlx::query(
        "UPDATE principals SET state = 'active', version = version + 1 \
         WHERE org_id = $1 AND id = $2 AND state = 'pending'",
    )
    .bind(caller.org_id)
    .bind(caller.principal_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| store_failure(&StoreError::Database(e)))?;
    if activated.rows_affected() > 0 && !used.contains(&true) {
        return Err(session_ended());
    }
    Ok(())
}

/// The relying party, or `503` on an install without one.
pub(crate) fn party(api: &AuthApi) -> Result<&Party, HttpError> {
    api.passkeys().ok_or_else(|| {
        HttpError(
            ApiError::new(
                ErrorCode::Unavailable,
                "This install does not sign in with passkeys.",
            )
            .with_hint(
                "Passkeys need the console address (KRISHIV_CONSOLE_URL) to be a host name, not an IP address.",
            ),
        )
    })
}

/// The install's organization id, `None` before `init`. The organization's row exists only once the setup link
/// is redeemed: [`set_up`] reads that.
pub(crate) async fn install_org(api: &AuthApi) -> Result<Option<Uuid>, HttpError> {
    match api.store().install_identity().await {
        Ok(identity) => Ok(identity.map(|i| i.org_id)),
        Err(e) => Err(store_failure(&e)),
    }
}

/// Whether the organization's row exists (the setup link was redeemed): its audit and count rows reference it.
async fn set_up(tx: &mut TenantTx, org_id: Uuid) -> Result<bool, HttpError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
        .bind(org_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| store_failure(&StoreError::Database(e)))
}

pub(crate) async fn open(api: &AuthApi, org_id: Uuid) -> Result<TenantTx, HttpError> {
    api.store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))
}

/// A `:finish` error: a refusal commits the ceremony's take (and a step's count) before its answer; any other
/// error drops the transaction, so nothing it wrote stays.
async fn finish_error(tx: TenantTx, error: PasskeyError) -> HttpError {
    if error.commits()
        && let Err(e) = commit(tx).await
    {
        return e;
    }
    refusal(error)
}

fn database(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::Database(error))
}

/// The answer of a [`PasskeyError`].
fn refusal(error: PasskeyError) -> HttpError {
    match error {
        PasskeyError::PasskeySignInOff => HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "This organization signs in only through its identity provider.",
            )
            .with_class(PASSKEY_SIGN_IN_OFF, None),
        ),
        PasskeyError::PasskeyNotAllowed => second_step_not_allowed(),
        PasskeyError::NoPasskey => HttpError(
            ApiError::new(ErrorCode::NotFound, "No passkey is registered.")
                .with_hint("Use a one-time code instead."),
        ),
        PasskeyError::StepEnded => failed_sign_in(),
        PasskeyError::UnknownCeremony => HttpError(
            ApiError::new(ErrorCode::NotFound, "The passkey request has ended.")
                .with_hint("Start again."),
        ),
        PasskeyError::SessionEnded => session_ended(),
        PasskeyError::Malformed(problem) => field(
            "credential",
            problem,
            "Your device's answer could not be read. Start again.",
        ),
        PasskeyError::Refused(cause) => HttpError(
            ApiError::new(ErrorCode::InvalidRequest, "The passkey was refused.")
                .with_class(PASSKEY_REFUSED, None)
                .with_cause(Cause::new("the passkey was refused: ").cause(&cause)),
        ),
        PasskeyError::Name(problem) => field("name", problem, "The name is not accepted."),
        PasskeyError::AlreadyRegistered => HttpError(
            ApiError::new(ErrorCode::Conflict, "This passkey is already registered.")
                .with_class(PASSKEY_EXISTS, None),
        ),
        PasskeyError::Party(_) => internal("the passkey configuration is refused"),
        PasskeyError::StoredState(_) => internal("a stored passkey ceremony state does not read"),
        PasskeyError::Credential(crate::credential::CredentialError::Store(e)) => {
            store_failure(&StoreError::Database(e))
        }
        PasskeyError::Credential(_) => internal("a credential operation failed"),
    }
}

pub(crate) fn append_cookie(response: &mut Response, cookie: &str) -> Result<(), HttpError> {
    let value =
        HeaderValue::from_str(cookie).map_err(|_| internal("a cookie is not a header value"))?;
    response.headers_mut().append(SET_COOKIE, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_passkey_name_is_a_name_problem() {
        let HttpError(refused) = refusal(PasskeyError::Name("is empty".to_owned()));
        assert_eq!(
            (refused.code(), refused.message()),
            (ErrorCode::InvalidRequest, "The name is not accepted.")
        );
    }
}
