// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The error object: one shape on every listener of `platformd`, `{"error": {"code", "class", "sqlstate",
//! "message", "hint", "details", "chain", "support_id"}}`.
//!
//! [`ApiError`] is what a handler returns; the API crate adds the request's [`SupportId`] and the HTTP status and
//! writes the [`ErrorEnvelope`]. `code` is the only field a program branches on.

use crate::log::Cause;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::IdError;
use crate::support::SupportId;

macro_rules! codes {
    ($( $(#[$meta:meta])* $variant:ident => $text:literal, $status:literal; )*) => {
        /// The error codes. Open to clients: a client treats a code it does not know by the HTTP status. A new
        /// code is an addition, never a rename.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
        #[serde(rename_all = "snake_case")]
        #[non_exhaustive]
        pub enum ErrorCode {
            $( $(#[$meta])* $variant, )*
        }

        impl ErrorCode {
            /// Every code, in the order of TA4.6's list.
            pub const ALL: &[ErrorCode] = &[$( ErrorCode::$variant ),*];

            /// The code as written on the wire (`invalid_request`).
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $( ErrorCode::$variant => $text, )* }
            }

            /// The HTTP status a code answers with by default. `conflict` answers `412` instead for a stale
            /// `If-Match` ([`ApiError::stale_version`]).
            #[must_use]
            pub const fn default_status(self) -> u16 {
                match self { $( ErrorCode::$variant => $status, )* }
            }

            /// The code written `text`, if it is on the list. A Rust reader of an error reads `code` this way
            /// (`None` for a code added later), as the generated clients read it as text: the derived
            /// `Deserialize` is closed, refusing a code this build does not know, and is for the server's own
            /// round trips and tests.
            #[must_use]
            pub fn from_wire(text: &str) -> Option<Self> {
                match text { $( $text => Some(ErrorCode::$variant), )* _ => None }
            }
        }
    };
}

codes! {
    /// The request is malformed: a bad field, an unknown field, a wrong id prefix, a page token used with
    /// other filters.
    InvalidRequest => "invalid_request", 400;
    /// No credential, or one that is not valid.
    Unauthenticated => "unauthenticated", 401;
    /// The caller may see the object but not do this to it (`chain` says why).
    PermissionDenied => "permission_denied", 403;
    /// A quota would be exceeded (PL5; `details` names the quota).
    QuotaExceeded => "quota_exceeded", 403;
    /// The object does not exist, or the caller may not see it: the same body for both.
    NotFound => "not_found", 404;
    /// The request conflicts with the object's state: a name taken, a request with the same idempotency key still
    /// running (`409`), or a stale `If-Match` (`412`).
    Conflict => "conflict", 409;
    /// The idempotency key was used before with another request (PL11).
    IdempotencyMismatch => "idempotency_mismatch", 422;
    /// Too many requests (PL5; `Retry-After` says when to retry).
    RateLimited => "rate_limited", 429;
    /// The object is in a state that does not allow this yet.
    NotReady => "not_ready", 409;
    /// A dependency is down; retry later.
    Unavailable => "unavailable", 503;
    /// Our fault. `support_id` finds it.
    Internal => "internal", 500;
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One problem with one request field, for `invalid_request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FieldProblem {
    /// The field, as a path into the request (`spec.size`, or a query parameter's name).
    pub field: String,
    /// What is wrong with it, one English phrase.
    pub problem: String,
}

/// The `details` of an error: field problems for `invalid_request`; for `quota_exceeded` and `rate_limited`, the
/// facts PL5 lists (their fields are fixed by the limits row, not here); for a `conflict` or a `422`, what it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum ErrorDetails {
    /// For `invalid_request`.
    Fields(Vec<FieldProblem>),
    /// For `quota_exceeded`, `rate_limited`, `conflict`, `permission_denied` and a `422 invalid_request`.
    Facts(serde_json::Map<String, serde_json::Value>),
}

/// An error as a handler returns it: everything of the wire shape except the request's support id. Boxed, so a
/// `Result<_, ApiError>` stays one pointer wide.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{}: {}", .0.code, .0.message)]
pub struct ApiError(Box<Parts>);

/// The fields of an [`ApiError`].
#[derive(Debug, Clone, PartialEq)]
struct Parts {
    status: u16,
    code: ErrorCode,
    class: Option<String>,
    sqlstate: Option<String>,
    message: String,
    hint: Option<String>,
    details: Option<ErrorDetails>,
    chain: Option<serde_json::Value>,
    /// `Retry-After`, in seconds: a header of the answer, not a part of its body.
    retry_after: Option<u32>,
    /// What went wrong inside, for the log line the support id finds: never written to the answer.
    cause: Option<Cause>,
    /// Set on a `404` that hides an object which is there: never written to the answer.
    hidden: Mark,
}

/// [`Parts::hidden`]. It takes no part in a comparison: two errors that answer the same are equal.
#[derive(Debug, Clone, Default)]
struct Mark(Option<Hidden>);

impl PartialEq for Mark {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// What a `404` hides ([`ApiError::hidden`]): the caller was refused, and is told that nothing is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hidden {
    /// The object, when the request's path does not name it.
    pub object: Option<HiddenObject>,
}

/// An object that a request named in its body ([`ApiError::hidden_object`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenObject {
    /// Its kind, as an audit record names it.
    pub kind: &'static str,
    /// Its id, as the API writes it; `None` for one the call gave a name of ([`ApiError::unseen_name`]).
    pub id: Option<String>,
    /// The privilege the caller lacks on it.
    pub privilege: &'static str,
}

/// The fixed message of `not_found`, the same whether the object is missing or hidden.
const NOT_FOUND_MESSAGE: &str = "This does not exist, or you cannot see it.";

impl ApiError {
    /// An error with `code`, its default status, and `message` (one English sentence for a person: never a stack,
    /// a file path of ours, another principal's SQL or a name the caller may not see).
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self(Box::new(Parts {
            status: code.default_status(),
            code,
            class: None,
            sqlstate: None,
            message: message.into(),
            hint: None,
            details: None,
            chain: None,
            retry_after: None,
            cause: None,
            hidden: Mark::default(),
        }))
    }

    /// `400 invalid_request` with the problem of each field.
    #[must_use]
    pub fn invalid_fields(message: impl Into<String>, problems: Vec<FieldProblem>) -> Self {
        let mut error = Self::new(ErrorCode::InvalidRequest, message);
        if !problems.is_empty() {
            error.0.details = Some(ErrorDetails::Fields(problems));
        }
        error
    }

    /// `404 not_found` with the one body used for a missing object and for one the caller may not see
    /// (hidden means absent, X8).
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(ErrorCode::NotFound, NOT_FOUND_MESSAGE)
    }

    /// [`ApiError::not_found`] for an object that is there and that the access rules hide from the caller. The answer
    /// is the same; the mark is for the audit record of the refusal ([`ApiError::hides`]), which an object that is not
    /// there does not get.
    #[must_use]
    pub fn hidden() -> Self {
        let mut error = Self::not_found();
        error.0.hidden = Mark(Some(Hidden::default()));
        error
    }

    /// [`ApiError::hidden`] for an object that the request's body names.
    #[must_use]
    pub fn hidden_object(object: HiddenObject) -> Self {
        let mut error = Self::not_found();
        error.0.hidden = Mark(Some(Hidden {
            object: Some(object),
        }));
        error
    }

    /// [`ApiError::not_found`] for a name that names nothing the caller may see: one answer and one record of the
    /// refusal, whether an object has the name or none has. A handler that looks an object up by its name gives this
    /// in both cases. The record holds the kind and the `privilege` the call needed, and no id.
    #[must_use]
    pub fn unseen_name(kind: &'static str, privilege: &'static str) -> Self {
        Self::hidden_object(HiddenObject {
            kind,
            id: None,
            privilege,
        })
    }

    /// `412 conflict`: the `If-Match` version is not the object's current one.
    #[must_use]
    pub fn stale_version() -> Self {
        let mut error = Self::new(
            ErrorCode::Conflict,
            "Someone changed this after you opened it.",
        );
        error.0.status = 412;
        error.0.hint = Some("Reload to see the change, then make yours again.".to_owned());
        error
    }

    /// `410 not_found`: the object existed and is gone for good, so a retry never finds it (a statement's result
    /// past its life; a route past its sunset, `api.md` section 4). `message` says what is gone.
    #[must_use]
    pub fn gone(message: impl Into<String>) -> Self {
        let mut error = Self::new(ErrorCode::NotFound, message);
        error.0.status = 410;
        error
    }

    /// `422 invalid_request`: the request is well formed but what it asks for cannot be answered (a result row
    /// larger than the route reads). `message` says why.
    #[must_use]
    pub fn unprocessable(message: impl Into<String>) -> Self {
        let mut error = Self::new(ErrorCode::InvalidRequest, message);
        error.0.status = 422;
        error
    }

    /// `405 invalid_request`: the path exists but not with this method (an action is `POST` only).
    #[must_use]
    pub fn method_not_allowed() -> Self {
        let mut error = Self::new(
            ErrorCode::InvalidRequest,
            "This method is not allowed on this path.",
        );
        error.0.status = 405;
        error
    }

    /// `413 invalid_request`: the body is over the route's limit (1 MB unless the route says otherwise).
    #[must_use]
    pub fn payload_too_large() -> Self {
        let mut error = Self::new(
            ErrorCode::InvalidRequest,
            "The request body is larger than this operation accepts.",
        );
        error.0.status = 413;
        error
    }

    /// `403 permission_denied` with the access checker's chain, the only error that carries one.
    #[must_use]
    pub fn permission_denied(message: impl Into<String>, chain: serde_json::Value) -> Self {
        let mut error = Self::new(ErrorCode::PermissionDenied, message);
        error.0.chain = Some(chain);
        error
    }

    /// `quota_exceeded` or `rate_limited` with PL5's facts, or a `conflict` with what it names (the admins of
    /// `admins_would_lose_access`), a `permission_denied` with its `reason`, for a caller that acts on it, and the
    /// object an access request can name, or a `422` with what cannot be answered; any other error keeps no details.
    #[must_use]
    pub fn with_facts(mut self, facts: serde_json::Map<String, serde_json::Value>) -> Self {
        if self.0.status == 422
            || matches!(
                self.0.code,
                ErrorCode::QuotaExceeded
                    | ErrorCode::RateLimited
                    | ErrorCode::Conflict
                    | ErrorCode::PermissionDenied
            )
        {
            self.0.details = Some(ErrorDetails::Facts(facts));
        }
        self
    }

    /// Sets the Krishiv or Spark error class and its SQLSTATE: always for an engine's error, and for a platform
    /// error with a `KRISHIV_*` class.
    #[must_use]
    pub fn with_class(mut self, class: impl Into<String>, sqlstate: Option<String>) -> Self {
        self.0.class = Some(class.into());
        self.0.sqlstate = sqlstate;
        self
    }

    /// Sets what to do next.
    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.0.hint = Some(hint.into());
        self
    }

    /// Sets `Retry-After`, in seconds.
    #[must_use]
    pub fn with_retry_after(mut self, seconds: u32) -> Self {
        self.0.retry_after = Some(seconds);
        self
    }

    /// `Retry-After` in seconds, if [`ApiError::with_retry_after`] set it.
    #[must_use]
    pub fn retry_after(&self) -> Option<u32> {
        self.0.retry_after
    }

    /// The HTTP status to answer with.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.0.status
    }

    /// The code.
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        self.0.code
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// The error class ([`ApiError::with_class`]), if it has one.
    #[must_use]
    pub fn class(&self) -> Option<&str> {
        self.0.class.as_deref()
    }

    /// The access checker's chain ([`ApiError::permission_denied`]), if it has one.
    #[must_use]
    pub fn chain(&self) -> Option<&serde_json::Value> {
        self.0.chain.as_ref()
    }

    /// Keeps what went wrong inside for the server's log, beside the support id. It is never part of the answer
    /// ([`ApiError::into_envelope`] drops it), so it may name tables and constraints that [`ApiError::new`]'s
    /// message may not. A [`Cause`] holds no value so long as its callers keep [`Cause::plain`]'s rule: the
    /// character check there proves only a text's form, not that it is an id.
    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<Cause>) -> Self {
        self.0.cause = Some(cause.into());
        self
    }

    /// What went wrong inside, if [`ApiError::with_cause`] kept it.
    #[must_use]
    pub fn cause(&self) -> Option<&Cause> {
        self.0.cause.as_ref()
    }

    /// What this `404` hides, if it is one of [`ApiError::hidden`]. Never part of the answer.
    #[must_use]
    pub fn hides(&self) -> Option<&Hidden> {
        self.0.hidden.0.as_ref()
    }

    /// The error an answer with `status` and `envelope` carried, for a caller inside the install that passes it on.
    /// What the wire leaves out (the cause, what a `404` hides) is gone, and so is the support id.
    #[must_use]
    pub fn from_envelope(status: u16, envelope: ErrorEnvelope) -> Self {
        let body = envelope.error;
        Self(Box::new(Parts {
            status,
            code: body.code,
            class: body.class,
            sqlstate: body.sqlstate,
            message: body.message,
            hint: body.hint,
            details: body.details,
            chain: body.chain,
            cause: None,
            hidden: Mark::default(),
            retry_after: None,
        }))
    }

    /// The wire form, with the request's support id.
    #[must_use]
    pub fn into_envelope(self, support_id: SupportId) -> ErrorEnvelope {
        let parts = *self.0;
        ErrorEnvelope {
            error: ErrorBody {
                code: parts.code,
                class: parts.class,
                sqlstate: parts.sqlstate,
                message: parts.message,
                hint: parts.hint,
                details: parts.details,
                chain: parts.chain,
                support_id,
            },
        }
    }
}

impl From<IdError> for ApiError {
    /// A wrong or malformed id is `400 invalid_request`.
    fn from(error: IdError) -> Self {
        Self::new(
            ErrorCode::InvalidRequest,
            format!("{}.", capitalise(&error.to_string())),
        )
    }
}

/// The first letter in upper case, so a phrase reads as a sentence.
fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The body of an error answer, `{"error": {...}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ErrorEnvelope {
    /// The error.
    pub error: ErrorBody,
}

/// The error object on the wire. Absent fields are left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ErrorBody {
    /// The code a program branches on.
    pub code: ErrorCode,
    /// The Krishiv or Spark error class, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub class: Option<String>,
    /// The class's SQLSTATE, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sqlstate: Option<String>,
    /// One English sentence for a person; never parsed.
    pub message: String,
    /// What to do next, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub hint: Option<String>,
    /// Field problems, or quota and rate facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub details: Option<ErrorDetails>,
    /// The access checker's chain, for `permission_denied` only (its shape is the identity spec's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub chain: Option<serde_json::Value>,
    /// The request's support id, also in the `X-Request-Id` header.
    pub support_id: SupportId,
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::*;
    use crate::id::{PlatformId, RunId, WorkspaceId};

    fn support() -> SupportId {
        SupportId::from_bytes([0x11; 16]).unwrap_or_else(|_| unreachable!("non-zero bytes"))
    }

    #[test]
    fn an_error_read_back_from_its_envelope_is_the_same() {
        let error = ApiError::new(ErrorCode::Conflict, "The compute is stopped.")
            .with_class("KRISHIV_X", Some("KV001".to_owned()))
            .with_hint("Start it.");
        let back = ApiError::from_envelope(error.status(), error.clone().into_envelope(support()));
        assert_eq!(back, error);
    }

    #[test]
    fn a_hidden_object_answers_as_one_that_is_not_there() {
        let named = ApiError::hidden_object(HiddenObject {
            kind: "compute",
            id: Some("cmp_x".to_owned()),
            privilege: "RUN",
        });
        let unseen = ApiError::unseen_name("compute", "RUN");
        assert_eq!(
            unseen.hides().and_then(|h| h.object.as_ref()),
            Some(&HiddenObject {
                kind: "compute",
                id: None,
                privilege: "RUN",
            })
        );
        assert!(ApiError::not_found().hides().is_none());
        for error in [ApiError::hidden(), named, unseen] {
            assert!(error.hides().is_some());
            assert_eq!(error.status(), ApiError::not_found().status());
            assert_eq!(error, ApiError::not_found());
            assert_eq!(
                error.into_envelope(support()),
                ApiError::not_found().into_envelope(support())
            );
        }
    }

    #[test]
    fn code_list_is_ta4_6() {
        let wire: Vec<(&str, u16)> = ErrorCode::ALL
            .iter()
            .map(|c| (c.as_str(), c.default_status()))
            .collect();
        assert_eq!(
            wire,
            [
                ("invalid_request", 400),
                ("unauthenticated", 401),
                ("permission_denied", 403),
                ("quota_exceeded", 403),
                ("not_found", 404),
                ("conflict", 409),
                ("idempotency_mismatch", 422),
                ("rate_limited", 429),
                ("not_ready", 409),
                ("unavailable", 503),
                ("internal", 500),
            ]
        );
        let unique: HashSet<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(unique.len(), ErrorCode::ALL.len());
        for code in ErrorCode::ALL {
            assert_eq!(ErrorCode::from_wire(code.as_str()), Some(*code));
            assert_eq!(serde_json::to_value(code).ok(), Some(json!(code.as_str())));
        }
        assert_eq!(ErrorCode::from_wire("unknown_action"), None);
    }

    #[test]
    fn method_and_size_refusals_are_invalid_request() {
        for (error, status) in [
            (ApiError::method_not_allowed(), 405),
            (ApiError::payload_too_large(), 413),
        ] {
            assert_eq!(error.code(), ErrorCode::InvalidRequest);
            assert_eq!(error.status(), status);
        }
    }

    #[test]
    fn wrong_prefix_is_invalid_request() {
        let error: ApiError = RunId::from_uuid(uuid::Uuid::nil())
            .to_string()
            .parse::<WorkspaceId>()
            .map_or_else(ApiError::from, |_| {
                ApiError::new(ErrorCode::Internal, "parsed")
            });
        assert_eq!(error.code(), ErrorCode::InvalidRequest);
        assert_eq!(error.status(), 400);
        assert_eq!(error.message(), "Expected a workspace id (prefix `ws_`).");
    }

    #[test]
    fn minimal_body_leaves_absent_fields_out() {
        let body = serde_json::to_value(ApiError::not_found().into_envelope(support())).ok();
        assert_eq!(
            body,
            Some(json!({"error": {
                "code": "not_found",
                "message": "This does not exist, or you cannot see it.",
                "support_id": "11111111111111111111111111111111",
            }}))
        );
    }

    #[test]
    fn full_body_round_trips() {
        let problems = vec![FieldProblem {
            field: "name".into(),
            problem: "is longer than 63 characters".into(),
        }];
        let error = ApiError::invalid_fields(
            "A field of the request is not accepted; `details` says which.",
            problems,
        )
        .with_class("KRISHIV_NAME_INVALID", Some("42602".into()))
        .with_hint("Use at most 63 characters.");
        let envelope = error.into_envelope(support());
        let text = serde_json::to_string(&envelope).unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<ErrorEnvelope>(&text).ok(),
            Some(envelope)
        );
        assert!(
            text.contains(
                r#""details":[{"field":"name","problem":"is longer than 63 characters"}]"#
            ),
            "{text}"
        );
    }

    #[test]
    fn stale_version_is_412_conflict() {
        let error = ApiError::stale_version();
        assert_eq!((error.code(), error.status()), (ErrorCode::Conflict, 412));
        assert_eq!(ApiError::new(ErrorCode::Conflict, "Taken.").status(), 409);
    }

    #[test]
    fn chain_and_facts_only_where_the_rules_allow() {
        let denied =
            ApiError::permission_denied("You may not run this job.", json!([{"grant": "none"}]));
        assert!(denied.into_envelope(support()).error.chain.is_some());
        let mut facts = serde_json::Map::new();
        facts.insert("quota".into(), json!("computes"));
        let quota =
            ApiError::new(ErrorCode::QuotaExceeded, "Too many computes.").with_facts(facts.clone());
        assert_eq!(
            quota.into_envelope(support()).error.details,
            Some(ErrorDetails::Facts(facts.clone()))
        );
        let refused = ApiError::new(ErrorCode::PermissionDenied, "You do not have the access.")
            .with_facts(facts.clone());
        assert_eq!(
            refused.into_envelope(support()).error.details,
            Some(ErrorDetails::Facts(facts.clone()))
        );
        let refused = ApiError::unprocessable("The files make no graph.").with_facts(facts.clone());
        assert_eq!(
            refused.into_envelope(support()).error.details,
            Some(ErrorDetails::Facts(facts.clone()))
        );
        let other = ApiError::new(ErrorCode::Internal, "Something failed.").with_facts(facts);
        assert_eq!(other.into_envelope(support()).error.details, None);
    }

    #[test]
    fn the_cause_stays_out_of_the_answer() {
        let error = ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
            .with_cause("database: relation idempotency_keys violates policy");
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("database: relation idempotency_keys violates policy")
        );
        let wire = serde_json::to_string(&error.into_envelope(support())).unwrap_or_default();
        assert!(!wire.contains("idempotency_keys"), "{wire}");
        assert!(wire.contains("This did not finish. Try again. If it keeps happening, send the support id to your admin."), "{wire}");
    }
}
