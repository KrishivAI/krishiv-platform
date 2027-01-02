// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's own (section 6a rules 1a and 2 and the device-request row): the caller and their preferences,
//! tokens, sessions, notices, credentials and enrolling a second step, and the device page's requests.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Method, RouteEntry, VersionField};
use serde::{Deserialize, Serialize};

use crate::auth::{CLIENT_QUERY, PasskeyChallenge};
use crate::common::{CreatedToken, NewToken, SELF, Token};

/// The console's theme (`principals.theme`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// The browser's.
    #[default]
    System,
    /// Light.
    Light,
    /// Dark.
    Dark,
}

/// The caller, as `GET /api/v1/me` answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Me {
    /// The caller's principal id (`usr_…` for a person, `sp_…` for a service principal).
    pub id: String,
    /// The name.
    pub name: String,
    /// The address; a person's only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub email: Option<String>,
    /// The console's theme.
    pub theme: Theme,
    /// The caller's time zone, an IANA name (`principals.time_zone`); absent: the browser's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, example = "Asia/Kolkata")]
    pub time_zone: Option<String>,
    /// Whether the caller is an organization admin;
    /// a caller who is not sees only their own profile and tokens in the organization area.
    pub organization_admin: bool,
    /// The organization's longest token lifetime in days (setting `token.max_days`), so the token form offers no
    /// longer one.
    #[schema(minimum = 1, maximum = 365)]
    pub max_token_lifetime_days: u16,
    /// Raised by every change; the `ETag`.
    pub version: i64,
}

/// `PATCH /api/v1/me` (a JSON merge patch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MePatch {
    /// The console's theme; `null` is `400` (`system` follows the browser).
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    pub theme: Option<Theme>,
    /// A person's new name (1 to 255 characters, trimmed); a service principal's is `403 name_admin_only` (an admin
    /// renames it); `null` is `400`. The address is the organization admin's to change, never the person's.
    #[serde(
        default,
        deserialize_with = "not_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(schema_with = crate::field_schema::me_name)]
    pub name: Option<String>,
    /// The time zone: an IANA name, or `null` to follow the browser again; an unknown name is `400 time_zone`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(schema_with = crate::field_schema::me_time_zone)]
    pub time_zone: Option<Option<String>>,
}

/// A merge patch's field that may not be `null` (a merge patch's `null` removes a member, and these have none to
/// remove): absent is `None`, `null` a refusal.
fn not_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// A merge patch's field that may be `null`: absent is `None`, `null` is `Some(None)`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `GET /api/v1/me` (an `enrol` route too, section 6a rule 2).
pub static ME: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.enrol()
.doc(Doc {
    operation_id: "get_me",
    summary: "The caller: name, theme, whether an organization admin, the longest token lifetime.",
    request: None,
    answers: &[Answer::json(200, "The caller.", schema::<Me>)],
});

/// `PATCH /api/v1/me`.
pub static ME_UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/me",
    SELF,
    Audit::Action("me.update"),
)
.phase(1)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_me",
    summary: "Changes the caller's own name, theme or time zone.",
    request: Some(schema::<MePatch>),
    answers: &[Answer::json(200, "The caller.", schema::<Me>)],
});

/// A session as the security page lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Session {
    /// Its id.
    pub id: krishiv_platform_types::SessionId,
    /// Whether it is the session of this request.
    pub current: bool,
    /// The client, from its `User-Agent`.
    pub client: String,
    /// The address it was opened from.
    pub address: String,
    /// When it opened (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it was last used (RFC 3339).
    #[schema(format = DateTime)]
    pub last_seen_at: String,
    /// When it ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// A notice: a change that concerns the caller (`api.md` section 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Notice {
    /// Its id.
    pub id: krishiv_platform_types::NoticeId,
    /// What it reports: `share.received`, `credential.enrolled`, `access_request.received`,
    /// `access_request.approved` or `access_request.declined`. A later version adds kinds; a client shows one it
    /// does not know in a general form.
    pub kind: String,
    /// The workspace of what it reports; absent for the caller's own account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub workspace: Option<krishiv_platform_types::WorkspaceId>,
    /// The kind of thing it is about (`table`, `credential`, `access_request`).
    pub subject_kind: String,
    /// Its id, as its own routes take it. The thing can be gone, or no longer the caller's to see.
    pub subject_id: String,
    /// When the change was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When the caller dismissed it (RFC 3339); absent: not yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub dismissed_at: Option<String>,
}

/// The kinds of credential (`credentials.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// The password.
    Password,
    /// A passkey.
    Passkey,
    /// A one-time code app.
    Totp,
    /// The ten recovery codes, as one credential.
    Recovery,
}

/// A credential as the security page lists it: never its secret or its key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Credential {
    /// Its id.
    pub id: krishiv_platform_types::CredentialId,
    /// Its kind.
    pub kind: CredentialKind,
    /// The person's name for it (a passkey's device).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// For `recovery`: the codes not used yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub remaining: Option<u32>,
    /// When it was added (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When it was last used (RFC 3339). A password's is the last time it was verified, whether the second step
    /// that followed finished or not; a passkey's, its last sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub last_used_at: Option<String>,
}

/// The caller's credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Credentials {
    /// Every credential, passwords first.
    pub items: Vec<Credential>,
}

/// A one-time code app being enrolled: the secret is shown once.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TotpEnrolment {
    /// Names this enrolment in its `:finish`.
    pub challenge_id: String,
    /// The shared secret, base 32.
    pub secret: krishiv_platform_types::Secret,
    /// The `otpauth://` address for a QR code.
    pub uri: krishiv_platform_types::Secret,
}

/// `…/totp:finish`: one code from the app.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TotpConfirm {
    /// The enrolment's id from its `:begin`.
    pub challenge_id: String,
    /// Six digits.
    pub code: krishiv_platform_types::Secret,
}

/// A second step enrolled. A restricted session becomes full (a new cookie); the first enrolment also answers the
/// ten recovery codes, once.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Enrolled {
    /// The new credential.
    pub credential: Credential,
    /// The recovery codes, shown once; empty after the first enrolment.
    pub recovery_codes: Vec<krishiv_platform_types::Secret>,
}

/// A device's request, as the device page shows it before the person approves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeviceRequest {
    /// The client's name.
    pub client_name: String,
    /// The address the request came from.
    pub address: String,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub requested_at: String,
    /// When the code ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// What the consent page shows before the person answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClientConsent {
    /// The client's name, as it states it: nobody verified it.
    pub client_name: String,
    /// The address the answer goes to.
    pub redirect_uri: String,
    /// The workspace the client would use as the person.
    pub workspace_id: krishiv_platform_types::WorkspaceId,
    /// Its name.
    pub workspace_name: String,
}

/// The person's answer on the consent page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientDecision {
    /// The request, as the page's address holds it.
    pub request: crate::auth::ClientRequest,
    /// Whether the client may use the workspace as the person.
    pub allow: bool,
}

/// Where the browser goes after the answer.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClientDecided {
    /// The client's address with the one-use code, or with `error=access_denied`.
    pub redirect_to: krishiv_platform_types::Secret,
}

/// `GET /api/v1/me/tokens`.
pub static TOKENS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/tokens",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_my_tokens",
    summary: "The caller's personal and CLI tokens, oldest first.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Token>)],
});

/// `POST /api/v1/me/tokens`.
pub static TOKEN_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/tokens",
    SELF,
    Audit::Action("token.create"),
)
.phase(1)
.doc(Doc {
    operation_id: "create_my_token",
    summary: "Makes a personal token; its secret is in this answer only. A console session only: a token is `403 session_required`.",
    request: Some(schema::<NewToken>),
    answers: &[Answer::json(201, "The token.", schema::<CreatedToken>)],
});

/// `DELETE /api/v1/me/tokens/current`: the CLI's sign-out, which has no token id to name.
pub static TOKEN_DELETE_CURRENT: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/tokens/current",
    SELF,
    Audit::Action("token.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "delete_my_current_token",
    summary: "Ends the token the request presents; a console session is refused `400` (`KRISHIV_NOT_A_TOKEN`).",
    request: None,
    answers: &[Answer::empty(204, "Ended.")],
});

/// `DELETE /api/v1/me/tokens/{token}`.
pub static TOKEN_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/tokens/{token}",
    SELF,
    Audit::Action("token.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "delete_my_token",
    summary: "Ends one of the caller's tokens.",
    request: None,
    answers: &[Answer::empty(204, "Ended.")],
});

/// `GET /api/v1/me/sessions`.
pub static SESSIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/sessions",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_my_sessions",
    summary: "The caller's sessions, oldest first.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Session>)],
});

/// `DELETE /api/v1/me/sessions/{session}`.
pub static SESSION_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/sessions/{session}",
    SELF,
    Audit::Action("session.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "delete_my_session",
    summary: "Ends one of the caller's sessions.",
    request: None,
    answers: &[Answer::empty(204, "Ended.")],
});

/// `GET /api/v1/me/notices`.
pub static NOTICES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/notices",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["created_at", "id"])
.doc(Doc {
    operation_id: "list_my_notices",
    summary: "The caller's notices, newest first. One is kept 90 days, or 30 days after it is dismissed.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<Notice>)],
});

/// `POST /api/v1/me/notices/{notice}:dismiss`.
pub static NOTICE_DISMISS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/notices/{notice}:dismiss",
    SELF,
    Audit::Action("notice.dismiss"),
)
.phase(1)
.doc(Doc {
    operation_id: "dismiss_my_notice",
    summary: "Marks one of the caller's notices dismissed; a repeat changes nothing.",
    request: None,
    answers: &[Answer::empty(204, "Dismissed.")],
});

/// `POST /api/v1/me/sessions:revoke-all`.
pub static SESSIONS_REVOKE_ALL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/sessions:revoke-all",
    SELF,
    Audit::Action("session.revoke_all"),
)
.phase(1)
.doc(Doc {
    operation_id: "revoke_my_sessions",
    summary: "Signs the caller out everywhere: every session and CLI token, this one too.",
    request: None,
    answers: &[Answer::empty(204, "Signed out everywhere.")],
});

/// `GET /api/v1/me/credentials`.
pub static CREDENTIALS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/credentials",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "list_my_credentials",
    summary: "The caller's password, passkeys, one-time code and recovery codes; no secret.",
    request: None,
    answers: &[Answer::json(200, "The credentials.", schema::<Credentials>)],
});

/// `POST /api/v1/me/credentials/recovery:regenerate`: the new recovery codes, shown once.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RecoveryCodes {
    /// The ten new codes; every earlier code no longer works.
    pub recovery_codes: Vec<krishiv_platform_types::Secret>,
}

/// `POST /api/v1/me/credentials/recovery:regenerate` (ux-1's finding R3).
pub static RECOVERY_REGENERATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/recovery:regenerate",
    SELF,
    Audit::Action("credential.update"),
)
.phase(1)
.doc(Doc {
    operation_id: "regenerate_my_recovery_codes",
    summary: "Makes ten new recovery codes and ends the old ones; the codes are shown once. A console session \
              only: a token is `403 session_required`. Without a passkey or one-time code it is \
              `409 no_second_step`.",
    request: None,
    answers: &[Answer::json(200, "The new codes.", schema::<RecoveryCodes>)],
});

/// `POST /api/v1/me/credentials/password:change`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    /// The password now.
    pub current: krishiv_platform_types::Secret,
    /// The new password, under the same rules as the setup link's.
    pub new: krishiv_platform_types::Secret,
}

/// `POST /api/v1/me/credentials/password:change`: rate-limited as `/auth/password`; ends the caller's other
/// sessions and CLI tokens, keeps this one.
pub static PASSWORD_CHANGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/password:change",
    SELF,
    Audit::Action("credential.update"),
)
.phase(1)
.secret_request()
.doc(Doc {
    operation_id: "change_my_password",
    summary: "Changes the caller's password and ends their other sessions; a wrong `current` is \
              `400 wrong_password`, `passkey_only` and `oidc_only` are `403 password_sign_in_off`.",
    request: Some(schema::<PasswordChange>),
    answers: &[Answer::empty(204, "Changed.")],
});

/// `DELETE /api/v1/me/credentials/{credential}`.
pub static CREDENTIAL_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/credentials/{credential}",
    SELF,
    Audit::Action("credential.delete"),
)
.phase(1)
.doc(Doc {
    operation_id: "delete_my_credential",
    summary: "Deletes a credential; the last second step the organization's setting needs is `409 last_second_step`. A console session only: a token is `403 session_required`.",
    request: None,
    answers: &[Answer::empty(204, "Deleted.")],
});

/// `POST /api/v1/me/credentials/{credential}:rename`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialRename {
    /// The new name: trimmed, NFC, 1 to 255 characters, no control character (setup's rule; else `400 name`).
    pub name: String,
}

/// `POST /api/v1/me/credentials/{credential}:rename`: names a passkey or the one-time code app. An action, not a
/// `PATCH`: a credential has no `version` (api.md section 1 item 5).
pub static CREDENTIAL_RENAME: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/{credential}:rename",
    SELF,
    Audit::Action("credential.update"),
)
.phase(1)
.doc(Doc {
    operation_id: "rename_my_credential",
    summary: "Names a passkey or the one-time code app; another kind is `400 not_renamable`, a bad name \
              `400 name`. A console session only: a token is `403 session_required`.",
    request: Some(schema::<CredentialRename>),
    answers: &[Answer::json(200, "Renamed.", schema::<Credential>)],
});

/// `POST /api/v1/me/credentials/passkey:finish`: the authenticator's answer and, optionally, the passkey's name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPasskey {
    /// The ceremony's id from its `:begin`.
    pub challenge_id: String,
    /// The `PublicKeyCredential`, as WebAuthn's JSON form.
    #[schema(schema_with = crate::webauthn_schema::attestation)]
    pub credential: serde_json::Value,
    /// The person's name for it, such as the device (setup's name rule; else `400 name`). Absent: none, and the
    /// security page shows the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}

/// `POST /api/v1/me/credentials/passkey:begin` (an `enrol` route).
pub static PASSKEY_ADD_BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/passkey:begin",
    SELF,
    Audit::Action("credential.passkey_begin"),
)
.phase(1)
.enrol()
.doc(Doc {
    operation_id: "add_passkey_begin",
    summary: "Starts registering a passkey; a restricted session may call it.",
    request: None,
    answers: &[Answer::json(
        200,
        "The authenticator's options.",
        schema::<PasskeyChallenge>,
    )],
});

/// `POST /api/v1/me/credentials/passkey:finish` (an `enrol` route).
pub static PASSKEY_ADD_FINISH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/passkey:finish",
    SELF,
    Audit::Action("credential.enrol"),
)
.phase(1)
.enrol()
.doc(Doc {
    operation_id: "add_passkey_finish",
    summary: "Registers the passkey; a restricted session becomes full.",
    request: Some(schema::<NewPasskey>),
    answers: &[Answer::json(201, "Enrolled.", schema::<Enrolled>)],
});

/// `POST /api/v1/me/credentials/totp:begin` (an `enrol` route).
pub static TOTP_ADD_BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/totp:begin",
    SELF,
    Audit::Action("credential.totp_begin"),
)
.phase(1)
.enrol()
.doc(Doc {
    operation_id: "add_totp_begin",
    summary: "Starts enrolling a one-time code app: its secret, shown once.",
    request: None,
    answers: &[Answer::json(200, "The secret.", schema::<TotpEnrolment>)],
});

/// `POST /api/v1/me/credentials/totp:finish` (an `enrol` route).
pub static TOTP_ADD_FINISH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/credentials/totp:finish",
    SELF,
    Audit::Action("credential.enrol"),
)
.phase(1)
.enrol()
.secret_request()
.doc(Doc {
    operation_id: "add_totp_finish",
    summary: "Confirms the app with one code; a restricted session becomes full.",
    request: Some(schema::<TotpConfirm>),
    answers: &[Answer::json(201, "Enrolled.", schema::<Enrolled>)],
});

/// `GET /api/v1/me/device-requests/{user_code}`.
pub static DEVICE_REQUEST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/device-requests/{user_code}",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_device_request",
    summary: "A device's request by the code the person typed; lookups are limited per principal and address.",
    request: None,
    answers: &[Answer::json(
        200,
        "The request.",
        schema::<DeviceRequest>,
    )],
});

/// `POST /api/v1/me/device-requests/{user_code}:approve`.
pub static DEVICE_APPROVE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/device-requests/{user_code}:approve",
    SELF,
    Audit::Action("token.device_approve"),
)
.phase(1)
.doc(Doc {
    operation_id: "approve_device_request",
    summary: "Approves the request: the waiting CLI gets its token at its next poll. A console session only: a token is `403 session_required`.",
    request: None,
    answers: &[Answer::empty(204, "Approved.")],
});

/// `POST /api/v1/me/device-requests/{user_code}:deny`.
pub static DEVICE_DENY: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/device-requests/{user_code}:deny",
    SELF,
    Audit::Action("token.device_deny"),
)
.phase(1)
.doc(Doc {
    operation_id: "deny_device_request",
    summary: "Denies the request: the waiting CLI's poll ends.",
    request: None,
    answers: &[Answer::empty(204, "Denied.")],
});

/// `GET /api/v1/me/client-consent`.
pub static CLIENT_CONSENT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/client-consent",
    SELF,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_client_consent",
    summary: "What an MCP client asks for: its request is the query, as `/auth/authorize` takes it. A workspace the caller is no member of is `404`.",
    request: None,
    answers: &[Answer::json(
        200,
        "The request.",
        schema::<ClientConsent>,
    )],
})
.query(CLIENT_QUERY);

/// `POST /api/v1/me/client-consent`.
pub static CLIENT_DECIDE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/client-consent",
    SELF,
    Audit::Action("client.consent"),
)
.phase(1)
.doc(Doc {
    operation_id: "decide_client_consent",
    summary: "Allows or denies the MCP client. A console session only: a token is `403 session_required`.",
    request: Some(schema::<ClientDecision>),
    answers: &[Answer::json(
        200,
        "Where the browser goes.",
        schema::<ClientDecided>,
    )],
});

/// The caller's own entries.
pub(crate) fn entries() -> [&'static RouteEntry; 25] {
    [
        &ME,
        &ME_UPDATE,
        &TOKENS,
        &TOKEN_CREATE,
        &TOKEN_DELETE_CURRENT,
        &TOKEN_DELETE,
        &SESSIONS,
        &SESSION_DELETE,
        &SESSIONS_REVOKE_ALL,
        &NOTICES,
        &NOTICE_DISMISS,
        &CREDENTIALS,
        &PASSWORD_CHANGE,
        &RECOVERY_REGENERATE,
        &CREDENTIAL_DELETE,
        &CREDENTIAL_RENAME,
        &PASSKEY_ADD_BEGIN,
        &PASSKEY_ADD_FINISH,
        &TOTP_ADD_BEGIN,
        &TOTP_ADD_FINISH,
        &DEVICE_REQUEST,
        &DEVICE_APPROVE,
        &DEVICE_DENY,
        &CLIENT_CONSENT,
        &CLIENT_DECIDE,
    ]
}

#[cfg(test)]
mod tests {
    use super::{MePatch, Theme};

    #[test]
    fn a_patch_tells_an_absent_time_zone_from_a_null_one() -> Result<(), Box<dyn std::error::Error>>
    {
        let absent: MePatch = serde_json::from_str(r#"{"theme":"dark"}"#)?;
        assert_eq!(absent.time_zone, None);
        assert_eq!(absent.theme, Some(Theme::Dark));
        let cleared: MePatch = serde_json::from_str(r#"{"time_zone":null}"#)?;
        assert_eq!(cleared.time_zone, Some(None));
        let set: MePatch = serde_json::from_str(r#"{"time_zone":"Asia/Kolkata","name":"Asha"}"#)?;
        assert_eq!(set.time_zone, Some(Some("Asia/Kolkata".to_owned())));
        assert_eq!(set.name.as_deref(), Some("Asha"));
        assert_eq!(serde_json::to_string(&absent)?, r#"{"theme":"dark"}"#);
        Ok(())
    }

    #[test]
    fn a_patch_refuses_a_null_theme_or_name() {
        assert!(serde_json::from_str::<MePatch>(r#"{"theme":null}"#).is_err());
        assert!(serde_json::from_str::<MePatch>(r#"{"name":null}"#).is_err());
        assert!(serde_json::from_str::<MePatch>(r#"{"colour":"red"}"#).is_err());
    }
}
