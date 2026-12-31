// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Signing in and out (section 6 rows 1 to 2 and 9, section 6a rule 5 and its table rows `/auth/methods` and
//! `/auth/invitations`). Every route here is public in the route table, each with its own rate limit (section 6
//! table, per address tried and per peer address: [`crate::throttle`], applied by each handler of
//! [`crate::routes`] before it reads the store or a password (the JSON body is parsed first, so a malformed body
//! is `422` and not counted); a route built later takes its own the same way). An unknown name and a wrong
//! password answer the same failed sign-in (section 2 item 5).

use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{Audit, Method, OwnErrors, QueryParam, RouteEntry};
use serde::{Deserialize, Serialize};

use crate::common::PUBLIC;

/// Where a sign-in stands after a call; an open value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    /// A full session; its cookie is set.
    SignedIn,
    /// The password was right; a passkey or a one-time code comes next.
    SecondStep,
    /// A restricted session inside the enrolment window: enrol a second step (section 6a rule 1).
    Enrol,
}

/// The answer of a sign-in step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SignIn {
    /// Where the sign-in stands.
    pub state: SignInState,
    /// Under `second_step`, the steps this person has enrolled, so the page offers only those; empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub second_steps: Vec<SecondStepKind>,
}

/// A second step a person can take at sign-in; an open value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecondStepKind {
    /// A one-time code from an authenticator app (a recovery code is taken in the same field).
    Totp,
    /// A passkey (WebAuthn).
    Passkey,
}

/// Which kind of link `platformd init` printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupLinkKind {
    /// The first start: makes the organization and its first person; `Setup.organization` is required.
    Setup,
    /// A recovery: one more organization admin in the existing organization; `Setup.organization` is refused.
    Recover,
}

/// `GET /api/v1/auth/setup/{code}`: what the setup page shows before the form is sent. An unknown, used or
/// expired code is one `404` (the code is the secret).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SetupLink {
    /// The link's kind.
    pub kind: SetupLinkKind,
    /// The install's public host name, as the console addresses it.
    pub host: String,
    /// The `platformd` version that serves the install.
    pub version: String,
    /// When the link ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// `POST /api/v1/auth/oidc/{provider}:begin` and `POST /api/v1/auth/providers/{provider}:begin`: an optional body (a
/// `POST` with no `Content-Type` and no content means `next` absent).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OidcBegin {
    /// The page to return to after the provider: a path of this origin (one `/`, then neither `/` nor `\`; no
    /// `\`, control character or white space anywhere; at most 2,048 bytes). Carried in the signed `state` and
    /// checked again by the callback, which redirects there, else to `/`. A value that fails the check is `400
    /// invalid_request` with a problem on the field `next`.
    #[serde(default)]
    pub next: Option<String>,
}

/// `POST /api/v1/auth/setup`: the setup link's code makes the first person.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    /// The one-use code of the setup link.
    pub code: krishiv_platform_types::Secret,
    /// The organization's name: required by a setup link, refused by a recover link (which makes no
    /// organization).
    #[serde(default)]
    #[schema(schema_with = crate::field_schema::optional_person_name)]
    pub organization: Option<String>,
    /// The first person's name.
    #[schema(schema_with = crate::field_schema::person_name)]
    pub name: String,
    /// The first person's address.
    #[schema(schema_with = crate::field_schema::email)]
    pub email: String,
    /// The first person's password.
    #[schema(schema_with = crate::field_schema::new_password)]
    pub password: krishiv_platform_types::Secret,
}

/// `POST /api/v1/auth/password`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordSignIn {
    /// The person's address.
    pub email: String,
    /// The password.
    pub password: krishiv_platform_types::Secret,
}

/// A WebAuthn ceremony's first half: the options for the browser's authenticator call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PasskeyChallenge {
    /// Names this ceremony in its `:finish`.
    pub challenge_id: String,
    /// `PublicKeyCredentialRequestOptions` (sign-in) or `PublicKeyCredentialCreationOptions` (registration), as
    /// WebAuthn's JSON form.
    pub options: serde_json::Value,
}

/// A WebAuthn ceremony's second half: what the authenticator answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyResponse {
    /// The ceremony's id from its `:begin`.
    pub challenge_id: String,
    /// The `PublicKeyCredential`, as WebAuthn's JSON form.
    #[schema(schema_with = crate::webauthn_schema::assertion)]
    pub credential: serde_json::Value,
}

/// `POST /api/v1/auth/totp`: the second step by a one-time code, or by one of the recovery codes.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OneTimeCode {
    /// Six digits, or a recovery code (each works once).
    pub code: krishiv_platform_types::Secret,
}

/// Where the browser goes to sign in with a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Redirect {
    /// The provider's authorization address, with `state` and the nonce.
    pub authorization_url: String,
}

/// `POST /api/v1/auth/device`: the CLI asks for a device code (RFC 8628 section 3.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceStart {
    /// The client's name, shown on the device page.
    #[schema(schema_with = crate::field_schema::client_name)]
    pub client_name: String,
}

/// A device code and the code the person types (RFC 8628 section 3.2).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DeviceCode {
    /// The CLI's secret, polled with at `/auth/token`.
    pub device_code: krishiv_platform_types::Secret,
    /// Eight characters from a 20-letter alphabet without vowels.
    pub user_code: krishiv_platform_types::Secret,
    /// The console's device page, at the install's configured console origin.
    pub verification_uri: String,
    /// The device page with the user code filled in (RFC 8628 section 3.3.1); the page still asks the person to
    /// approve. It holds the user code, so it is as secret.
    pub verification_uri_complete: krishiv_platform_types::Secret,
    /// Seconds until both codes end (600).
    pub expires_in: u32,
    /// Seconds between polls.
    pub interval: u32,
}

/// The grants `/auth/token` redeems; an open value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrantType {
    /// The device flow's poll (RFC 8628 section 3.4).
    DeviceCode,
    /// The browser flow's code, with PKCE (RFC 7636).
    AuthorizationCode,
    /// A CI job's own signed token, exchanged for a service principal's token (RFC 8693).
    #[serde(rename = "urn:ietf:params:oauth:grant-type:token-exchange")]
    TokenExchange,
}

/// `POST /api/v1/auth/token`: the CLI redeems a device code or an authorization code, or a pipeline exchanges an
/// outside token for a service principal's token (RFC 8693).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TokenRequest {
    /// Which grant.
    pub grant_type: GrantType,
    /// For `device_code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub device_code: Option<krishiv_platform_types::Secret>,
    /// For `authorization_code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code: Option<krishiv_platform_types::Secret>,
    /// For `authorization_code`: the PKCE verifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code_verifier: Option<krishiv_platform_types::Secret>,
    /// For `authorization_code`: the CLI's loopback address the code was sent to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub redirect_uri: Option<String>,
    /// For the token exchange: the CI job's signed token (a JWT, at most 16 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub subject_token: Option<krishiv_platform_types::Secret>,
    /// For the token exchange: `urn:ietf:params:oauth:token-type:jwt` or `urn:ietf:params:oauth:token-type:id_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub subject_token_type: Option<String>,
    /// For the token exchange: the service principal's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub client_id: Option<String>,
    /// For the token exchange: `<origin>/org/<org id>`, which the subject token's `aud` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub audience: Option<String>,
    /// For the token exchange: `read`, `run` or `write`, no wider than the trust rule's scope (the rule's when
    /// missing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub scope: Option<String>,
    /// Refused: the exchange makes no delegated token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub actor_token: Option<krishiv_platform_types::Secret>,
    /// For the token exchange: only `urn:ietf:params:oauth:token-type:access_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub requested_token_type: Option<String>,
}

/// The CLI's token.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct IssuedToken {
    /// The secret, shown once.
    pub access_token: krishiv_platform_types::Secret,
    /// `Bearer`.
    pub token_type: String,
    /// Seconds until it ends.
    pub expires_in: u64,
    /// For the token exchange: `urn:ietf:params:oauth:token-type:access_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub issued_token_type: Option<String>,
    /// For the token exchange: the token's scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub scope: Option<String>,
}

/// `POST /api/v1/auth/mcp-token` (RFC 6749 sections 4.1.3, 4.4 and 6, RFC 8707). Every field may be missing here, so
/// that a missing one is answered as the RFC says; a field not named here is ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpTokenRequest {
    /// `authorization_code`, `refresh_token` or `client_credentials`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grant_type: Option<String>,
    /// The client's id, as registered. For `client_credentials`: the client id of an agent's credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub client_id: Option<String>,
    /// For `client_credentials`: the secret of the agent's credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub client_secret: Option<krishiv_platform_types::Secret>,
    /// The MCP address of the workspace the token is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub resource: Option<String>,
    /// For `authorization_code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code: Option<krishiv_platform_types::Secret>,
    /// For `authorization_code`: the address the code was sent to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub redirect_uri: Option<String>,
    /// For `authorization_code`: the PKCE verifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code_verifier: Option<krishiv_platform_types::Secret>,
    /// For `refresh_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub refresh_token: Option<krishiv_platform_types::Secret>,
}

/// An MCP client's tokens (RFC 6749 section 5.1).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpToken {
    /// The access token, good at one workspace's MCP address.
    pub access_token: krishiv_platform_types::Secret,
    /// `Bearer`.
    pub token_type: String,
    /// Seconds until the access token ends.
    pub expires_in: u64,
    /// Buys the next pair, once. Absent for `client_credentials`: an agent asks again with its secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub refresh_token: Option<krishiv_platform_types::Secret>,
}

/// Why no token was issued (RFC 6749 section 5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpTokenError {
    /// The code a program branches on: `invalid_request`, `invalid_client`, `invalid_grant`, `invalid_target`,
    /// `unsupported_grant_type`, `temporarily_unavailable` or `server_error`.
    pub error: String,
    /// The reason, for a person.
    pub error_description: String,
}

/// `POST /api/v1/auth/clients`: an MCP client registers itself (RFC 7591 section 2). Client libraries send more than
/// this reads (`scope`, `grant_types`, `logo_uri`); the RFC has a server ignore what it does not use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClientRegistration {
    /// The client's name, shown on the consent page as not verified.
    #[schema(schema_with = crate::field_schema::client_name)]
    pub client_name: String,
    /// Where the client is answered: 1 to 8 `http` addresses on the person's own machine (`127.0.0.1`, `[::1]` or
    /// `localhost`). The port may differ at each sign-in.
    #[schema(min_items = 1, max_items = 8)]
    pub redirect_uris: Vec<String>,
}

/// A registered client (RFC 7591 section 3.2.1). It has no secret: PKCE proves it at each sign-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RegisteredClient {
    /// Its id.
    pub client_id: krishiv_platform_types::McpClientId,
    /// Its name, as it stated it.
    pub client_name: String,
    /// Where it is answered.
    pub redirect_uris: Vec<String>,
    /// `none`.
    pub token_endpoint_auth_method: String,
    /// `authorization_code` and `refresh_token`.
    pub grant_types: Vec<String>,
    /// `code`.
    pub response_types: Vec<String>,
}

/// An MCP client's request to sign a person in (RFC 6749 section 4.1.1, RFC 7636, RFC 8707): the query of
/// `GET /api/v1/auth/authorize`, which the consent page passes on unchanged. A missing field is answered as the
/// RFCs say, and a field not named here is ignored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ClientRequest {
    /// `code`.
    pub response_type: Option<String>,
    /// The client's id.
    pub client_id: Option<String>,
    /// One of the client's registered addresses, with any port.
    pub redirect_uri: Option<String>,
    /// The `S256` challenge.
    pub code_challenge: Option<String>,
    /// `S256`.
    pub code_challenge_method: Option<String>,
    /// The MCP address of one workspace.
    pub resource: Option<String>,
    /// Sent back unchanged; at most 2,048 bytes.
    pub state: Option<String>,
}

/// An OIDC provider as the sign-in page offers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OidcChoice {
    /// The provider's id.
    pub id: krishiv_platform_types::OidcProviderId,
    /// Its name.
    pub name: String,
}

/// A provider of an added sign-in method as the sign-in page offers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderChoice {
    /// The provider's id.
    pub id: krishiv_platform_types::SignInProviderId,
    /// Its name.
    pub name: String,
    /// The sign-in method's name.
    pub method: String,
}

/// The fields a provider's page posts to the callback. Which ones there are is the sign-in method's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(transparent)]
pub struct ProviderAnswer(pub std::collections::BTreeMap<String, String>);

/// What the sign-in page offers (`GET /api/v1/auth/methods`). An unknown host label answers the default set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SignInMethods {
    /// Whether a password is taken.
    pub password: bool,
    /// Whether a passkey alone signs in.
    pub passkey: bool,
    /// Whether an authenticator app can be added: the install can seal its seed.
    pub authenticator_app: bool,
    /// The OpenID Connect providers.
    pub oidc: Vec<OidcChoice>,
    /// The providers of the sign-in methods this build adds; they begin at `/api/v1/auth/providers/{provider}:begin`.
    pub providers: Vec<ProviderChoice>,
    /// Whether the device flow is on.
    pub device: bool,
}

/// What an invitation's code is for (`invitations.kind`): the page words a reset as a reset, never as "you were
/// added".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InvitationPurpose {
    /// A person added by an admin, signing in for the first time.
    #[default]
    Invite,
    /// An admin's `:reset-credentials` of a person who already signed in: their old credentials no longer work.
    Reset,
}

/// An invitation or a reset code, as its page shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Invitation {
    /// Whether the code is an invitation or an admin's reset.
    #[serde(default)]
    pub purpose: InvitationPurpose,
    /// A reset of the second step only: `password` is the person's current password, which stays.
    #[serde(default)]
    pub keeps_password: bool,
    /// The organization's name.
    pub organization: String,
    /// The inviter's name.
    pub inviter: String,
    /// The address, masked (`a***@example.com`).
    pub email: String,
    /// When the code ends (RFC 3339).
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// What `:accept` will take.
    pub methods: SignInMethods,
    /// The workspaces the invitation adds the person to, with the role in each.
    #[serde(default)]
    pub workspaces: Vec<InvitedWorkspace>,
}

/// A workspace an invitation adds the person to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct InvitedWorkspace {
    /// The workspace's name.
    pub name: String,
    /// The role there (`admin`, `member`, `viewer`, or a custom role's name).
    pub role: String,
}

/// `POST /api/v1/auth/invitations/{code}:accept`. Under `password_and_second_step` it sets the password; under
/// `passkey_only` and `oidc_only` the body is `{}`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptInvitation {
    /// The new password, under `password_and_second_step`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub password: Option<krishiv_platform_types::Secret>,
}

/// The answer of `:accept`: a sign-in state, or under `oidc_only` the provider's address (as `:begin`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Accepted {
    /// Where the sign-in stands; absent under `oidc_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub state: Option<SignInState>,
    /// The provider's authorization address, under `oidc_only` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub authorization_url: Option<String>,
}

/// The `platform` key set: a JWKS (RFC 7517 section 5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct KeySet {
    /// The public keys, current and still verifying.
    pub keys: Vec<serde_json::Value>,
}

const SIGNED_IN: &[Answer] = &[Answer::json(
    200,
    "Where the sign-in stands.",
    schema::<SignIn>,
)];

/// `POST /api/v1/auth/setup`.
pub static SETUP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/setup",
    PUBLIC,
    Audit::Action("organization.setup"),
)
.phase(1)
.doc(Doc {
    operation_id: "setup",
    summary: "Redeems the setup link: makes the first person, an organization admin, with a password.",
    request: Some(schema::<Setup>),
    answers: SIGNED_IN,
});

/// `GET /api/v1/auth/setup/{code}`.
pub static SETUP_LINK: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/setup/{code}",
    PUBLIC,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_setup_link",
    summary: "The setup link's kind, host, version and end; an unknown, used or expired code is one `404`.",
    request: None,
    answers: &[Answer::json(200, "The setup link.", schema::<SetupLink>)],
});

/// `POST /api/v1/auth/password`.
pub static PASSWORD: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/password",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_password",
    summary: "Signs in with an address and a password; a second step follows unless the window is open.",
    request: Some(schema::<PasswordSignIn>),
    answers: SIGNED_IN,
});

/// `POST /api/v1/auth/passkey:begin`.
pub static PASSKEY_BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/passkey:begin",
    PUBLIC,
    Audit::Action("session.passkey_begin"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_passkey_begin",
    summary: "Starts a passkey sign-in, or the passkey second step.",
    request: None,
    answers: &[Answer::json(
        200,
        "The authenticator's options.",
        schema::<PasskeyChallenge>,
    )],
});

/// `POST /api/v1/auth/passkey:finish`.
pub static PASSKEY_FINISH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/passkey:finish",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_passkey_finish",
    summary: "Finishes a passkey sign-in; answers `signed_in`.",
    request: Some(schema::<PasskeyResponse>),
    answers: SIGNED_IN,
});

/// `POST /api/v1/auth/totp`.
pub static TOTP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/totp",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_totp",
    summary: "The second step by a one-time code or a recovery code; answers `signed_in`.",
    request: Some(schema::<OneTimeCode>),
    answers: SIGNED_IN,
});

/// `POST /api/v1/auth/oidc/{provider}:begin`.
pub static OIDC_BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/oidc/{provider}:begin",
    PUBLIC,
    Audit::Action("session.oidc_begin"),
)
.phase(1)
.optional_body()
.doc(Doc {
    operation_id: "sign_in_oidc_begin",
    summary: "Starts a sign-in with a provider, with an optional same-origin `next`; sets the `__Host-krishiv_oidc` cookie for 10 minutes.",
    request: Some(schema::<OidcBegin>),
    answers: &[Answer::json(
        200,
        "Where the browser goes.",
        schema::<Redirect>,
    )],
});

/// `GET /api/v1/auth/oidc/{provider}/callback`: a `GET` that changes state. axum answers a `HEAD` from the
/// `GET` endpoint, so a `HEAD` runs the sign-in too; it needs the same browser's cookie, so it does nothing a `GET`
/// of that browser could not.
pub static OIDC_CALLBACK: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/oidc/{provider}/callback",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_oidc_callback",
    summary: "The provider's redirect: checks the cookie, `state` and the nonce, then signs in and redirects.",
    request: None,
    answers: &[Answer::empty(
        303,
        "To the console; `/login?error=not_added` for a subject that binds to no active person, \
         `/login?error=unavailable` when the provider does not answer, `/login?error=start_again` otherwise. \
         An unknown provider is `404` and too many callbacks from one address `429` (the error answer).",
    )],
});

/// `POST /api/v1/auth/providers/{provider}:begin`.
pub static PROVIDER_BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/providers/{provider}:begin",
    PUBLIC,
    Audit::Action("session.oidc_begin"),
)
.phase(1)
.optional_body()
.doc(Doc {
    operation_id: "sign_in_provider_begin",
    summary: "Starts a sign-in with a provider of an added sign-in method, with an optional same-origin `next`; sets the `__Host-krishiv_sign_in` cookie for 10 minutes.",
    request: Some(schema::<OidcBegin>),
    answers: &[Answer::json(
        200,
        "Where the browser goes.",
        schema::<Redirect>,
    )],
});

/// What both callbacks of an added sign-in method answer.
const PROVIDER_RETURNS: &[Answer] = &[Answer::empty(
    303,
    "To the console; `/login?error=not_added` for a subject that binds to no active person, \
     `/login?error=unavailable` when the provider does not answer, `/login?error=start_again` otherwise. \
     A malformed provider id is `404` and too many callbacks from one address `429` (the error answer).",
)];

/// `GET /api/v1/auth/providers/{provider}/callback`, for a sign-in method whose provider redirects.
pub static PROVIDER_CALLBACK: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/providers/{provider}/callback",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_in_provider_callback",
    summary: "The provider's redirect: checks the cookie and the provider's answer, then signs in and redirects.",
    request: None,
    answers: PROVIDER_RETURNS,
});

/// `POST /api/v1/auth/providers/{provider}/callback`, for a sign-in method whose provider's page posts a form.
pub static PROVIDER_CALLBACK_FORM: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/providers/{provider}/callback",
    PUBLIC,
    Audit::Action("session.sign_in"),
)
.phase(1)
.form_body()
.cross_site_form()
.doc(Doc {
    operation_id: "sign_in_provider_callback_form",
    summary: "The provider's form, posted from its own site: as the redirect.",
    request: Some(schema::<ProviderAnswer>),
    answers: PROVIDER_RETURNS,
});

/// `POST /api/v1/auth/clients`.
pub static CLIENTS: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/clients",
    PUBLIC,
    Audit::Action("client.register"),
)
.phase(1)
.doc(Doc {
    operation_id: "register_mcp_client",
    summary: "An MCP client registers itself (RFC 7591), with addresses on the person's own machine only. One that nobody allows within a day is removed.",
    request: Some(schema::<ClientRegistration>),
    answers: &[Answer::json(
        201,
        "Registered.",
        schema::<RegisteredClient>,
    )],
});

/// An MCP client's request as the query of `/auth/authorize` and of the consent page's read. Each is optional here:
/// one that is missing is answered as RFC 6749 says, not by the frame.
pub(crate) const CLIENT_QUERY: &[QueryParam] = &[
    QueryParam::optional("response_type", "`code`."),
    QueryParam::optional("client_id", "The client's id."),
    QueryParam::optional(
        "redirect_uri",
        "One of the client's registered addresses, with any port.",
    ),
    QueryParam::optional("code_challenge", "The PKCE challenge."),
    QueryParam::optional("code_challenge_method", "`S256`."),
    QueryParam::optional("resource", "The MCP address of one workspace."),
    QueryParam::optional("state", "Sent back as it is, up to 2048 bytes."),
];

/// `GET /api/v1/auth/authorize`.
pub static AUTHORIZE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/authorize",
    PUBLIC,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "authorize_mcp_client",
    summary: "Where an MCP client sends the browser (RFC 6749, with PKCE `S256` and one workspace's MCP address as `resource`).",
    request: None,
    answers: &[Answer::empty(
        303,
        "To the console's consent page, or to the client's redirect address with `error`. An unknown client or \
         redirect address is a `400` and is never sent on.",
    )],
})
.query(CLIENT_QUERY);

/// `POST /api/v1/auth/device`.
pub static DEVICE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/device",
    PUBLIC,
    Audit::Action("session.device_start"),
)
.phase(1)
.doc(Doc {
    operation_id: "start_device_sign_in",
    summary: "The CLI's device flow: a device code and the code the person types on the device page.",
    request: Some(schema::<DeviceStart>),
    answers: &[Answer::json(200, "The codes.", schema::<DeviceCode>)],
});

/// `POST /api/v1/auth/token`.
pub static TOKEN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/token",
    PUBLIC,
    Audit::Action("token.issue"),
)
.phase(1)
.doc(Doc {
    operation_id: "issue_cli_token",
    summary: "Redeems an approved device code or a browser flow's code for the CLI's token, or exchanges a \
              service principal's outside token (RFC 8693) for a short `kxat_` token under one of its trust rules; \
              a device code not redeemed answers `400` `invalid_request` with `error.class` \
              `KRISHIV_AUTHORIZATION_PENDING` (poll again after the interval), `KRISHIV_SLOW_DOWN` (add 5 seconds \
              to the interval), `KRISHIV_ACCESS_DENIED`, `KRISHIV_EXPIRED_TOKEN`, `KRISHIV_INVALID_GRANT` or \
              `KRISHIV_UNSUPPORTED_GRANT_TYPE`; an exchange not accepted answers `400` `invalid_request` with \
              `KRISHIV_INVALID_SUBJECT_TOKEN` (one answer for every reason), `KRISHIV_INVALID_SCOPE` for a scope \
              wider than the rule's, and `503` when the issuer's keys could not be fetched and no other rule \
              matched.",
    request: Some(schema::<TokenRequest>),
    answers: &[Answer::json(200, "The token.", schema::<IssuedToken>)],
});

/// `POST /api/v1/auth/mcp-token`: an OAuth 2.1 token endpoint ([`crate::mcp_token`]).
pub static MCP_TOKEN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/mcp-token",
    PUBLIC,
    Audit::Action("mcp_token.issue"),
)
.phase(1)
.form_body()
.errors(OwnErrors {
    write: crate::mcp_token::refusal,
    schema: schema::<McpTokenError>,
})
.doc(Doc {
    operation_id: "issue_mcp_token",
    summary: "Redeems an MCP client's code, its refresh token or an agent's credential for an access token of one \
              workspace's MCP address. A refresh token is good once; a second use ends the sign-in.",
    request: Some(schema::<McpTokenRequest>),
    answers: &[Answer::json(200, "The tokens.", schema::<McpToken>)],
});

/// `POST /api/v1/auth/sign-out`.
pub static SIGN_OUT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/sign-out",
    PUBLIC,
    Audit::Action("session.sign_out"),
)
.phase(1)
.doc(Doc {
    operation_id: "sign_out",
    summary: "Ends the caller's session, full or restricted, and clears its cookie.",
    request: None,
    answers: &[Answer::empty(204, "Signed out.")],
});

/// `GET /api/v1/auth/methods`.
pub static METHODS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/methods",
    PUBLIC,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_sign_in_methods",
    summary: "What the sign-in page offers (at most 100 providers, by name); names no person.",
    request: None,
    answers: &[Answer::json(200, "The methods.", schema::<SignInMethods>)],
});

/// `GET /api/v1/auth/invitations/{code}`.
pub static INVITATION: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/invitations/{code}",
    PUBLIC,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_invitation",
    summary: "An invitation or a reset code; unknown, used and expired codes answer the same `404`.",
    request: None,
    answers: &[Answer::json(200, "The invitation.", schema::<Invitation>)],
});

/// `POST /api/v1/auth/invitations/{code}:accept`.
pub static ACCEPT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/invitations/{code}:accept",
    PUBLIC,
    Audit::Action("person.accept"),
)
.phase(1)
.doc(Doc {
    operation_id: "accept_invitation",
    summary: "Accepts an invitation or a reset as the organization's sign-in setting allows.",
    request: Some(schema::<AcceptInvitation>),
    answers: &[Answer::json(
        200,
        "Where the sign-in stands, or the provider's address.",
        schema::<Accepted>,
    )],
});

/// `GET /api/v1/auth/keys`.
pub static KEYS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/keys",
    PUBLIC,
    Audit::ReadNotRecorded,
)
.phase(1)
.doc(Doc {
    operation_id: "get_platform_keys",
    summary: "The `platform` key set, for the engine and a customer's own verifier.",
    request: None,
    answers: &[Answer::json(200, "The key set.", schema::<KeySet>)],
});

/// The sign-in entries.
pub(crate) fn entries() -> [&'static RouteEntry; 21] {
    [
        &SETUP,
        &SETUP_LINK,
        &PASSWORD,
        &PASSKEY_BEGIN,
        &PASSKEY_FINISH,
        &TOTP,
        &OIDC_BEGIN,
        &OIDC_CALLBACK,
        &PROVIDER_BEGIN,
        &PROVIDER_CALLBACK,
        &PROVIDER_CALLBACK_FORM,
        &DEVICE,
        &TOKEN,
        &CLIENTS,
        &AUTHORIZE,
        &MCP_TOKEN,
        &SIGN_OUT,
        &METHODS,
        &INVITATION,
        &ACCEPT,
        &KEYS,
    ]
}
