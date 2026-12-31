// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The part of a sign-in through a provider that is the same for every sign-in method: what follows once the method
//! has proven who the person is (`Identity`), and what a refusal writes and answers. A method (OpenID Connect:
//! [`crate::oidc_callback`]; an added one: [`crate::method_sign_in`]) checks its provider's answer; it names no person
//! and opens no session.
//!
//! **The bind (section 2 rule 3), in one transaction with the session and the record.** A subject already bound signs
//! its person in when that person is `active`. An unknown subject binds to the one `pending` person whose `email_key`
//! is the identity's email, who has no subject yet, when the provider says the address is verified, or does not say
//! and owns its email domains (an explicit `false` binds nobody); the bind writes `(issuer, subject)`,
//! makes the person `active` and voids their unused invitation code (the person is in; a later `:accept` would act on
//! an active person). Anything else binds nobody and creates nothing. The pending row is locked and read again under
//! the lock, so two subjects with one address bind one person once: the second callback waits on the lock, finds the
//! person no longer `pending` and its own subject bound to nobody, and is [`Refusal::NotAdded`] (a second subject binds
//! nothing). The same new subject in two callbacks at once (two browsers) binds once, and the second, finding the
//! person no longer `pending`, reads the subject again and signs the person in as for a subject already bound.
//! [`Refusal::Raced`] is left for one subject arriving with two different pending addresses, whose second insert
//! conflicts on `(org_id, issuer, subject)`.
//!
//! **What the browser gets.** A sign-in is a `full` session (section 6a rule 4: a provider's sign-in is never `enrol`,
//! the provider owns the second step) and `303` to `next`, else `/`. A refusal is `303` to the sign-in page
//! ([`Refusal::location`]), the same for a subject that binds to no person and for a deactivated person (section 6a
//! rule 5 (d)). Every redirect clears the method's cookie.
//!
//! **The records.** A sign-in writes the route's action `allowed` with the person, the method and whether this
//! callback bound them; a refusal writes it `denied` with the [`Refusal`]'s word and no person (section 5.1 rule 3),
//! counted by section 5.4 by its source address: the name tried is not known, so the refusals of one method from
//! one address share one key.

use axum::http::header::{LOCATION, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{AnswerCause, HttpError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{PersonId, PlatformId as _};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::oidc_sign_in::check_next;
use crate::routes::{AuthApi, Caller, action, commit, internal, store_failure};
use crate::session::{self, Origin, Stage};

/// Where a refusal sends the browser when no person binds, or the person is deactivated.
pub const NOT_ADDED: &str = "/login?error=not_added";

/// Where a refusal sends the browser when the provider gave nothing.
pub const UNAVAILABLE: &str = "/login?error=unavailable";

/// Where every other refusal sends the browser.
pub const START_AGAIN: &str = "/login?error=start_again";

/// Why a callback signed nobody in: the audit record's reason word. The browser is told only [`Refusal::location`].
/// The words that name a `code`, a token or a nonce are OpenID Connect's; those that name an answer or a reference are
/// of the added methods ([`crate::method_sign_in`]), whose signed `state` is their cookie.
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
    /// The provider signed nobody in (the person declined, or the provider refused).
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
    /// The answer came by another HTTP method than the sign-in method's.
    OtherVerb,
    /// The sign-in method, or a check that holds for every one, refuses the provider's answer.
    AnswerRefused,
    /// The provider's answer was used before.
    AnswerUsed,
    /// The provider's answer is to another sign-in than this browser's.
    Reference,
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
            Self::OtherVerb => "answer_by_other_verb",
            Self::AnswerRefused => "answer_refused",
            Self::AnswerUsed => "answer_used",
            Self::Reference => "reference_mismatch",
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

/// The person a callback signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signed {
    /// The person.
    pub principal_id: Uuid,
    /// Whether this callback bound the subject (the person was `pending`).
    pub bound: bool,
}

/// Why a callback stopped: a refusal the browser is told of, or a failure of this side.
pub(crate) enum Stop {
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

/// Who a method proved the person to be, as the provider says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    /// The provider's lasting id of the person.
    pub subject: String,
    /// Their address.
    pub email: Option<String>,
    /// Whether the provider verified the address; `None` when it does not say.
    pub email_verified: Option<bool>,
}

/// The provider a person was proven by. All of it is from the provider's row, never from the provider's answer: an
/// issuer taken from an answer would let one provider sign in the people of another.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Prover<'a> {
    /// Its name.
    pub name: &'a str,
    /// The text its subjects are kept under (`oidc_subjects.issuer`). All methods share that column, so the text must
    /// be one no provider of another method can have: OpenID Connect's is the issuer's address, and another method
    /// needs a form that is no `http` or `https` address.
    pub issuer: &'a str,
    /// Whether it owns its email domains.
    pub owns_email_domains: bool,
}

/// One browser's return from a provider: what its record, its count of denials and its answer need.
pub(crate) struct Attempt<'a> {
    pub api: &'a AuthApi,
    pub org_id: Uuid,
    /// The callback's route, whose action the record has.
    pub entry: &'static RouteEntry,
    /// The sign-in method's word.
    pub method: &'static str,
    /// The provider's object kind in the record.
    pub provider_kind: &'static str,
    /// The provider's id as the API writes it.
    pub provider_id: String,
    /// The `Set-Cookie` value that clears the method's cookie.
    pub clear_cookie: String,
    pub from: &'a Caller,
    pub support: Option<&'a str>,
}

impl Attempt<'_> {
    /// Signs the proven person in, or refuses: the bind, the session and the record in one transaction.
    ///
    /// The method has done its own checks before this: the browser is the one that began, the provider's answer is
    /// genuine, meant for this install and not used before, and the provider is enabled. `prover` and
    /// [`Attempt::provider_id`] are of the same provider row. `next` is checked here, whatever the method did.
    pub(crate) async fn finish(
        &self,
        prover: &Prover<'_>,
        identity: &Identity,
        next: Option<&str>,
    ) -> Result<Response, HttpError> {
        let location = match landing(next) {
            Ok(location) => location,
            Err(refusal) => return self.refuse(refusal).await,
        };
        let mut tx = self
            .api
            .store()
            .organization(self.org_id)
            .await
            .map_err(|e| store_failure(&e))?;
        let signed = match bind(
            &mut tx,
            self.org_id,
            prover.issuer,
            prover.owns_email_domains,
            identity,
        )
        .await
        {
            Ok(Ok(signed)) => signed,
            Ok(Err(refusal)) => {
                // The transaction is dropped (rolled back), so a refusal leaves nothing; the refusal's record goes in a
                // transaction of its own.
                drop(tx);
                return self.refuse(refusal).await;
            }
            Err(_) => return Err(internal("the sign-in did not finish")),
        };
        let address = self.from.address.map(|a| a.to_string());
        let origin = Origin {
            client: self.from.user_agent.as_deref(),
            address: address.as_deref(),
        };
        let opened = session::open(
            &mut tx,
            self.org_id,
            signed.principal_id,
            Stage::Full,
            &origin,
        )
        .await
        .map_err(|_| internal("the session did not open"))?;

        let person = PersonId::from_uuid(signed.principal_id).to_string();
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            action(self.entry),
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &person,
            name: None,
            kind: PrincipalKind::Person,
        });
        record.object = Some(Object {
            kind: self.provider_kind,
            id: Some(&self.provider_id),
            name: Some(prover.name),
        });
        let details = [
            ("method", self.method),
            ("state", "signed_in"),
            ("bound", if signed.bound { "true" } else { "false" }),
        ];
        record.details = &details;
        record.client_ip = self.from.address;
        record.user_agent = self.from.user_agent.as_deref();
        record.support_id = self.support;
        write_record(&mut tx, &record)
            .await
            .map_err(|e| store_failure(&e))?;
        commit(tx).await?;

        see_other(
            location,
            &self.clear_cookie,
            Some(&session::set_cookie(&opened.text, opened.stage)),
        )
    }

    /// The answer to a sign-in that stopped before a person was proven.
    pub(crate) async fn stopped(&self, stop: Stop) -> Result<Response, HttpError> {
        match stop {
            Stop::Refused(refusal) => self.refuse(refusal).await,
            Stop::RefusedFor(refusal, cause) => {
                let mut answer = self.refuse(refusal).await?;
                answer.extensions_mut().insert(AnswerCause {
                    code: refusal.reason(),
                    cause,
                });
                Ok(answer)
            }
            Stop::Failed(e) => Err(e),
        }
    }

    /// A refusal: its `denied` record (no person; counted by section 5.4), committed before the `303` to the sign-in
    /// page.
    async fn refuse(&self, refusal: Refusal) -> Result<Response, HttpError> {
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            action(self.entry),
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some(refusal.reason()),
            },
        );
        record.object = Some(Object {
            kind: self.provider_kind,
            id: Some(&self.provider_id),
            name: None,
        });
        let details = [("method", self.method), ("state", "failed")];
        record.details = &details;
        record.client_ip = self.from.address;
        record.user_agent = self.from.user_agent.as_deref();
        record.support_id = self.support;
        let mut tx = self
            .api
            .store()
            .organization(self.org_id)
            .await
            .map_err(|e| store_failure(&e))?;
        let counted = match self.from.address {
            Some(source_address) => count_denial(
                &mut tx,
                &Denial::SignIn {
                    source_address,
                    name_hash: Sha256::digest(self.method.as_bytes()).into(),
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
        commit(tx).await?;
        see_other(refusal.location(), &self.clear_cookie, None)
    }
}

/// Section 2 rule 3 in the caller's organization transaction (the module doc): the person a subject signs in, or
/// why none. `issuer` is [`Prover::issuer`]. A refusal may follow writes ([`Refusal::Raced`] comes after the subject's
/// insert): a caller rolls the transaction back on any refusal.
///
/// # Errors
/// A database refusal.
pub(crate) async fn bind(
    conn: &mut PgConnection,
    org_id: Uuid,
    issuer: &str,
    owns_email_domains: bool,
    identity: &Identity,
) -> Result<Result<Signed, Refusal>, sqlx::Error> {
    if let Some(known) = bound_person(conn, org_id, issuer, &identity.subject).await? {
        return Ok(known);
    }

    // The provider mark stands in for an absent claim only; an explicit `false` never binds (spec section 2
    // rule 3 and its test row F 19).
    let verified = match identity.email_verified {
        Some(verified) => verified,
        None => owns_email_domains,
    };
    let Some(email) = identity.email.as_deref().filter(|_| verified) else {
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
        return Ok(bound_person(conn, org_id, issuer, &identity.subject)
            .await?
            .unwrap_or(Err(Refusal::NotAdded)));
    };
    let inserted = sqlx::query(
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, $2, $3, $4) \
         ON CONFLICT DO NOTHING",
    )
    .bind(org_id)
    .bind(issuer)
    .bind(&identity.subject)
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

/// The person `(issuer, subject)` is bound to, locked: signed in when `active`, else [`Refusal::Deactivated`];
/// `None` when the subject is bound to nobody.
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
    Ok(known.map(|(principal_id, state)| {
        if state == "active" {
            Ok(Signed {
                principal_id,
                bound: false,
            })
        } else {
            Err(Refusal::Deactivated)
        }
    }))
}

/// Where a sign-in lands: `next` when it is a path of this origin ([`check_next`]), `/` when there is none.
fn landing(next: Option<&str>) -> Result<&str, Refusal> {
    let next = next.unwrap_or("/");
    check_next(next).map_err(|_| Refusal::Next)?;
    Ok(next)
}

/// `303` to `location`, clearing the sign-in's cookie, and setting `session` when given.
fn see_other(
    location: &str,
    clear_cookie: &str,
    session: Option<&str>,
) -> Result<Response, HttpError> {
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(
        LOCATION,
        HeaderValue::from_str(location)
            .map_err(|_| internal("the redirect is not a header value"))?,
    );
    headers.append(
        SET_COOKIE,
        HeaderValue::from_str(clear_cookie)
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
            Refusal::OtherVerb,
            Refusal::AnswerRefused,
            Refusal::AnswerUsed,
            Refusal::Reference,
        ] {
            assert_eq!(other.location(), START_AGAIN, "{other:?}");
        }
    }

    #[test]
    fn a_sign_in_lands_on_a_path_of_this_origin_only() {
        assert_eq!(landing(None), Ok("/"));
        assert_eq!(landing(Some("/w/one?tab=2")), Ok("/w/one?tab=2"));
        for other in [
            "",
            "https://other.example",
            "//other.example",
            "/\\other.example",
        ] {
            assert_eq!(landing(Some(other)), Err(Refusal::Next), "{other:?}");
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
            Refusal::OtherVerb,
            Refusal::AnswerRefused,
            Refusal::AnswerUsed,
            Refusal::Reference,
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
