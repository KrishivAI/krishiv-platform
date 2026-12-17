// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Signing in with a password (3 and 5) and the second step it leaves pending.
//!
//! **[`password`]** reads the candidate in a short transaction of the organization the handler found (`tenancy.md`
//! section 4 rule 7) and ends it before any argon2 run; then it opens the writing transaction, reads the methods,
//! the person, their password and second steps again (a change made while argon2 ran wins: a changed password is the
//! wrong one, a deactivated person an unknown address) and answers it open, with the outcome: the handler writes the audit record (`session.sign_in`, or the failure's
//! [`Failure::reason`]) and commits. The password is verified for every outcome but the organization's refusal of
//! passwords, against a dummy hash when the address has none
//! ([`crate::credential::password::verify_unknown`]), so an unknown address
//! and a wrong password take the same time; every [`Outcome::Failed`] is one answer on the wire. A right password:
//! - for a person with a passkey or a one-time code: a [`Step`] (`second_step`), and nothing else is opened;
//! - for a person with neither, inside the enrolment window: a restricted session (`enrol`, section 6a rule 1);
//! - for a person with neither, after it: [`Failure::SecondFactorMissing`], the same failed sign-in.
//!
//! A hash made with older parameters is replaced in the writing transaction, only where the stored hash is still
//! the one verified ([`crate::credential::password::needs_rehash`]).
//!
//! **The step.** `kstp_<the organization id's 26 characters>_<52 characters>` ([`crate::opaque`]'s form), cookie
//! [`STEP_COOKIE`] on `/api/v1/auth/` only; the table `sign_in_steps` stores its hash. It is not a session:
//! [`crate::session::find`] never reads it, so a password alone reaches no route. It lives [`STEP_MINUTES`] and
//! takes [`MAX_TRIES`] wrong second steps ([`fail`]); the second step's handler [`finish`]es it in the transaction
//! that opens the full session.
//!
//! argon2 is slow by design (about 19 MiB and tens of milliseconds a call): every run here is awaited under one of
//! the process's hashing slots, on the blocking pool ([`crate::credential::password::verify_in_slot`]). No pooled
//! connection or open transaction is held while a call waits for a slot or runs (Fable 585616e P2).

use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::Secret;
use sha2::Digest as _;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::SecondStepKind;
use crate::credential::{CredentialError, password as pw};
use crate::opaque;
use crate::session::{self, Origin, Stage};

/// The step's cookie.
pub const STEP_COOKIE: &str = "krishiv_step";

/// The step's text prefix.
pub const STEP_PREFIX: &str = "kstp";

/// How long a step waits for its second step, in minutes.
pub const STEP_MINUTES: i32 = 5;

/// Wrong second steps a step takes; the last one ends it.
pub const MAX_TRIES: i16 = 5;

/// The domain tag hashed before a step's text.
const DOMAIN: &[u8] = b"krishiv.sign_in_step.v1\0";

/// The organization's `sign_in.methods` value that takes a password (section 6a rule 3); its absence means it.
pub(crate) const PASSWORD_METHOD: &str = "password_and_second_step";

/// A pending second step just opened: its text goes to [`STEP_COOKIE`] once and is never stored.
#[derive(Debug)]
pub struct Step {
    /// The cookie's value.
    pub text: Secret,
}

/// Why a sign-in failed: the audit record's reason word. The wire answer is the same for all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// No active person has the address.
    UnknownAddress,
    /// The person has no password (a passkey or a provider signs them in).
    NoPassword,
    /// The password is wrong.
    WrongPassword,
    /// The password is right, but the person has no second step and the enrolment window is closed (section 6a
    /// rule 1).
    SecondFactorMissing,
}

impl Failure {
    /// The reason word of the audit record.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::UnknownAddress => "unknown_address",
            Self::NoPassword => "no_password",
            Self::WrongPassword => "wrong_password",
            Self::SecondFactorMissing => "second_factor_missing",
        }
    }
}

/// What a password sign-in did.
#[derive(Debug)]
pub enum Outcome {
    /// `second_step`: the step's cookie is set; the page offers `second_steps`.
    SecondStep {
        /// The person.
        principal_id: Uuid,
        /// The step.
        step: Step,
        /// The second steps the person has, in [`SecondStepKind`]'s order.
        second_steps: Vec<SecondStepKind>,
    },
    /// `enrol`: a restricted session; its cookie is set.
    Enrol {
        /// The person.
        principal_id: Uuid,
        /// The session.
        session: session::Opened,
    },
    /// The failed sign-in (section 2 item 5): one answer for every [`Failure`].
    Failed {
        /// The person, when the address is an active person's.
        principal_id: Option<Uuid>,
        /// Why.
        failure: Failure,
    },
}

/// A sign-in, its transaction still open: the caller writes the audit record in it, then commits.
#[derive(Debug)]
pub struct Attempt {
    /// The open transaction, scoped to the organization.
    pub tx: TenantTx,
    /// What happened.
    pub outcome: Outcome,
}

/// Why a sign-in could not be tried.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// `platformd init` has run but the setup link has not been redeemed: the organization has no row yet, so
    /// there is nobody to sign in and no table to record the try in. The handler answers it as an unknown address
    /// (section 2 item 5), as before `init`.
    #[error("the organization is not set up yet")]
    NotSetUp,
    /// The organization's `sign_in.methods` takes no password (`403 password_sign_in_off`, section 6a rule 3).
    #[error("this organization signs in without a password")]
    PasswordSignInOff,
    /// A credential's work failed (random bytes, hashing).
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The store refused.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for SignInError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// A `candidate` row: the person, their password's id and hash, whether the enrolment window is open.
type CandidateRow = (Uuid, Option<Uuid>, Option<Vec<u8>>, bool);

/// The person an address names, as [`password`] reads them.
struct Candidate {
    principal_id: Uuid,
    password: Option<(Uuid, Vec<u8>)>,
    in_window: bool,
}

/// `POST /api/v1/auth/password` in the organization `org_id`.
///
/// # Errors
/// [`SignInError::NotSetUp`] before the setup link is redeemed; [`SignInError::PasswordSignInOff`] under
/// `passkey_only` and `oidc_only`, before any password is read; a store
/// or credential failure. A refused sign-in is not an error: it is [`Outcome::Failed`].
pub async fn password(
    store: &Store,
    org_id: Uuid,
    email: &str,
    password: &str,
    origin: &Origin<'_>,
) -> Result<Attempt, SignInError> {
    // A short read, ended before a hashing slot is asked for: no pooled connection or open transaction waits on
    // argon2 (Fable 585616e P2). The writing transaction below reads the row again.
    let (seen, steps_seen) = {
        let mut tx = store.organization(org_id).await?;
        let set_up: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
                .bind(org_id)
                .fetch_one(&mut *tx)
                .await?;
        if !set_up {
            return Err(SignInError::NotSetUp);
        }
        if !password_allowed(&mut tx, org_id).await? {
            return Err(SignInError::PasswordSignInOff);
        }
        let seen = candidate(&mut tx, org_id, email).await?;
        let steps = match &seen {
            Some(c) => second_steps(&mut tx, org_id, c.principal_id).await?,
            None => Vec::new(),
        };
        tx.commit().await?;
        (seen, steps)
    };

    let Some(seen) = seen else {
        pw::verify_unknown_in_slot(password).await?;
        let tx = store.organization(org_id).await?;
        return Ok(failed(tx, None, Failure::UnknownAddress));
    };
    let principal_id = seen.principal_id;
    let Some((credential_id, stored)) = seen.password else {
        pw::verify_unknown_in_slot(password).await?;
        let tx = store.organization(org_id).await?;
        return Ok(failed(tx, Some(principal_id), Failure::NoPassword));
    };
    let phc = String::from_utf8_lossy(&stored).into_owned();
    if !pw::verify_in_slot(password, &phc).await? {
        let tx = store.organization(org_id).await?;
        return Ok(failed(tx, Some(principal_id), Failure::WrongPassword));
    }
    // The outcome before the re-hash: a right password that opens nothing answers the failed sign-in after one
    // argon2 run, as a wrong one does, and leaves the stored hash as it is.
    if steps_seen.is_empty() && !seen.in_window {
        let tx = store.organization(org_id).await?;
        return Ok(failed(tx, Some(principal_id), Failure::SecondFactorMissing));
    }
    let rehashed = if pw::needs_rehash(&phc) {
        Some(pw::hash_in_slot(password).await?)
    } else {
        None
    };

    // The writing transaction. What the read saw may have changed while argon2 ran: the methods, the person's
    // state, their password, their second steps and the window are read again here.
    let mut tx = store.organization(org_id).await?;
    if !password_allowed(&mut tx, org_id).await? {
        return Err(SignInError::PasswordSignInOff);
    }
    let now = candidate(&mut tx, org_id, email).await?;
    let Some(now) = now.filter(|c| c.principal_id == principal_id) else {
        // Deactivated, or the address is no longer theirs.
        return Ok(failed(tx, None, Failure::UnknownAddress));
    };
    if now.password.as_ref() != Some(&(credential_id, stored.clone())) {
        // The password changed or was removed since the read: the one tried is not the current one.
        return Ok(failed(tx, Some(principal_id), Failure::WrongPassword));
    }
    let second_steps = second_steps(&mut tx, org_id, principal_id).await?;
    if second_steps.is_empty() && !now.in_window {
        return Ok(failed(tx, Some(principal_id), Failure::SecondFactorMissing));
    }
    // `secret = $4` keeps a password changed since the read: the newer one stays. `last_used_at` is the password's
    // last verification: it moves here, before a second step that may never come.
    sqlx::query(
        "UPDATE credentials SET last_used_at = clock_timestamp(), secret = coalesce($3, secret) \
         WHERE org_id = $1 AND id = $2 AND secret = $4",
    )
    .bind(org_id)
    .bind(credential_id)
    .bind(rehashed.as_ref().map(String::as_bytes))
    .bind(&stored)
    .execute(&mut *tx)
    .await?;

    if !second_steps.is_empty() {
        let step = open_step(&mut tx, org_id, principal_id).await?;
        return Ok(Attempt {
            tx,
            outcome: Outcome::SecondStep {
                principal_id,
                step,
                second_steps,
            },
        });
    }
    let session = session::open(&mut tx, org_id, principal_id, Stage::Enrol, origin).await?;
    Ok(Attempt {
        tx,
        outcome: Outcome::Enrol {
            principal_id,
            session,
        },
    })
}

/// Whether the organization's `sign_in.methods` takes a password (section 6a rule 3): its absence means it does.
///
/// # Errors
/// A database refusal.
pub(crate) async fn password_allowed(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> Result<bool, sqlx::Error> {
    Ok(methods(conn, org_id).await? == PASSWORD_METHOD)
}

/// The organization's `sign_in.methods` (section 6a rule 3), `password_and_second_step` when it is not set.
///
/// # Errors
/// A database refusal.
pub(crate) async fn methods(conn: &mut PgConnection, org_id: Uuid) -> Result<String, sqlx::Error> {
    let methods: Option<String> = sqlx::query_scalar(concat!(
        "SELECT ",
        crate::common::org_setting_text!("sign_in.methods")
    ))
    .bind(org_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(methods.unwrap_or_else(|| PASSWORD_METHOD.to_owned()))
}

fn failed(tx: TenantTx, principal_id: Option<Uuid>, failure: Failure) -> Attempt {
    Attempt {
        tx,
        outcome: Outcome::Failed {
            principal_id,
            failure,
        },
    }
}

/// The active person whose address is `email` (compared in lower case, D 6), with their password and whether
/// their enrolment window is open.
async fn candidate(
    conn: &mut PgConnection,
    org_id: Uuid,
    email: &str,
) -> Result<Option<Candidate>, sqlx::Error> {
    // Postgres text holds no NUL (SQLSTATE 22021, a 500), and no stored address has one: setup and invitations
    // refuse control characters. Such an address is unknown, as any other, so the caller still runs argon2.
    if email.contains('\0') {
        return Ok(None);
    }
    let row: Option<CandidateRow> = sqlx::query_as(
        "SELECT p.id, c.id, c.secret, coalesce(p.enrol_until > clock_timestamp(), false) \
         FROM principals p \
         LEFT JOIN credentials c ON c.org_id = p.org_id AND c.principal_id = p.id AND c.kind = 'password' \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' AND p.email_key = $2",
    )
    .bind(org_id)
    .bind(krishiv_platform_types::names::email_key(email))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(principal_id, id, secret, in_window)| Candidate {
        principal_id,
        password: id.zip(secret),
        in_window,
    }))
}

/// The second steps the person has enrolled, in [`SecondStepKind`]'s order.
async fn second_steps(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Vec<SecondStepKind>, sqlx::Error> {
    let (totp, passkey): (bool, bool) = sqlx::query_as(
        "SELECT coalesce(bool_or(kind = 'totp'), false), coalesce(bool_or(kind = 'passkey'), false) \
         FROM credentials WHERE org_id = $1 AND principal_id = $2",
    )
    .bind(org_id)
    .bind(principal_id)
    .fetch_one(&mut *conn)
    .await?;
    let mut kinds = Vec::with_capacity(2);
    if totp {
        kinds.push(SecondStepKind::Totp);
    }
    if passkey {
        kinds.push(SecondStepKind::Passkey);
    }
    Ok(kinds)
}

/// The stored value of a step's text.
#[must_use]
pub fn step_hash(text: &str) -> [u8; 32] {
    let mut digest = sha2::Sha256::new();
    digest.update(DOMAIN);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// The organization a step's text names, read with no database call; `None` for text of another form.
#[must_use]
pub fn step_org(text: &str) -> Option<Uuid> {
    opaque::split(STEP_PREFIX, text).map(|(org, _)| org)
}

async fn open_step(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<Step, SignInError> {
    let text = opaque::generate(STEP_PREFIX, org_id)?;
    sqlx::query(
        "INSERT INTO sign_in_steps (org_id, hash, principal_id, created_at, expires_at) \
         VALUES ($1, $2, $3, clock_timestamp(), clock_timestamp() + make_interval(mins => $4))",
    )
    .bind(org_id)
    .bind(step_hash(text.expose()).as_slice())
    .bind(principal_id)
    .bind(STEP_MINUTES)
    .execute(&mut *conn)
    .await?;
    Ok(Step { text })
}

/// The `Set-Cookie` value that hands the step to the browser: `HttpOnly`, `Secure`, `SameSite=Strict`, sent only
/// to `/api/v1/auth/`, for [`STEP_MINUTES`].
#[must_use]
pub fn set_step_cookie(text: &Secret) -> String {
    let max_age = i64::from(STEP_MINUTES) * 60;
    format!(
        "{STEP_COOKIE}={}; Path=/api/v1/auth/; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age}",
        text.expose()
    )
}

/// The `Set-Cookie` value that removes the step's cookie (the second step done or given up).
#[must_use]
pub fn clear_step_cookie() -> String {
    format!("{STEP_COOKIE}=; Path=/api/v1/auth/; HttpOnly; Secure; SameSite=Strict; Max-Age=0")
}

/// A live step's person, in a transaction already under [`step_org`]`(text)`; `None` for text of another form,
/// an unknown, ended or used-up step, or one whose person is no longer `active`.
///
/// # Errors
/// A database refusal.
pub async fn find(conn: &mut PgConnection, text: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(org_id) = step_org(text) else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT s.principal_id FROM sign_in_steps s \
         JOIN principals p ON p.org_id = s.org_id AND p.id = s.principal_id \
         WHERE s.org_id = $1 AND s.hash = $2 AND p.state = 'active' \
           AND s.expires_at > clock_timestamp() AND s.tries < $3",
    )
    .bind(org_id)
    .bind(step_hash(text).as_slice())
    .bind(MAX_TRIES)
    .fetch_optional(&mut *conn)
    .await
}

/// Counts a wrong second step against the step; the [`MAX_TRIES`]th ends it. Answers whether the step is still
/// live. The caller commits the transaction although it answers a refusal: a dropped transaction drops the count,
/// and the step would never end. The tries are per step, and a new password sign-in opens a new step, so a
/// one-time-code route needs its own limit per person as well (`/auth/totp`, when it is built).
///
/// # Errors
/// A database refusal.
pub async fn fail(conn: &mut PgConnection, text: &str) -> Result<bool, sqlx::Error> {
    let Some(org_id) = step_org(text) else {
        return Ok(false);
    };
    let tries: Option<i16> = sqlx::query_scalar(
        "UPDATE sign_in_steps SET tries = tries + 1 \
         WHERE org_id = $1 AND hash = $2 AND tries < $3 AND expires_at > clock_timestamp() \
         RETURNING tries",
    )
    .bind(org_id)
    .bind(step_hash(text).as_slice())
    .bind(MAX_TRIES)
    .fetch_optional(&mut *conn)
    .await?;
    match tries {
        Some(t) if t < MAX_TRIES => Ok(true),
        Some(_) => {
            sqlx::query("DELETE FROM sign_in_steps WHERE org_id = $1 AND hash = $2")
                .bind(org_id)
                .bind(step_hash(text).as_slice())
                .execute(&mut *conn)
                .await?;
            Ok(false)
        }
        None => Ok(false),
    }
}

/// Ends a live step for its second step's success and answers its person, in the transaction that opens the full
/// session; `None` as [`find`] answers it (and then nothing is ended).
///
/// # Errors
/// A database refusal.
pub async fn finish(conn: &mut PgConnection, text: &str) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(org_id) = step_org(text) else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "DELETE FROM sign_in_steps s USING principals p \
         WHERE s.org_id = $1 AND s.hash = $2 AND p.org_id = s.org_id AND p.id = s.principal_id \
           AND p.state = 'active' AND s.expires_at > clock_timestamp() AND s.tries < $3 \
         RETURNING s.principal_id",
    )
    .bind(org_id)
    .bind(step_hash(text).as_slice())
    .bind(MAX_TRIES)
    .fetch_optional(&mut *conn)
    .await
}

/// Ends the step of `text` in `org_id` whatever its tries, for a sign-in that did not need it: a passkey alone that
/// finishes while the browser holds a step's cookie. The answer clears the cookie, so the row would only wait out
/// its five minutes (Fable 7ed2cf7af nit 2).
///
/// # Errors
/// A database refusal.
pub async fn end(conn: &mut PgConnection, org_id: Uuid, text: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sign_in_steps WHERE org_id = $1 AND hash = $2")
        .bind(org_id)
        .bind(step_hash(text).as_slice())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn a_step_names_its_organization_and_is_no_session() -> TestResult {
        let org = Uuid::new_v4();
        let text = opaque::generate(STEP_PREFIX, org)?;
        assert!(text.expose().starts_with("kstp_"));
        assert_eq!(step_org(text.expose()), Some(org));
        assert_eq!(session::org_of(text.expose()), None, "not a session's form");
        assert_ne!(step_hash(text.expose()), session::hash(text.expose()));
        Ok(())
    }

    #[test]
    fn the_step_cookie_is_strict_and_short() {
        assert_eq!(
            set_step_cookie(&Secret::new("kstp_x")),
            "krishiv_step=kstp_x; Path=/api/v1/auth/; HttpOnly; Secure; SameSite=Strict; Max-Age=300"
        );
        assert!(clear_step_cookie().starts_with("krishiv_step=;"));
        assert!(clear_step_cookie().ends_with("Max-Age=0"));
    }

    #[test]
    fn reasons_are_distinct_words() {
        let all = [
            Failure::UnknownAddress,
            Failure::NoPassword,
            Failure::WrongPassword,
            Failure::SecondFactorMissing,
        ];
        let mut words: Vec<_> = all.iter().map(|f| f.reason()).collect();
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), all.len());
    }

    /// Sign-ins and password changes waiting for a hashing slot hold no pooled connection (Fable 585616e P2): with
    /// every slot taken and more of them waiting than the pool has connections, another request's query is served.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn waiting_for_a_slot_holds_no_connection() -> TestResult {
        use crate::setup::{SetupRequest, redeem};
        use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
        use std::time::Duration;

        let db = krishiv_platform_testkit::TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, asha) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        let mut tx = db.store.organization(org).await?;
        let this = session::open(&mut tx, org, asha, Stage::Full, &Origin::default()).await?;
        tx.commit().await?;

        let slots = crate::credential::password::take_all_slots().await?;
        let mut waiting = Vec::new();
        for i in 0..6 {
            let store = db.store.clone();
            let email = if i % 2 == 0 {
                "nobody@example.com"
            } else {
                "asha@example.com"
            };
            waiting.push(tokio::spawn(async move {
                password(&store, org, email, "not the password", &Origin::default())
                    .await
                    .map(|a| matches!(a.outcome, Outcome::Failed { .. }))
                    .map_err(|e| e.to_string())
            }));
        }
        let mut changes = Vec::new();
        for _ in 0..2 {
            let store = db.store.clone();
            changes.push(tokio::spawn(async move {
                crate::password_change::change(
                    &store,
                    org,
                    asha,
                    this.id,
                    "not it",
                    "a new long password",
                )
                .await
                .is_err()
            }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let served = tokio::time::timeout(Duration::from_secs(5), async {
            let mut tx = db.store.organization(org).await?;
            let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *tx).await?;
            tx.commit().await?;
            Ok::<_, Box<dyn std::error::Error>>(one)
        })
        .await;
        drop(slots);
        assert!(
            matches!(served, Ok(Ok(1))),
            "another query waited for a connection: {served:?}"
        );
        for call in waiting {
            assert_eq!(call.await?, Ok(true));
        }
        for call in changes {
            assert!(call.await?);
        }
        Ok(())
    }
}
