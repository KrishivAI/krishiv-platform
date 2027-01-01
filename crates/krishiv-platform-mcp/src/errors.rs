// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The platform MCP's error classes and how a refusal reaches the model: a tool result with `isError: true`
//! whose text is the error object with `krishiv_error_class` and `support_id` (unknown tools, unknown or
//! foreign sessions and failed sign-ins are JSON-RPC errors).

use std::time::Duration;

use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, SupportId};
use serde_json::Value;

use crate::secret::{SECRET_NAME_PLACEHOLDER, SecretKind};

/// A tool argument looks like a secret (platform policy, outside the vocabulary).
pub const SECRET_IN_ARGUMENT: &str = "KRISHIV_MCP_SECRET_IN_ARGUMENT";
/// `run_query` in phase 1 on a compute still starting when `max_seconds` ends.
pub const COMPUTE_STARTING: &str = "KRISHIV_MCP_COMPUTE_STARTING";
/// A compute tool with no compute set.
pub const NO_COMPUTE: &str = "KRISHIV_MCP_NO_COMPUTE";
/// The internal statement route's `404` for a `jti` with no live `mcp_token_ids` row (revoked inside the
/// verifier's cache window): the platform's own class, never shown to the agent. The route's client turns it
/// into the role's `401` with `WWW-Authenticate`, so the agent signs in again (not a tool result). Hidden
/// means absent holds: the code stays `404`.
pub const TOKEN_NOT_LIVE: &str = "KRISHIV_MCP_TOKEN_NOT_LIVE";
/// `run_query` in phase 1 on a compute whose engine cannot open a read-only session (no ON-E1, or no program
/// certificate to reach it): refused before any statement is sent, never run writable.
pub const READ_ONLY_UNAVAILABLE: &str = "KRISHIV_MCP_READ_ONLY_UNAVAILABLE";
/// A statement the read-only session refuses (ON-E1).
pub const STATEMENT_NOT_ALLOWED: &str = "KRISHIV_MCP_STATEMENT_NOT_ALLOWED";
/// A tool the workspace's `mcp_data_tools` setting does not serve.
pub const TOOL_DISABLED: &str = "KRISHIV_MCP_TOOL_DISABLED";
/// A vocabulary version or major address not served.
pub const VOCABULARY_VERSION_UNSUPPORTED: &str = "KRISHIV_MCP_VOCABULARY_VERSION_UNSUPPORTED";
/// The activity spool of the workspace is full or cannot be written: its calls are refused until it drains.
pub const RECORDS_BACKLOG: &str = "KRISHIV_MCP_RECORDS_BACKLOG";
/// An argument that is not what the tool's schema says (the engine's class for the same case).
pub const INVALID_PARAMETER_VALUE: &str = "INVALID_PARAMETER_VALUE";

/// A fresh support id for an answer made here (the request's trace id arrives with the telemetry crate).
#[must_use]
pub fn new_support_id() -> SupportId {
    loop {
        // A v4 uuid has its version bits set, so the first try is never all zero.
        if let Ok(id) = SupportId::from_bytes(uuid::Uuid::new_v4().into_bytes()) {
            return id;
        }
    }
}

/// The refusal of an argument that looks like a secret: names the argument, never its value.
#[must_use]
pub fn secret_in_argument(argument: &str, kind: SecretKind, form: Option<&str>) -> ApiError {
    let what = match kind {
        SecretKind::UrlPassword => "a URL with a password",
        SecretKind::ConnectionString => "a connection string with a credential",
        SecretKind::ProviderKey => "a provider key or token",
        SecretKind::Jwt => "a signed token",
        SecretKind::PemPrivateKey => "a private key",
    };
    let subject = if argument == SECRET_NAME_PLACEHOLDER {
        "An argument name".to_owned()
    } else {
        format!("The argument `{argument}`")
    };
    let place = form.map_or_else(
        || "the console's connection form".to_owned(),
        |url| format!("the console's connection form ({url})"),
    );
    let error = ApiError::invalid_fields(
        format!(
            "{subject} looks like {what}. Agents never handle secrets: type it in {place}, \
             then use the connection by its name. An honest query this refuses runs from the console's SQL editor."
        ),
        vec![FieldProblem {
            field: argument.to_owned(),
            problem: "looks like a secret; not run and not logged".to_owned(),
        }],
    )
    .with_class(SECRET_IN_ARGUMENT, None);
    //  wants the form's link in `details`; `details` of `invalid_request` are the field list, so the link is
    // the `hint` (what to do next) as well as in the message.
    match form {
        Some(url) => error.with_hint(format!("Open {url} and add the connection there.")),
        None => error,
    }
}

/// [`READ_ONLY_UNAVAILABLE`] for `compute_id`. The class table puts the compute's id in `details`, but the frame
/// gives `details` to `invalid_request`, `quota_exceeded` and `rate_limited` only, so the id is in the message, as
/// [`secret_in_argument`] carries its link outside `details`.
#[must_use]
pub fn read_only_unavailable(compute_id: &str) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        format!(
            "The compute `{compute_id}` cannot open a read-only engine session on this server yet, so \
             `run_query` runs no statement on it."
        ),
    )
    .with_class(READ_ONLY_UNAVAILABLE, None)
}

/// [`COMPUTE_STARTING`]: the compute did not answer within the statement's time. Nothing ran; the start goes on.
#[must_use]
pub fn compute_starting() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The compute is still starting. The statement did not run; try it again in about a minute.",
    )
    .with_class(COMPUTE_STARTING, None)
}

/// [`STATEMENT_NOT_ALLOWED`] with the engine's `reason`: the read-only session refused the statement before it ran.
#[must_use]
pub fn statement_not_allowed(reason: &str) -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        format!("`run_query` runs read-only statements only: {reason}"),
    )
    .with_class(STATEMENT_NOT_ALLOWED, None)
}

/// [`RECORDS_BACKLOG`]: a call that could not be recorded is not answered.
#[must_use]
pub fn records_backlog() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "This workspace's agent activity records are waiting to be written, so no tool call is answered. \
         Try again shortly.",
    )
    .with_class(RECORDS_BACKLOG, None)
}

/// `KRISHIV_AGENT_LIMIT_EXCEEDED` for `tool_calls_per_minute`: the principal has made `limit` calls in the last minute,
/// and the next one counts after `wait`.
#[must_use]
pub fn too_many_calls(limit: u64, wait: Duration) -> ApiError {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let mut facts = serde_json::Map::new();
    facts.insert("limit".to_owned(), "tool_calls_per_minute".into());
    facts.insert("value".to_owned(), limit.into());
    facts.insert("retry_after_seconds".to_owned(), seconds.into());
    ApiError::new(
        ErrorCode::RateLimited,
        format!(
            "You have made {limit} tool calls in this workspace in the last minute, which is the limit. This call did \
             not run. A workspace admin can raise the limit."
        ),
    )
    .with_facts(facts)
    .with_class("KRISHIV_AGENT_LIMIT_EXCEEDED", None)
    .with_hint(format!("Call again in {seconds} seconds."))
}

/// [`TOOL_DISABLED`]: names the tool and the setting's value.
#[must_use]
pub fn tool_disabled(tool: &str, setting: &str) -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        format!(
            "This workspace's `mcp_data_tools` setting is `{setting}`, which does not serve `{tool}`. \
             A workspace admin can change the setting."
        ),
    )
    .with_class(TOOL_DISABLED, None)
}

/// An argument error, worded as the engine words it.
#[must_use]
pub fn invalid_argument(message: String) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message).with_class(INVALID_PARAMETER_VALUE, None)
}

/// Whether the statement route's refusal says the token is dead ([`TOKEN_NOT_LIVE`] with the code `not_found`, so
/// that an engine error passed through with that class is not the role's 401). The class is read from the wire
/// form: [`ApiError`] shows its code and message only.
pub(crate) fn is_token_not_live(error: &ApiError) -> bool {
    if error.code() != ErrorCode::NotFound {
        return false;
    }
    let envelope = error.clone().into_envelope(new_support_id());
    envelope.error.class.as_deref() == Some(TOKEN_NOT_LIVE)
}

/// The `tools/call` result of a refusal: `isError: true`, one text block holding the error object.
#[must_use]
pub fn tool_error(error: ApiError) -> Value {
    tool_error_as(error, new_support_id())
}

/// [`tool_error`] under the request's own support id.
pub(crate) fn tool_error_as(error: ApiError, support_id: SupportId) -> Value {
    let envelope = error.into_envelope(support_id);
    let mut body = serde_json::to_value(&envelope.error).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut body
        && let Some(class) = map.remove("class")
    {
        map.insert("krishiv_error_class".to_owned(), class);
    }
    serde_json::json!({
        "content": [{"type": "text", "text": body.to_string()}],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nit 1 of the Fable review of af97e63: only `platformd`'s own `not_found` is a dead token.
    #[test]
    fn a_dead_token_needs_the_class_and_the_code() {
        let dead = ApiError::not_found().with_class(TOKEN_NOT_LIVE, None);
        assert!(is_token_not_live(&dead));
        let other_code =
            ApiError::new(ErrorCode::PermissionDenied, "refused").with_class(TOKEN_NOT_LIVE, None);
        assert!(!is_token_not_live(&other_code));
        assert!(!is_token_not_live(&ApiError::not_found()));
    }

    /// Nit d of the Fable review of 40da5ea: a secret in an argument's name is not quoted as if it were one.
    #[test]
    fn a_secret_name_reads_as_an_argument_name() {
        let named = secret_in_argument("dsn", SecretKind::ConnectionString, None);
        assert!(
            named.message().starts_with("The argument `dsn` looks like"),
            "{}",
            named.message()
        );
        let hidden = secret_in_argument(SECRET_NAME_PLACEHOLDER, SecretKind::ProviderKey, None);
        assert!(
            hidden
                .message()
                .starts_with("An argument name looks like a provider key"),
            "{}",
            hidden.message()
        );
    }
}
