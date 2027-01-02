// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/auth/invitations/{code}:accept` ([`auth::ACCEPT`]): a person uses an invitation or a reset code.
//! What it does depends on the organization's `sign_in.methods`:
//!
//! - **`password_and_second_step`:** sets the password, uses the code up, makes an invited person `active`, opens
//!   their enrolment window ([`ENROL_WINDOW_HOURS`]) and answers `enrol` with a restricted session's cookie.
//! - **`passkey_only`:** opens a restricted session of [`session::ENROL_MINUTES`] and writes nothing else. The code
//!   stays live, so a person who closes the page asks again with the same link; the passkey's registration uses the
//!   code up and makes the person `active` (`POST /me/credentials/passkey:finish`). Until then an invited person
//!   stays `pending`, and their restricted session lives only as long as the code ([`session::find`]); a new code
//!   ends the sessions opened with the earlier one.
//! - **`oidc_only`:** answers the provider's address and sets the state cookie, as `/auth/oidc/{provider}:begin`.
//!   The first sign-in there uses the code up (`crate::oidc_callback`).
//!
//! **Refusals.** An unknown, malformed, used or expired code, and one whose person is no longer in the state the
//! code is for, answer the same `404`, as `GET /auth/invitations/{code}` does. The route is public and limited per
//! client address. A refused password (`400`) leaves the code live.
//!
//! **A reset of only the second step** (`:reset-second-step`) keeps the password, so its `reset` code asks for that
//! password and does not change it ([`crate::person::reset_second_step`]); the full reset deletes the password, so
//! its codes set a new one. Where nobody signs in with a password it cannot be asked for, so such a code answers the
//! `404` there; a change of `sign_in.methods` uses it up ([`crate::invitation::void_second_step`]).
//!
//! **Twice at once.** The password is hashed outside any transaction; then one transaction locks the
//! person's row and the code's, in the order a new code does, and uses the code up. So of two requests with one code
//! the second finds none and answers `404`, and a code replaced meanwhile opens nothing.
//!
//! **Audit.** Each accept writes one `person.accept` record with the person as its principal, in the transaction
//! that does the work. A wrong current password on a reset link writes a `denied` one that names the person as its
//! object, not its principal.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRequest as _, Path, Request, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, HttpError};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{StoreError, TenantTx, ways_in};
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId as _, SupportId};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::{self, AcceptInvitation, Accepted, SignInState};
use crate::credential::passkey::{OIDC_ONLY, PASSKEY_ONLY};
use crate::credential::password;
use crate::invitation::{PREFIX, hash};
use crate::oidc_sign_in::{bodiless, sign_in_methods, start};
use crate::passkey_routes::{append_cookie, party};
use crate::routes::{AuthApi, Caller, action, commit, field, internal, store_failure};
use crate::session::{self, Opened, Origin, Stage};
use crate::setup::ENROL_WINDOW_HOURS;
use crate::sign_in::{PASSWORD_METHOD, methods};

/// The person a live code is for.
struct Coded {
    person: Uuid,
    /// `invite` or `reset`.
    kind: String,
}

/// `POST /api/v1/auth/invitations/{code}:accept`.
pub(crate) async fn accept(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::ACCEPT.path, from.address) {
        return Ok(refused.into_response());
    }
    let body = if bodiless(&headers) {
        AcceptInvitation { password: None }
    } else {
        let ApiJson(body) = ApiJson::<AcceptInvitation>::from_request(request, &()).await?;
        body
    };
    let Ok(Path(code)) = path else {
        return Err(not_found());
    };
    let Some((org_id, _)) = crate::opaque::split(PREFIX, &code) else {
        return Err(not_found());
    };
    let mut tx = organization(&api, org_id).await?;
    let coded = live(&mut tx, org_id, &code).await.map_err(database)?;
    let method = methods(&mut tx, org_id).await.map_err(database)?;
    let kept = match &coded {
        Some(coded) if coded.kind == "reset" => password_of(&mut tx, org_id, coded.person)
            .await
            .map_err(database)?
            .map(|phc| (coded.person, phc)),
        _ => None,
    };
    tx.rollback().await.map_err(|e| store_failure(&e))?;
    // A code that needs the current password opens nothing without it.
    if coded.is_none() || (kept.is_some() && method != PASSWORD_METHOD) {
        return Err(not_found());
    }
    let accepting = Accepting {
        api: &api,
        org_id,
        code: &code,
        from,
        support: support.map(|Extension(s)| s.to_string()),
    };
    if method == PASSWORD_METHOD {
        let Some(new) = body.password else {
            return Err(field(
                "password",
                "is required",
                "Choose a password to finish.",
            ));
        };
        if let Some((person, phc)) = kept {
            return accepting.keeping_password(new.expose(), person, &phc).await;
        }
        return accepting.by_password(new.expose()).await;
    }
    if body.password.is_some() {
        return Err(field(
            "password",
            "this organization does not sign in with passwords",
            "The password is refused.",
        ));
    }
    match method.as_str() {
        PASSKEY_ONLY => accepting.by_passkey().await,
        OIDC_ONLY => accepting.by_provider().await,
        _ => Err(internal("an unknown sign-in method is set")),
    }
}

/// One request with a live code.
struct Accepting<'a> {
    api: &'a AuthApi,
    org_id: Uuid,
    code: &'a str,
    from: Caller,
    support: Option<String>,
}

impl Accepting<'_> {
    /// Sets the password, uses the code up and opens the enrolment window.
    async fn by_password(&self, new: &str) -> Result<Response, HttpError> {
        password::check_new(new)
            .map_err(|e| field("password", e.to_string(), "The password is refused."))?;
        let phc = password::hash_in_slot(new)
            .await
            .map_err(|_| internal("the password did not hash"))?;
        let mut tx = self.begin(PASSWORD_METHOD).await?;
        self.locked(&mut tx).await?;
        let used: Option<(Uuid, String)> = sqlx::query_as(
            "UPDATE invitations SET used_at = clock_timestamp() \
             WHERE org_id = $1 AND hash = $2 AND used_at IS NULL AND expires_at > clock_timestamp() \
             RETURNING principal_id, kind",
        )
        .bind(self.org_id)
        .bind(hash(self.code).as_slice())
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?;
        let Some((person, kind)) = used else {
            return Err(not_found());
        };
        // The person may have been deactivated or bound to a provider since the read: the code's own state guards.
        let opened_window = sqlx::query(
            "UPDATE principals SET state = 'active', version = version + 1, \
                    enrol_until = clock_timestamp() + make_interval(hours => $3) \
             WHERE org_id = $1 AND id = $2 AND kind = 'person' \
               AND state = CASE $4 WHEN 'invite' THEN 'pending' ELSE 'active' END",
        )
        .bind(self.org_id)
        .bind(person)
        .bind(ENROL_WINDOW_HOURS)
        .bind(&kind)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        if opened_window.rows_affected() == 0 {
            return Err(not_found());
        }
        sqlx::query(
            "INSERT INTO credentials (org_id, id, principal_id, kind, secret) VALUES ($1, $2, $3, 'password', $4) \
             ON CONFLICT (org_id, principal_id, kind) WHERE kind IN ('password', 'totp') \
             DO UPDATE SET secret = EXCLUDED.secret",
        )
        .bind(self.org_id)
        .bind(Uuid::new_v4())
        .bind(person)
        .bind(phc.as_bytes())
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        session::end_enrol(&mut tx, self.org_id, person)
            .await
            .map_err(database)?;
        self.enrol(tx, &Coded { person, kind }, "password").await
    }

    /// A reset of only the second step: the code and the current password together open the enrolment window. The
    /// password is checked, not changed, and a wrong one leaves the code unused.
    async fn keeping_password(
        &self,
        given: &str,
        person: Uuid,
        phc: &str,
    ) -> Result<Response, HttpError> {
        let tried = PersonId::from_uuid(person).to_string();
        if let Err(refused) = self.api.limits().address(auth::ACCEPT.path, &tried) {
            return Ok(refused.into_response());
        }
        let right = password::verify_in_slot(given, phc)
            .await
            .map_err(|_| internal("the password did not verify"))?;
        if !right {
            self.refused_password(person).await?;
            return Err(field(
                "password",
                "is not the current password",
                "Enter the password you sign in with.",
            ));
        }
        self.api.limits().succeeded(auth::ACCEPT.path, &tried);
        let mut tx = self.begin(PASSWORD_METHOD).await?;
        let coded = self.locked(&mut tx).await?;
        // The password may have changed since it was read, outside this transaction. The row lock holds a change that
        // has not committed yet until this commits, so that its end of sessions takes the one opened here too.
        sqlx::query(
            "SELECT 1 FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password' \
             FOR NO KEY UPDATE",
        )
        .bind(self.org_id)
        .bind(coded.person)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        let now = password_of(&mut tx, self.org_id, coded.person)
            .await
            .map_err(database)?;
        if now.as_deref() != Some(phc) {
            return Err(not_found());
        }
        sqlx::query(
            "UPDATE invitations SET used_at = clock_timestamp() WHERE org_id = $1 AND hash = $2",
        )
        .bind(self.org_id)
        .bind(hash(self.code).as_slice())
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        sqlx::query(
            "UPDATE principals SET version = version + 1, \
                    enrol_until = clock_timestamp() + make_interval(hours => $3) \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(self.org_id)
        .bind(coded.person)
        .bind(ENROL_WINDOW_HOURS)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
        session::end_enrol(&mut tx, self.org_id, coded.person)
            .await
            .map_err(database)?;
        self.enrol(tx, &coded, "password").await
    }

    /// Opens a restricted session; the passkey's registration does the rest.
    async fn by_passkey(&self) -> Result<Response, HttpError> {
        // An install without a relying party cannot register a passkey: say so before a session is opened.
        party(self.api)?;
        let mut tx = self.begin(PASSKEY_ONLY).await?;
        let coded = self.locked(&mut tx).await?;
        self.enrol(tx, &coded, "passkey").await
    }

    /// Sends the person to the organization's provider.
    async fn by_provider(&self) -> Result<Response, HttpError> {
        let mut tx = self.begin(OIDC_ONLY).await?;
        let choices = sign_in_methods(
            &mut tx,
            self.org_id,
            self.api.passkeys().is_some(),
            self.api.seed_sealer().is_some(),
        )
        .await
        .map_err(database)?;
        tx.rollback().await.map_err(|e| store_failure(&e))?;
        let provider = choices.oidc.first().ok_or_else(|| {
            HttpError(
                ApiError::new(
                    ErrorCode::Unavailable,
                    "This organization has no sign-in provider that is switched on.",
                )
                .with_hint(
                    "Ask an organization admin to switch a provider on, then open the link again.",
                ),
            )
        })?;
        // The provider is asked with no transaction open.
        let started = start(self.api, self.org_id, provider.id, None).await?;
        let mut tx = self.begin(OIDC_ONLY).await?;
        let coded = self.locked(&mut tx).await?;
        self.record(&mut tx, &coded, "oidc", "redirect").await?;
        commit(tx).await?;
        let mut response = ApiJson(Accepted {
            state: None,
            authorization_url: Some(started.authorization_url),
        })
        .into_response();
        append_cookie(&mut response, &started.cookie)?;
        Ok(response)
    }

    /// Records a wrong current password on a reset link, counted by section 5.4 and committed before the answer.
    /// The record has no principal (section 5.1 rule 3: nobody is proven); it names the person as its object.
    async fn refused_password(&self, person: Uuid) -> Result<(), HttpError> {
        let id = PersonId::from_uuid(person).to_string();
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            action(&auth::ACCEPT),
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some("wrong_password"),
            },
        );
        record.object = Some(Object {
            kind: "person",
            id: Some(&id),
            name: None,
        });
        record.details = &[
            ("purpose", "reset"),
            ("method", PASSWORD_METHOD),
            ("state", "failed"),
        ];
        record.client_ip = self.from.address;
        record.user_agent = self.from.user_agent.as_deref();
        record.support_id = self.support.as_deref();
        let mut tx = organization(self.api, self.org_id).await?;
        let counted = match self.from.address {
            Some(source_address) => count_denial(
                &mut tx,
                &Denial::SignIn {
                    source_address,
                    name_hash: Sha256::digest(id.as_bytes()).into(),
                },
                self.api.denial_minute(),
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
        commit(tx).await
    }

    /// The organization's transaction, in which the sign-in setting is still `method` and stays so to its end: no
    /// restricted session is opened for a method that has just changed.
    async fn begin(&self, method: &str) -> Result<TenantTx, HttpError> {
        let mut tx = organization(self.api, self.org_id).await?;
        ways_in::hold_methods(&mut tx, self.org_id)
            .await
            .map_err(database)?;
        if methods(&mut tx, self.org_id).await.map_err(database)? != method {
            return Err(HttpError(ApiError::new(
                ErrorCode::Conflict,
                "The organization's sign-in setting changed. Open the link again.",
            )));
        }
        Ok(tx)
    }

    /// The code's person, with their row and then the code's held to the end of `tx`: a reinvite, a reset or another
    /// accept waits, and one that came first is seen by the read after the locks.
    async fn locked(&self, tx: &mut TenantTx) -> Result<Coded, HttpError> {
        sqlx::query(
            "SELECT 1 FROM principals WHERE org_id = $1 AND id = ( \
                 SELECT principal_id FROM invitations WHERE org_id = $1 AND hash = $2 AND used_at IS NULL) \
             FOR NO KEY UPDATE",
        )
        .bind(self.org_id)
        .bind(hash(self.code).as_slice())
        .execute(&mut **tx)
        .await
        .map_err(database)?;
        sqlx::query(
            "SELECT 1 FROM invitations WHERE org_id = $1 AND hash = $2 AND used_at IS NULL FOR UPDATE",
        )
        .bind(self.org_id)
        .bind(hash(self.code).as_slice())
        .execute(&mut **tx)
        .await
        .map_err(database)?;
        live(tx, self.org_id, self.code)
            .await
            .map_err(database)?
            .ok_or_else(not_found)
    }

    /// Opens the person's restricted session, writes the record, commits, and answers `enrol` with the cookie.
    async fn enrol(
        &self,
        mut tx: TenantTx,
        coded: &Coded,
        method: &str,
    ) -> Result<Response, HttpError> {
        let address = self.from.address.map(|a| a.to_string());
        let origin = Origin {
            client: self.from.user_agent.as_deref(),
            address: address.as_deref(),
        };
        let opened: Opened =
            session::open(&mut tx, self.org_id, coded.person, Stage::Enrol, &origin)
                .await
                .map_err(crate::own::credential_failure)?;
        self.record(&mut tx, coded, method, "enrol").await?;
        commit(tx).await?;
        let mut response = ApiJson(Accepted {
            state: Some(SignInState::Enrol),
            authorization_url: None,
        })
        .into_response();
        append_cookie(
            &mut response,
            &session::set_cookie(&opened.text, opened.stage),
        )?;
        Ok(response)
    }

    async fn record(
        &self,
        tx: &mut TenantTx,
        coded: &Coded,
        method: &str,
        state: &str,
    ) -> Result<(), HttpError> {
        let person = PersonId::from_uuid(coded.person).to_string();
        let details = [
            ("purpose", coded.kind.as_str()),
            ("method", method),
            ("state", state),
        ];
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            action(&auth::ACCEPT),
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &person,
            name: None,
            kind: PrincipalKind::Person,
        });
        record.details = &details;
        record.client_ip = self.from.address;
        record.user_agent = self.from.user_agent.as_deref();
        record.support_id = self.support.as_deref();
        write_record(tx, &record)
            .await
            .map(|_| ())
            .map_err(|e| store_failure(&e))
    }
}

/// The person of a live code, `None` for every code that is not one (see the module doc).
async fn live(
    conn: &mut PgConnection,
    org_id: Uuid,
    code: &str,
) -> Result<Option<Coded>, sqlx::Error> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT p.id, i.kind FROM invitations i \
         JOIN principals p ON p.org_id = i.org_id AND p.id = i.principal_id AND p.kind = 'person' \
         WHERE i.org_id = $1 AND i.hash = $2 AND i.used_at IS NULL AND i.expires_at > clock_timestamp() \
           AND p.state = CASE i.kind WHEN 'invite' THEN 'pending' ELSE 'active' END",
    )
    .bind(org_id)
    .bind(hash(code).as_slice())
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(person, kind)| Coded { person, kind }))
}

/// The person's password hash, if they have a password.
pub(crate) async fn password_of(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let secret: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT secret FROM credentials WHERE org_id = $1 AND principal_id = $2 AND kind = 'password'",
    )
    .bind(org_id)
    .bind(person)
    .fetch_optional(conn)
    .await?;
    Ok(secret.and_then(|bytes| String::from_utf8(bytes).ok()))
}

async fn organization(api: &AuthApi, org_id: Uuid) -> Result<TenantTx, HttpError> {
    api.store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))
}

fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

fn database(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::Database(error))
}
