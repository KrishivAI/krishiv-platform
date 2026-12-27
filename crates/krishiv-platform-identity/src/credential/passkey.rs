// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Passkeys (WebAuthn, section 6a rules 2 to 5).
//!
//! **Ceremonies.** Each `:begin` writes webauthn-rs's state, which holds the challenge, to `passkey_ceremonies`
//! for [`CEREMONY_MINUTES`] and answers its id as `challenge_id`; each `:finish` deletes the row whatever it
//! answers, so a challenge is answered at most once. Three kinds:
//! - **register** (`POST /api/v1/me/credentials/passkey:{begin,finish}`, an `enrol` route): [`register_begin`] and
//!   [`register_finish`] for the caller's own session; the finish refuses a ceremony another person began. The
//!   options ask for a discoverable credential (`residentKey: required`), the only kind the passkey-alone sign-in
//!   finds, and user verification; under `passkey_only` an answer whose browser reports a credential that is not
//!   discoverable (`credProps.rk` false) is refused, since that person would have no way in.
//! - **second step** (`/auth/passkey:{begin,finish}` with the `krishiv_step` cookie): after a password,
//!   [`sign_in_begin`] offers the person's passkeys and binds the ceremony to the step; [`sign_in_finish`] ends the
//!   step ([`crate::sign_in::finish`]) in the transaction that opens the full session, and counts a refused
//!   assertion against it ([`crate::sign_in::fail`]).
//! - **sign-in** (the same routes, no step): a passkey alone. The authenticator answers the person's handle (the
//!   principal id, given at registration) and the credential id; both must name one active person's passkey.
//!   Refused under `oidc_only` (section 6a rule 3).
//!
//! **Stored.** A passkey is a `credentials` row of kind `passkey`: `credential_id` the WebAuthn credential id (its
//! unique index refuses a second registration), `secret` webauthn-rs's `Passkey` as JSON (the public key, the
//! counter, the backup state). A sign-in writes the counter and backup state back when they moved; a counter that
//! went backwards is refused (a cloned authenticator): by webauthn-rs against the locked row for a passkey alone,
//! and here against the locked row for a second step, whose ceremony state holds the counter as of its `:begin`.
//! User verification is required at all three ceremonies (webauthn-rs's `UserVerificationPolicy::Required`): a
//! passkey alone opens a `full` session, so presence alone never signs in.
//!
//! **Enrolment (section 6a rule 4).** [`register_finish`] clears `enrol_until`; an `enrol` caller's session is
//! replaced by a new `full` one (the old row deleted) in the same transaction; the person's first second step
//! also answers the ten recovery codes ([`super::recovery::replace`]). The person's row is locked before the
//! "first second step" read, so two registrations finishing at once answer one set of codes. The handler writes the
//! audit record (`credential.enrol`) and the notice, and, under `passkey_only` for an invited person, the
//! invitation's `used_at` (section 6a rule 3), and commits.
//!
//! **Commit or roll back.** Every `:finish` takes its ceremony first, so a refusal must commit: the ceremony's
//! delete and a step's count must stay. A [`SignInOutcome::Failed`] commits; so does an error whose
//! [`PasskeyError::commits`] is true (a refusal, which wrote nothing but the take). Any other error rolls back: a
//! credential inserted before a failed random source or session must not stay with recovery codes nobody saw.
//!
//! **For the mounting.** `/me/credentials/passkey:begin` and `:finish` are session only (section 3, `403
//! session_required` for a token): [`register_begin`] takes ids, so the route refuses a token itself. The passkey-alone
//! button sends no `krishiv_step` cookie: a step left by an abandoned password sign-in would make its `:begin` a
//! second step for that person for five minutes.

use krishiv_platform_store::ways_in;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{CredentialId, PlatformId as _, Secret};
use sqlx::PgConnection;
use uuid::Uuid;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, Url, Webauthn, WebauthnBuilder,
};

use super::{CredentialError, recovery, totp};
use crate::auth::{PasskeyChallenge, PasskeyResponse};
use crate::me::{Credential, CredentialKind, NewPasskey};
use crate::session::{self, Live, Origin, Stage};
use crate::setup::valid_name;
use crate::sign_in;

/// How long a ceremony waits for its finish, in minutes.
pub const CEREMONY_MINUTES: i32 = 5;

/// The organization's `sign_in.methods` value under which no passkey signs in (section 6a rule 3).
pub(crate) const OIDC_ONLY: &str = "oidc_only";

/// The organization's `sign_in.methods` value under which a passkey is the only way in.
pub(crate) const PASSKEY_ONLY: &str = "passkey_only";

/// The relying party: the install's host name (WebAuthn's RP id) and the console's origin. One per process.
#[derive(Debug)]
pub struct Party {
    webauthn: Webauthn,
}

impl Party {
    /// A relying party for `rp_id` (a host name, such as `krishiv.example.com`) whose console is at `origin`
    /// (`https://krishiv.example.com`); `name` is what an authenticator shows.
    ///
    /// # Errors
    /// [`PasskeyError::Party`] for an origin that is no URL or whose host is not `rp_id` or under it.
    pub fn new(rp_id: &str, origin: &str, name: &str) -> Result<Self, PasskeyError> {
        let origin = Url::parse(origin).map_err(|e| PasskeyError::Party(e.to_string()))?;
        let webauthn = WebauthnBuilder::new(rp_id, &origin)
            .and_then(|b| b.rp_name(name).build())
            .map_err(|e| PasskeyError::Party(e.to_string()))?;
        Ok(Self { webauthn })
    }
}

/// Why a passkey call could not run. A refused assertion at sign-in is no error: it is [`SignInOutcome::Failed`].
#[derive(Debug, thiserror::Error)]
pub enum PasskeyError {
    /// The relying party's configuration is wrong.
    #[error("passkey configuration: {0}")]
    Party(String),
    /// The organization signs in only through its provider (`403 passkey_sign_in_off`, section 6a rule 3).
    #[error("this organization signs in only through its identity provider")]
    PasskeySignInOff,
    /// `sign_in.second_steps` leaves passkeys out (`403`).
    #[error("this organization does not allow a passkey as a second step")]
    PasskeyNotAllowed,
    /// A second step's `:begin` for a person with no passkey (`404`).
    #[error("no passkey is registered")]
    NoPasskey,
    /// The step is unknown, ended or used up (`401`, the failed sign-in's answer).
    #[error("the sign-in has ended")]
    StepEnded,
    /// No live registration of the caller has the id (`404`).
    #[error("no such passkey ceremony")]
    UnknownCeremony,
    /// The session that asked ended before the registration held the person's row (`401`).
    #[error("the session has ended")]
    SessionEnded,
    /// The authenticator's answer is not WebAuthn's JSON form (`400`).
    #[error("the authenticator's answer is malformed: {0}")]
    Malformed(String),
    /// The registration's attestation or client data did not verify (`400 passkey_refused`).
    #[error("the passkey was refused: {}", .0.as_str())]
    Refused(Cause),
    /// The name given at registration breaks setup's name rule (`400 name`); the ceremony is used up.
    #[error("{0}")]
    Name(String),
    /// The credential id is already registered in the organization (`409 passkey_exists`).
    #[error("this passkey is already registered")]
    AlreadyRegistered,
    /// A ceremony state or a passkey stored by this server no longer parses, or a value of ours does not serialise
    /// (`500`): a webauthn-rs upgrade changed the serialised form (see the pin in the workspace `Cargo.toml`).
    #[error("a stored passkey state does not parse: {0}")]
    StoredState(String),
    /// A credential's work failed (random bytes, the recovery codes).
    #[error(transparent)]
    Credential(#[from] CredentialError),
}

impl PasskeyError {
    /// Whether the handler commits on this error: a refusal, after which only the ceremony's take (or nothing) was
    /// written. A configuration, stored-state, database or random-source failure rolls back.
    #[must_use]
    pub const fn commits(&self) -> bool {
        matches!(
            self,
            Self::PasskeySignInOff
                | Self::PasskeyNotAllowed
                | Self::NoPasskey
                | Self::StepEnded
                | Self::UnknownCeremony
                | Self::SessionEnded
                | Self::Malformed(_)
                | Self::Refused(_)
                | Self::Name(_)
                | Self::AlreadyRegistered
        )
    }
}

impl From<sqlx::Error> for PasskeyError {
    fn from(e: sqlx::Error) -> Self {
        Self::Credential(CredentialError::Store(e))
    }
}

/// A passkey registered.
#[derive(Debug)]
pub struct Registered {
    /// The new credential, as the security page lists it.
    pub credential: Credential,
    /// The ten recovery codes, shown once, when this is the person's first second step; else empty.
    pub recovery_codes: Vec<Secret>,
    /// The full session that replaced an `enrol` caller's (its cookie is set); `None` for a full caller.
    pub session: Option<session::Opened>,
}

/// Why a passkey sign-in failed: the audit record's reason word. The wire answer is the failed sign-in's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// No live ceremony has the id, or it is of another kind or step.
    UnknownCeremony,
    /// The credential is no active person's passkey, or not the step's person's.
    UnknownPasskey,
    /// The assertion did not verify (signature, challenge, origin, user verification, a counter gone back).
    Refused,
    /// The step ended between the begin and the finish.
    StepEnded,
}

impl Failure {
    /// The reason word of the audit record.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::UnknownCeremony => "unknown_ceremony",
            Self::UnknownPasskey => "unknown_passkey",
            Self::Refused => "passkey_refused",
            Self::StepEnded => "step_ended",
        }
    }
}

/// What a passkey sign-in did.
#[derive(Debug)]
pub enum SignInOutcome {
    /// `signed_in`: a full session; its cookie is set (and the step's cleared).
    SignedIn {
        /// The person.
        principal_id: Uuid,
        /// The passkey's credential.
        credential_id: CredentialId,
        /// The session.
        session: session::Opened,
    },
    /// The failed sign-in (section 2 item 5).
    Failed {
        /// The person, when the ceremony or the credential named one.
        principal_id: Option<Uuid>,
        /// Why.
        failure: Failure,
        /// The try was a second step (a `second_step` ceremony), not a passkey alone.
        second_step: bool,
        /// The second step is over (its fifth refusal, or it had ended): the `krishiv_step` cookie is dead.
        step_ended: bool,
    },
}

/// `POST /api/v1/me/credentials/passkey:begin`: the creation options for the caller's authenticator. The person's
/// passkeys are excluded, so an authenticator already registered says so before it makes a second key. The options
/// ask for a discoverable credential and user verification. Session only: the route refuses a token.
///
/// # Errors
/// [`PasskeyError::Party`] when webauthn-rs refuses the options; [`PasskeyError::StoredState`]; a database refusal.
pub async fn register_begin(
    conn: &mut PgConnection,
    party: &Party,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<PasskeyChallenge, PasskeyError> {
    let (name, email): (String, Option<String>) =
        sqlx::query_as("SELECT name, email FROM principals WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(principal_id)
            .fetch_one(&mut *conn)
            .await?;
    let exclude: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT credential_id FROM credentials \
         WHERE org_id = $1 AND principal_id = $2 AND kind = 'passkey' ORDER BY created_at, id",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_all(&mut *conn)
    .await?;
    let user_name = email.as_deref().unwrap_or(&name);
    let (options, state) = party
        .webauthn
        .start_passkey_registration(
            principal_id,
            user_name,
            &name,
            (!exclude.is_empty()).then_some(exclude),
        )
        .map_err(|e| PasskeyError::Party(e.to_string()))?;
    let id = begin(
        conn,
        org_id,
        "register",
        Some(principal_id),
        None,
        &json(&state)?,
    )
    .await?;
    let mut options = json(&options)?;
    // webauthn-rs 0.6 asks `residentKey: discouraged` unless its `resident-key-support` feature (still in
    // development) is on; the registration's checks do not read it, so the answer may ask for more.
    let selection = &mut options["publicKey"]["authenticatorSelection"];
    selection["residentKey"] = "required".into();
    selection["requireResidentKey"] = true.into();
    Ok(PasskeyChallenge {
        challenge_id: id.to_string(),
        options,
    })
}

/// `POST /api/v1/me/credentials/passkey:finish`: registers the passkey of a ceremony the caller began, in the
/// caller's transaction (section 6a rule 4 for an `enrol` caller).
///
/// # Errors
/// Refusals, after which the handler commits (the ceremony is spent): [`PasskeyError::UnknownCeremony`] (none of
/// the caller's, ended, or used), [`PasskeyError::Malformed`], [`PasskeyError::Name`], [`PasskeyError::Refused`]
/// (also a credential that is not discoverable under `passkey_only`), [`PasskeyError::AlreadyRegistered`],
/// [`PasskeyError::SessionEnded`] (the caller's session is gone by the time the person's row is held). Failures,
/// after which it rolls back: [`PasskeyError::StoredState`], a database or random-source failure.
pub async fn register_finish(
    conn: &mut PgConnection,
    party: &Party,
    caller: &Live,
    response: &NewPasskey,
    origin: &Origin<'_>,
) -> Result<Registered, PasskeyError> {
    let org_id = caller.org_id;
    let principal_id = caller.principal_id;
    let Some(ceremony) = take(conn, org_id, &response.challenge_id).await? else {
        return Err(PasskeyError::UnknownCeremony);
    };
    if ceremony.kind != "register"
        || ceremony.principal_id != Some(principal_id)
        || totp::is_totp_state(&ceremony.state)
    {
        return Err(PasskeyError::UnknownCeremony);
    }
    let name = response
        .name
        .as_deref()
        .map(|n| valid_name("name", n))
        .transpose()
        .map_err(PasskeyError::Name)?;
    let state: PasskeyRegistration = from_json(ceremony.state)?;
    let answer: RegisterPublicKeyCredential =
        serde_json::from_value(response.credential.clone())
            .map_err(|e| PasskeyError::Malformed(e.to_string()))?;
    let passkey = party
        .webauthn
        .finish_passkey_registration(&answer, &state)
        .map_err(|e| {
            // The verifier's error by its variant (`InvalidRPIDHash`), kept only in the form of an enum.
            PasskeyError::Refused(Cause::new("").plain(&format!("{e:?}")))
        })?;
    let discoverable = answer
        .extensions
        .cred_props
        .as_ref()
        .and_then(|props| props.rk);
    if discoverable == Some(false) && sign_in::methods(conn, org_id).await? == PASSKEY_ONLY {
        return Err(PasskeyError::Refused(Cause::new(
            "the credential is not discoverable, and a passkey alone is the only sign-in",
        )));
    }

    let first = lock_to_enrol(conn, caller).await?;
    let id = Uuid::new_v4();
    let created_at: Option<String> = sqlx::query_scalar(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id, name) \
         VALUES ($1, $2, $3, 'passkey', $4, $5, $6) \
         ON CONFLICT (org_id, credential_id) DO NOTHING \
         RETURNING to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(id)
    .bind(principal_id)
    .bind(serde_json::to_vec(&passkey).map_err(|e| PasskeyError::StoredState(e.to_string()))?)
    .bind(passkey.cred_id().as_slice())
    .bind(name.as_deref())
    .fetch_optional(&mut *conn)
    .await?;
    let Some(created_at) = created_at else {
        return Err(PasskeyError::AlreadyRegistered);
    };
    let (recovery_codes, session) = complete_enrolment(conn, caller, first, origin).await?;
    Ok(Registered {
        credential: Credential {
            id: CredentialId::from_uuid(id),
            kind: CredentialKind::Passkey,
            name,
            remaining: None,
            created_at,
            last_used_at: None,
        },
        recovery_codes,
        session,
    })
}

/// Holds the person's row for an enrolment and answers whether it is their first second step.
///
/// # Errors
/// [`PasskeyError::SessionEnded`] when the caller's session is gone; the database's.
pub(crate) async fn lock_to_enrol(
    conn: &mut PgConnection,
    caller: &Live,
) -> Result<bool, PasskeyError> {
    let org_id = caller.org_id;
    let principal_id = caller.principal_id;
    // The person's row first: a second registration finishing at once waits here, then sees this one's passkey,
    // so only one of them answers recovery codes. A lock only: a refusal below must leave `enrol_until` as it was.
    sqlx::query("SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 FOR UPDATE")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    // A new code, a reset or a deactivation holds the same row while it ends the person's sessions, so a session that
    // is gone here must not leave a passkey behind.
    let signed_in: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE org_id = $1 AND principal_id = $2 AND id = $3)",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(caller.id.as_uuid())
    .fetch_one(&mut *conn)
    .await?;
    if !signed_in {
        return Err(PasskeyError::SessionEnded);
    }
    let first: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM credentials \
         WHERE org_id = $1 AND principal_id = $2 AND kind IN ('passkey', 'totp'))",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(first)
}

/// What an enrolment does after its credential is stored: ends the time allowed to enrol, makes the recovery codes
/// of a first second step, and replaces an `enrol` session by a full one.
///
/// # Errors
/// The database's, a random-source failure.
pub(crate) async fn complete_enrolment(
    conn: &mut PgConnection,
    caller: &Live,
    first: bool,
    origin: &Origin<'_>,
) -> Result<(Vec<Secret>, Option<session::Opened>), PasskeyError> {
    let org_id = caller.org_id;
    let principal_id = caller.principal_id;
    sqlx::query("UPDATE principals SET enrol_until = NULL WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    let recovery_codes = if first && ways_in::allowed(conn, org_id).await?.recovery {
        recovery::replace(conn, org_id, principal_id).await?
    } else {
        Vec::new()
    };
    let session = if caller.stage == Stage::Enrol {
        session::end_enrol(conn, org_id, principal_id).await?;
        Some(session::open(conn, org_id, principal_id, Stage::Full, origin).await?)
    } else {
        None
    };
    Ok((recovery_codes, session))
}

/// Refuses where no passkey signs in: under `oidc_only`, and where `sign_in.second_steps` leaves passkeys out.
async fn check_on(conn: &mut PgConnection, org_id: Uuid) -> Result<(), PasskeyError> {
    let (method, allowed) = ways_in::policy(conn, org_id).await?;
    if method == OIDC_ONLY {
        return Err(PasskeyError::PasskeySignInOff);
    }
    if !allowed.passkey {
        return Err(PasskeyError::PasskeyNotAllowed);
    }
    Ok(())
}

/// `POST /api/v1/auth/passkey:begin` in the organization `org_id` (the step's, or the request's by `tenancy.md`
/// section 4 rule 7): with a step, the second step over the person's passkeys; without one, a passkey alone.
///
/// # Errors
/// [`PasskeyError::PasskeySignInOff`] under `oidc_only`; [`PasskeyError::PasskeyNotAllowed`] where passkeys are not an
/// allowed second step;
/// [`PasskeyError::StepEnded`] for a step that is not live;
/// [`PasskeyError::NoPasskey`] when the step's person has none; a database refusal.
pub async fn sign_in_begin(
    conn: &mut PgConnection,
    party: &Party,
    org_id: Uuid,
    step: Option<&str>,
) -> Result<PasskeyChallenge, PasskeyError> {
    check_on(conn, org_id).await?;
    let (options, id) = if let Some(step) = step {
        if sign_in::step_org(step) != Some(org_id) {
            return Err(PasskeyError::StepEnded);
        }
        let Some(principal_id) = sign_in::find(conn, step).await? else {
            return Err(PasskeyError::StepEnded);
        };
        let passkeys = passkeys(conn, org_id, principal_id).await?;
        if passkeys.is_empty() {
            return Err(PasskeyError::NoPasskey);
        }
        let (options, state) = party
            .webauthn
            .start_passkey_authentication(&passkeys)
            .map_err(|e| PasskeyError::Party(e.to_string()))?;
        let step_hash = sign_in::step_hash(step);
        let id = begin(
            conn,
            org_id,
            "second_step",
            Some(principal_id),
            Some(&step_hash),
            &json(&state)?,
        )
        .await?;
        (json(&options)?, id)
    } else {
        let (options, state) = party
            .webauthn
            .start_discoverable_authentication()
            .map_err(|e| PasskeyError::Party(e.to_string()))?;
        let id = begin(conn, org_id, "sign_in", None, None, &json(&state)?).await?;
        (json(&options)?, id)
    };
    Ok(PasskeyChallenge {
        challenge_id: id.to_string(),
        options,
    })
}

/// `POST /api/v1/auth/passkey:finish` in the organization `org_id`: verifies the assertion against the ceremony
/// and opens a full session. `step` is the `krishiv_step` cookie, which a second-step ceremony needs.
///
/// # Errors
/// [`PasskeyError::PasskeySignInOff`] and [`PasskeyError::PasskeyNotAllowed`] as at the begin;
/// [`PasskeyError::Malformed`] for an answer that is not
/// WebAuthn's JSON form (the ceremony is spent: the handler commits); [`PasskeyError::StoredState`]; a database or
/// random-source failure. A refused sign-in is [`SignInOutcome::Failed`].
pub async fn sign_in_finish(
    conn: &mut PgConnection,
    party: &Party,
    org_id: Uuid,
    step: Option<&str>,
    response: &PasskeyResponse,
    origin: &Origin<'_>,
) -> Result<SignInOutcome, PasskeyError> {
    check_on(conn, org_id).await?;
    // Taken before the answer is read: every finish spends its ceremony, a malformed answer too.
    let ceremony = take(conn, org_id, &response.challenge_id).await?;
    let answer: PublicKeyCredential = serde_json::from_value(response.credential.clone())
        .map_err(|e| PasskeyError::Malformed(e.to_string()))?;
    let Some(ceremony) = ceremony else {
        return Ok(failed(None, Failure::UnknownCeremony));
    };
    match (ceremony.kind.as_str(), step) {
        ("second_step", Some(step))
            if ceremony.step_hash.as_deref() == Some(sign_in::step_hash(step).as_slice()) =>
        {
            let state: PasskeyAuthentication = from_json(ceremony.state)?;
            second_step(
                conn,
                party,
                org_id,
                ceremony.principal_id,
                step,
                &answer,
                &state,
                origin,
            )
            .await
        }
        // The ceremony's kind decides, not the cookie: a browser that holds a step from a password sign-in sends
        // its cookie on a passkey-alone finish too, and the assertion is verified in
        // full with user verification, so a step adds nothing to it.
        // A step the browser still holds is ended with the sign-in, in its transaction (Fable 7ed2cf7af nit 2).
        ("sign_in", step) => {
            let state: DiscoverableAuthentication = from_json(ceremony.state)?;
            let outcome = alone(conn, party, org_id, &answer, state, origin).await?;
            if let (SignInOutcome::SignedIn { .. }, Some(step)) = (&outcome, step) {
                sign_in::end(conn, org_id, step).await?;
            }
            Ok(outcome)
        }
        _ => Ok(SignInOutcome::Failed {
            principal_id: ceremony.principal_id,
            failure: Failure::UnknownCeremony,
            second_step: ceremony.kind == "second_step",
            step_ended: false,
        }),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one ceremony's parts, read once by sign_in_finish"
)]
async fn second_step(
    conn: &mut PgConnection,
    party: &Party,
    org_id: Uuid,
    principal_id: Option<Uuid>,
    step: &str,
    answer: &PublicKeyCredential,
    state: &PasskeyAuthentication,
    origin: &Origin<'_>,
) -> Result<SignInOutcome, PasskeyError> {
    let Ok(result) = party.webauthn.finish_passkey_authentication(answer, state) else {
        let live = sign_in::fail(conn, step).await?;
        return Ok(failed_step(principal_id, Failure::Refused, live));
    };
    // A passkey deleted (or its person deactivated) since the begin counts a try, as the other refusals do.
    let Some(stored) = stored(conn, org_id, result.cred_id()).await? else {
        let live = sign_in::fail(conn, step).await?;
        return Ok(failed_step(principal_id, Failure::UnknownPasskey, live));
    };
    if Some(stored.principal_id) != principal_id {
        let live = sign_in::fail(conn, step).await?;
        return Ok(failed_step(principal_id, Failure::UnknownPasskey, live));
    }
    // webauthn-rs checked the counter against the copy in the ceremony's state, taken at the begin; a sign-in
    // since then moved the row. The same rule against the locked row: a counter that did not move up is a clone.
    let counter = result.counter();
    if (counter != 0 || stored.counter != 0) && counter <= stored.counter {
        let live = sign_in::fail(conn, step).await?;
        return Ok(failed_step(principal_id, Failure::Refused, live));
    }
    let Some(person) = sign_in::finish(conn, step).await? else {
        return Ok(failed_step(principal_id, Failure::StepEnded, false));
    };
    signed_in(conn, org_id, person, stored, &result, origin).await
}

async fn alone(
    conn: &mut PgConnection,
    party: &Party,
    org_id: Uuid,
    answer: &PublicKeyCredential,
    state: DiscoverableAuthentication,
    origin: &Origin<'_>,
) -> Result<SignInOutcome, PasskeyError> {
    let Ok((handle, credential_id)) = party.webauthn.identify_discoverable_authentication(answer)
    else {
        return Ok(failed(None, Failure::UnknownPasskey));
    };
    let Some(stored) = stored(conn, org_id, credential_id).await? else {
        return Ok(failed(None, Failure::UnknownPasskey));
    };
    if stored.principal_id != handle {
        return Ok(failed(None, Failure::UnknownPasskey));
    }
    let principal_id = stored.principal_id;
    let Ok(result) =
        party
            .webauthn
            .finish_discoverable_authentication_v2(answer, state, &stored.passkey)
    else {
        return Ok(failed(Some(principal_id), Failure::Refused));
    };
    signed_in(conn, org_id, principal_id, stored, &result, origin).await
}

async fn signed_in(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
    mut stored: Stored,
    result: &webauthn_rs::prelude::AuthenticationResult,
    origin: &Origin<'_>,
) -> Result<SignInOutcome, PasskeyError> {
    let moved = stored.passkey.update_credential(result).unwrap_or(false);
    let secret = if moved {
        Some(
            serde_json::to_vec(&stored.passkey)
                .map_err(|e| PasskeyError::StoredState(e.to_string()))?,
        )
    } else {
        None
    };
    sqlx::query(
        "UPDATE credentials SET last_used_at = clock_timestamp(), secret = coalesce($3, secret) \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(stored.id)
    .bind(secret)
    .execute(&mut *conn)
    .await?;
    let session = session::open(conn, org_id, principal_id, Stage::Full, origin).await?;
    Ok(SignInOutcome::SignedIn {
        principal_id,
        credential_id: CredentialId::from_uuid(stored.id),
        session,
    })
}

const fn failed(principal_id: Option<Uuid>, failure: Failure) -> SignInOutcome {
    SignInOutcome::Failed {
        principal_id,
        failure,
        second_step: false,
        step_ended: false,
    }
}

/// A refused second step; `live` is whether the step outlived the try ([`sign_in::fail`]).
const fn failed_step(principal_id: Option<Uuid>, failure: Failure, live: bool) -> SignInOutcome {
    SignInOutcome::Failed {
        principal_id,
        failure,
        second_step: true,
        step_ended: !live,
    }
}

/// A ceremony taken (deleted) by its finish.
pub(crate) struct Ceremony {
    kind: String,
    principal_id: Option<Uuid>,
    step_hash: Option<Vec<u8>>,
    state: serde_json::Value,
}

/// A live person's passkey, locked for its counter's update.
struct Stored {
    id: Uuid,
    principal_id: Uuid,
    passkey: Passkey,
    /// The signature counter the row holds (webauthn-rs keeps it private without `danger-credential-internals`).
    counter: u32,
}

pub(crate) async fn begin(
    conn: &mut PgConnection,
    org_id: Uuid,
    kind: &str,
    principal_id: Option<Uuid>,
    step_hash: Option<&[u8; 32]>,
    state: &serde_json::Value,
) -> Result<Uuid, PasskeyError> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO passkey_ceremonies (org_id, id, kind, principal_id, step_hash, state, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), clock_timestamp() + make_interval(mins => $7))",
    )
    .bind(org_id)
    .bind(id)
    .bind(kind)
    .bind(principal_id)
    .bind(step_hash.map(<[u8; 32]>::as_slice))
    .bind(state)
    .bind(CEREMONY_MINUTES)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

/// Deletes the live ceremony `id` names and answers it; `None` for an id that is no UUID, unknown, or ended.
pub(crate) async fn take(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: &str,
) -> Result<Option<Ceremony>, PasskeyError> {
    let Ok(id) = Uuid::parse_str(id) else {
        return Ok(None);
    };
    type Row = (
        String,
        Option<Uuid>,
        Option<Vec<u8>>,
        serde_json::Value,
        bool,
    );
    let row: Option<Row> = sqlx::query_as(
        "DELETE FROM passkey_ceremonies WHERE org_id = $1 AND id = $2 \
         RETURNING kind, principal_id, step_hash, state, expires_at > clock_timestamp()",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row
        .filter(|row| row.4)
        .map(|(kind, principal_id, step_hash, state, _)| Ceremony {
            kind,
            principal_id,
            step_hash,
            state,
        }))
}

/// The person's passkeys.
async fn passkeys(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Vec<Passkey>, PasskeyError> {
    let rows: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT secret FROM credentials \
         WHERE org_id = $1 AND principal_id = $2 AND kind = 'passkey' ORDER BY created_at, id",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|secret| {
            serde_json::from_slice(secret).map_err(|e| PasskeyError::StoredState(e.to_string()))
        })
        .collect()
}

/// The passkey with the WebAuthn credential id, when an active person holds it; locked.
async fn stored(
    conn: &mut PgConnection,
    org_id: Uuid,
    credential_id: &[u8],
) -> Result<Option<Stored>, PasskeyError> {
    let row: Option<(Uuid, Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT c.id, c.principal_id, c.secret FROM credentials c \
         JOIN principals p ON p.org_id = c.org_id AND p.id = c.principal_id \
         WHERE c.org_id = $1 AND c.credential_id = $2 AND c.kind = 'passkey' AND p.state = 'active' \
         FOR UPDATE OF c",
    )
    .bind(org_id)
    .bind(credential_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|(id, principal_id, secret)| {
        let value: serde_json::Value = serde_json::from_slice(&secret)
            .map_err(|e| PasskeyError::StoredState(e.to_string()))?;
        let counter = value["cred"]["counter"]
            .as_u64()
            .and_then(|c| u32::try_from(c).ok())
            .ok_or_else(|| PasskeyError::StoredState("a stored passkey has no counter".into()))?;
        Ok(Stored {
            id,
            principal_id,
            passkey: from_json(value)?,
            counter,
        })
    })
    .transpose()
}

/// A value of ours as JSON; failing is the server's fault.
fn json<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, PasskeyError> {
    serde_json::to_value(value).map_err(|e| PasskeyError::StoredState(e.to_string()))
}

/// A state or passkey this server stored, read back; failing is the server's fault.
fn from_json<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, PasskeyError> {
    serde_json::from_value(value).map_err(|e| PasskeyError::StoredState(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_party_needs_an_origin_under_its_id() {
        assert!(Party::new("krishiv.example", "https://krishiv.example", "Krishiv").is_ok());
        assert!(matches!(
            Party::new("krishiv.example", "not a url", "Krishiv"),
            Err(PasskeyError::Party(_))
        ));
        assert!(matches!(
            Party::new("krishiv.example", "https://elsewhere.example", "Krishiv"),
            Err(PasskeyError::Party(_))
        ));
    }

    #[test]
    fn reasons_are_distinct_words() {
        let all = [
            Failure::UnknownCeremony,
            Failure::UnknownPasskey,
            Failure::Refused,
            Failure::StepEnded,
        ];
        let mut words: Vec<_> = all.iter().map(|f| f.reason()).collect();
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), all.len());
    }
}
