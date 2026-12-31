// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the identity routes share: the credentials the route table names and the shapes more than one area
//! answers with.
//!
//! **The credentials.** The access checker reads `Credential::Needs { verb, resource_kind }` (`api.md` section 2).
//! The identity routes use five: the caller's own principal (`use principal`, every `/api/v1/me/` route), the
//! organization (`use organization` to read it; `manage organization`, the organization admin role, for every
//! other `/api/v1/org/` route, section 4 rule 2), and the workspace (`use workspace` for a member, `manage
//! workspace` for its admin role).
//!
//! **An answer that carries a secret is never stored**. The frame's `Idempotency::commit` keeps a `POST`'s answer
//! body in `idempotency_keys.answer` for 24 hours and replays it; for a route whose answer holds a
//! [`krishiv_platform_types::Secret`] (a token, a one-use code, a one-time-code seed or recovery codes) that would
//! keep a working credential in clear, against ("hash stored, shown once"). Each such route is listed in
//! [`ANSWER_NOT_STORED`]: the frame commits the key with no answer, and a repeat of the key answers `409 conflict`
//! (the first call's token or code stays in force; the caller lists and ends it, or asks again with a new key).
//! The frame's switch for this is a route-entry field owed by CORE-F's API part (#10b); until it lands this list
//! is the rule, and `platformd`'s `tests/openapi.rs` fails when an authenticated `POST` whose answer reaches
//! `format: password` is not in it, or when an entry here answers no secret.
//!
//! **A `Public` entry is never keyed**. A `Public` route has no
//! `Idempotency-Key` in its document, yet some answer a secret (`/auth/token`'s `access_token`, the device sign-in
//! codes) and some read a credential the request carries (`sign-out` reads the session). The frame keys a `POST` by
//! whether the request carries a `Caller`; so the authentication layer never puts a `Caller` on a `Public` entry's
//! request (or the middleware skips a `Public` entry), or a client that still holds a token and sends a key to
//! `/auth/token` gets the new token stored for 24 hours. That switch is owed with the one above (#10b).
//! [`PUBLIC_SECRET_ANSWERS`] lists the `Public` `POST`s whose answer carries a secret, and `tests/openapi.rs` fails
//! in both directions against it.
//!
//! **A request that carries a secret is never hashed**. The frame's `request_hash` is a plain SHA-256 of the
//! method, path and body, kept in `idempotency_keys.request_hash` for 24 hours: a fast, unsalted hash. For a
//! request body that holds a password (`password:change`) that row would sit beside the argon2 hash as a guessing
//! oracle at SHA-256 speed. Each authenticated `POST` whose request reaches `format: password` is listed in
//! [`REQUEST_NOT_HASHED`]: the frame never keys it (the key is ignored, the call runs as if none was sent). The
//! switch is owed with the two above (#10b); until it lands the console sends no `Idempotency-Key` on these routes,
//! and `tests/openapi.rs` fails in both directions against the list.
//!
//! **A credential is made or removed only from a console session**. The `SELF` routes also answer a bearer token,
//! and a token that could mint a token would widen itself: a `write` token limited to one workspace would make
//! one with no limit and the organization's longest life, which outlives the first one's deletion. So `POST
//! /me/tokens` and `DELETE /me/credentials/{id}` take the [`Presented`] credential and refuse a token (`403
//! session_required`); `password:change` and the passkey and one-time-code enrolments already take the request's
//! session. `POST /me/device-requests/{user_code}:approve` mints a CLI token, so it is refused to a token too:
//! its library function, when it lands, takes [`Presented`] and gets a test like `a_token_makes_no_token`. Routes
//! that only take power away or read (`DELETE /me/tokens/{id}`, the session deletes, `sessions:revoke-all`, a
//! device request's `GET` and `:deny`) answer a token too. `POST /me/credentials/{id}:rename` neither makes nor
//! removes one but is refused to a token as well: a leaked token must not relabel the person's passkeys to hide
//! one it did not make.

use krishiv_platform_api::Credential;
pub use krishiv_platform_types::{PrincipalKind, PrincipalRef};
use serde::{Deserialize, Serialize};

/// The `operationId`s of the authenticated `POST` routes whose answer carries a secret and is therefore never stored
/// for a replay (see the module documentation).
pub const ANSWER_NOT_STORED: &[&str] = &[
    "add_passkey_finish",
    "add_person",
    "add_totp_begin",
    "add_totp_finish",
    "create_agent_credential",
    "create_compute_report_token",
    "create_compute_token",
    "create_my_token",
    "create_service_token",
    "create_statement_token",
    "create_ticket",
    "decide_client_consent",
    "regenerate_my_recovery_codes",
    "reinvite_person",
    "reset_person_credentials",
    "reset_person_second_step",
];

/// The `operationId`s of the authenticated `POST` routes whose request body carries a secret (a password, a
/// catalog secret's value, or a one-time code: six digits are guessed from their SHA-256 at once): the frame never
/// keys them, so no fast hash of the body is stored (see the module documentation).
pub const REQUEST_NOT_HASHED: &[&str] = &[
    "add_totp_finish",
    "change_my_password",
    "create_secret",
    "rotate_connection",
    "rotate_secret",
];

/// The `operationId`s of the `Public` `POST` routes whose answer carries a secret: the frame never keys them, as no
/// `Public` entry is keyed (see the module documentation).
pub const PUBLIC_SECRET_ANSWERS: &[&str] =
    &["issue_cli_token", "issue_mcp_token", "start_device_sign_in"];

/// What the request presented, as the authentication layer found it: the routes that make or remove a credential
/// refuse a token (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    /// A console session (`krishiv_session`).
    Session(krishiv_platform_types::SessionId),
    /// A bearer token (personal, service or CLI).
    Token(krishiv_platform_types::TokenId),
}

/// No credential: the sign-in routes, the key set, `/auth/methods`.
pub(crate) const PUBLIC: Credential = Credential::Public;
/// The caller's own principal: any signed-in caller (`/api/v1/me/`).
pub(crate) const SELF: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "principal",
};
/// Any principal of the organization: `GET /api/v1/org`.
pub(crate) const ORG_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "organization",
};
/// The organization admin role (`org_role_bindings`): every other `/api/v1/org/` route.
pub(crate) const ORG_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "organization",
};
/// An organization admin or a holder of `MANAGE` on the team the path names (`{team}`, an `org_grants` row).
pub(crate) const TEAM_MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "team",
};
/// An organization admin or a holder of `MANAGE` on the service principal the path names
/// (`{service_principal}`, an `org_grants` row).
pub(crate) const SERVICE_PRINCIPAL_MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "service_principal",
};
/// A member of the workspace.
pub(crate) const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
/// The workspace's admin role (X1).
pub(crate) const WS_ADMIN: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "workspace",
};

/// SQL: the text of the organization's setting `$key` (organization `$1`), `NULL` when it is not set. One reader for
/// every site: `org_settings.value` holds the JSON text the settings `PUT` writes (`"passkey_only"` with its quotes,
/// `30`), and `#>> '{}'` answers a JSON string's text and a number's digits.
macro_rules! org_setting_text {
    ($key:literal) => {
        concat!(
            "(SELECT value::jsonb #>> '{}' FROM org_settings WHERE org_id = $1 AND key = '",
            $key,
            "')"
        )
    };
}
pub(crate) use org_setting_text;

/// A setting of the organization or of a workspace (`org_settings`, `workspace_settings`). The keys are a closed
/// list in code; a key not on it is `404`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Setting {
    /// The key (`sign_in.methods`).
    pub key: String,
    /// Its value; each key states its own shape.
    pub value: serde_json::Value,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When it was last set (RFC 3339).
    #[schema(format = DateTime)]
    pub set_at: String,
}

/// The body of a setting's `PUT`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingValue {
    /// The new value.
    pub value: serde_json::Value,
}

/// The kinds of token (`api_tokens.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    /// A person's own token.
    Personal,
    /// A service principal's token.
    Service,
    /// The CLI's token, from the device or the browser flow.
    Cli,
    /// A service principal's short-lived token, made by the token-exchange grant from a trust rule.
    Exchange,
}

impl TokenKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [Self::Personal, Self::Service, Self::Cli, Self::Exchange];

    /// Whether a token of this kind acts as a service principal rather than a person.
    #[must_use]
    pub const fn is_service(self) -> bool {
        match self {
            Self::Service | Self::Exchange => true,
            Self::Personal | Self::Cli => false,
        }
    }
}

/// What a token may do: a cap on its holder's grants, never wider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    /// `GET`s and statements in a read-only session.
    #[default]
    Read,
    /// `read`, and starting job runs.
    Run,
    /// All the holder may.
    Write,
}

/// A token as a list shows it: never its secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Token {
    /// Its id.
    pub id: krishiv_platform_types::TokenId,
    /// Its name, the holder's.
    pub name: String,
    /// Its kind.
    pub kind: TokenKind,
    /// The first characters of the secret, so a person can tell tokens apart.
    pub prefix: String,
    /// What it may do.
    pub scope: TokenScope,
    /// The workspaces it is limited to; empty for every workspace the holder may use.
    pub workspaces: Vec<krishiv_platform_types::WorkspaceId>,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it ends (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub expires_at: Option<String>,
    /// When it was last used (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub last_used_at: Option<String>,
    /// The `User-Agent` of its last use, at most 200 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, max_length = 200)]
    pub last_used_client: Option<String>,
}

/// The body that makes a token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewToken {
    /// Its name.
    pub name: String,
    /// What it may do; `read` when absent.
    #[serde(default)]
    pub scope: TokenScope,
    /// When it ends (RFC 3339), at most the organization's `token.max_days` on; that longest lifetime when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub expires_at: Option<String>,
    /// The workspaces it is limited to; empty or absent for every workspace the holder may use (stored as null, never as an
    /// empty array).
    #[serde(default)]
    pub workspaces: Vec<krishiv_platform_types::WorkspaceId>,
}

/// A token just made: the secret is in this answer once, and never again.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreatedToken {
    /// The token.
    pub token: Token,
    /// The secret, shown once.
    pub secret: krishiv_platform_types::Secret,
}

#[cfg(test)]
mod tests {
    use super::{NewToken, TokenScope};

    /// A token made without a scope reads only (section 3: `read` is the default), and a scope is never widened by
    /// an unknown name.
    #[test]
    fn a_new_token_reads_unless_it_asks_more() -> Result<(), serde_json::Error> {
        let token: NewToken = serde_json::from_str(r#"{"name": "airflow"}"#)?;
        assert_eq!(token.scope, TokenScope::Read);
        let token: NewToken = serde_json::from_str(r#"{"name": "airflow", "scope": "run"}"#)?;
        assert_eq!(token.scope, TokenScope::Run);
        assert!(serde_json::from_str::<NewToken>(r#"{"name": "x", "scope": "admin"}"#).is_err());
        Ok(())
    }
}
