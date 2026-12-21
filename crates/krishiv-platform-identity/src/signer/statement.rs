// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The two mints of a statement's catalog access (C-6, `design/platform-c6-act-as-statement.md`).
//!
//! **The assertion** ([`Signer::statement_assertion`]) is what `platformd` sends the engine with every Connect call of
//! a statement: a JWT of `typ` [`ASSERTION_TYPE`] whose `iss` is the compute-internal listener's root URL, whose `aud`
//! names the one member ([`member_audience`]), whose `sub` and `groups` are the statement's owner and the constant
//! statement group, `act.sub` the name on `platformd`'s program certificate, `scope` `statement:<id>` ([`scope`]) and
//! `jti` the statement id; `iat` is the row's submit time, `exp` [`ASSERTION_LIFE`] after it. It has no `kind`.
//!
//! **The statement token** ([`Signer::statement_token`]) is what the listener's token route answers for a checked
//! assertion: an internal token of kind [`KIND_STATEMENT`] naming the member, the statement and its owner, for
//! [`STATEMENT_TOKEN_LIFE`]. Only the Iceberg act-as check takes it.
//!
//! Both share the `platform` key with every internal token. They are kept apart by `typ`, `iss`, `aud` and `kind`:
//! the internal verifier ([`crate::verifier::PlatformKeys::verify_at`]) refuses an `at+jwt` and any issuer but
//! `platform`; the assertion's ([`crate::verifier::PlatformKeys::verify_assertion_at`]) refuses a `JWT`, the
//! `platform` issuer, any audience that names no member, and a `kind`.
//!
//! *Reading mine:* the note leaves the member's audience open; it is `krishiv:member:<id>`, which no other audience
//! the platform signs has the form of.

use std::time::{Duration, SystemTime};

use krishiv_platform_api::internal::InternalClaims;
use serde::Serialize;
use uuid::Uuid;

use super::{Signer, build_err, internal_claims, unix_secs};
use crate::authority::AuthorityError;

/// The assertion's header `typ` (RFC 9068's), which no internal token has.
pub const ASSERTION_TYPE: &str = "at+jwt";
/// How long an assertion lives after its statement's submit time; a statement is stopped before (23 h).
pub const ASSERTION_LIFE: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a statement token lives.
pub const STATEMENT_TOKEN_LIFE: Duration = Duration::from_secs(15 * 60);
/// The `kind` of a statement token.
pub const KIND_STATEMENT: &str = "statement";

const MEMBER_AUDIENCE_PREFIX: &str = "krishiv:member:";
const SCOPE_PREFIX: &str = "statement:";

/// The audience that names member `member`, so no other member takes its assertions.
#[must_use]
pub fn member_audience(member: Uuid) -> String {
    format!("{MEMBER_AUDIENCE_PREFIX}{member}")
}

/// The member an audience names, when it has the form of [`member_audience`].
#[must_use]
pub fn audience_member(audience: &str) -> Option<Uuid> {
    exact_uuid(audience.strip_prefix(MEMBER_AUDIENCE_PREFIX)?)
}

/// The `scope` of statement `statement`'s assertion. The engine keys its exchanged tokens by `scope`, so each
/// statement gets its own.
#[must_use]
pub fn scope(statement: Uuid) -> String {
    format!("{SCOPE_PREFIX}{statement}")
}

/// The statement a `scope` names, when it has the form of [`scope`].
#[must_use]
pub fn scope_statement(scope: &str) -> Option<Uuid> {
    exact_uuid(scope.strip_prefix(SCOPE_PREFIX)?)
}

/// A UUID in its hyphenated lower-case form and no other, so one statement has one `scope` and one audience.
fn exact_uuid(text: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(text).ok()?;
    (id.hyphenated().to_string() == text).then_some(id)
}

/// What a statement assertion is made from: the statement's row and where it is sent.
#[derive(Debug, Clone, Copy)]
pub struct StatementAssertion<'a> {
    /// The compute-internal listener's root URL: the engine fetches the key set and exchanges there.
    pub issuer: &'a str,
    /// The member the statement runs on.
    pub member_id: Uuid,
    /// The statement's owner.
    pub principal_id: Uuid,
    /// The groups the owner is named with: those of the statement's session mode.
    pub groups: &'a [&'a str],
    /// The name on `platformd`'s program certificate.
    pub actor: &'a str,
    /// The statement.
    pub statement_id: Uuid,
    /// The row's creation time, its `iat`: every call of the statement sends the same assertion.
    pub submitted: SystemTime,
}

/// What a checked assertion says ([`crate::verifier::PlatformKeys::verify_assertion_at`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssertedStatement {
    /// The member its audience names.
    pub member_id: Uuid,
    /// Its `sub`: the statement's owner.
    pub principal_id: Uuid,
    /// The statement its `scope` and `jti` name.
    pub statement_id: Uuid,
}

#[derive(Serialize)]
struct Actor<'a> {
    sub: &'a str,
}

#[derive(Serialize)]
struct AssertionClaims<'a> {
    iss: &'a str,
    aud: String,
    sub: String,
    groups: &'a [&'a str],
    act: Actor<'a>,
    scope: String,
    jti: String,
    iat: u64,
    exp: u64,
}

impl Signer {
    /// The assertion of `assertion`'s statement (see the module doc).
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn statement_assertion(
        &self,
        assertion: &StatementAssertion<'_>,
    ) -> Result<String, AuthorityError> {
        let iat = unix_secs(assertion.submitted);
        let claims = AssertionClaims {
            iss: assertion.issuer,
            aud: member_audience(assertion.member_id),
            sub: assertion.principal_id.to_string(),
            groups: assertion.groups,
            act: Actor {
                sub: assertion.actor,
            },
            scope: scope(assertion.statement_id),
            jti: assertion.statement_id.to_string(),
            iat,
            exp: iat + ASSERTION_LIFE.as_secs(),
        };
        self.sign_typed(
            ASSERTION_TYPE,
            &serde_json::to_value(&claims).map_err(build_err)?,
        )
    }

    /// The statement token of statement `statement`, owned by `principal`, on member `member` of a compute of
    /// workspace `workspace` in organisation `org`, issued at `now` for [`STATEMENT_TOKEN_LIFE`]. Its `sub` is the
    /// member, as a member token's is.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn statement_token(
        &self,
        org: Uuid,
        workspace: Uuid,
        member: Uuid,
        statement: Uuid,
        principal: Uuid,
        now: SystemTime,
    ) -> Result<String, AuthorityError> {
        let claims = InternalClaims {
            member_id: Some(member),
            statement_id: Some(statement),
            principal_id: Some(principal),
            ..internal_claims(
                KIND_STATEMENT,
                org,
                workspace,
                member,
                now,
                STATEMENT_TOKEN_LIFE,
            )
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
    }
}
