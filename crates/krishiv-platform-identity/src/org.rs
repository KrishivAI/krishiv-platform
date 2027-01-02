// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization admin's routes (section 6a's table): people with their invitations, deactivation,
//! reassignment and reset; teams and their members; service principals and their tokens; OIDC providers; the
//! organization's settings. Every route asks for the organization admin role, but a team's members and a service
//! principal's tokens, which also a holder of `MANAGE` on that team or service principal may call (the
//! `org_grants` row). Role bindings and organization grants are the access crate's.

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Method, RouteEntry, VersionField};
use serde::{Deserialize, Serialize};

use crate::common::{
    CreatedToken, NewToken, ORG_ADMIN, PrincipalRef, SERVICE_PRINCIPAL_MANAGE, Setting,
    SettingValue, TEAM_MANAGE, Token,
};
use crate::trust_rule::{CreatedTrustRule, NewTrustRule, TrustRule};

/// The edition of an install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Edition {
    /// The open edition.
    Open,
    /// The enterprise edition.
    Enterprise,
    /// Krishiv Cloud.
    Cloud,
}

/// `GET /api/v1/org/overview`: the organization on one screen. A section whose module this install does not have is
/// absent, never empty.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Overview {
    /// The organization and the install.
    pub organization: OverviewOrganization,
    /// The people, teams, service principals and tokens, counted.
    pub people: OverviewPeople,
    /// How people sign in.
    pub sign_in: OverviewSignIn,
    /// The workspaces, by name.
    pub workspaces: OverviewWorkspaces,
    /// Who holds the organization admin role, by name.
    pub administrators: OverviewAdministrators,
    /// The install's health; absent where the install does not report it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub system: Option<OverviewSystem>,
    /// What needs an admin's attention, the most urgent first; at most five.
    pub attention: Vec<Attention>,
}

/// The overview's organization.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct OverviewOrganization {
    /// The organization's name.
    pub name: String,
    /// The install's edition.
    pub edition: Edition,
    /// The platform's version.
    pub version: String,
    /// When the organization was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// The overview's counts of people and of what acts for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OverviewPeople {
    /// People who sign in.
    pub active: i64,
    /// People added who have not accepted their invitation.
    pub invited: i64,
    /// Those of `invited` whose invitation ends within two days.
    pub invitations_expiring: i64,
    /// Those of `invited` whose invitation has ended: they need a new one.
    pub invitations_expired: i64,
    /// People who sign in no more.
    pub deactivated: i64,
    /// Active people with no credential the sign-in method accepts (the people list's `needs_reset`).
    pub needs_reset: i64,
    /// Teams.
    pub teams: i64,
    /// Active service principals.
    pub service_principals: i64,
    /// API tokens that still work, people's and service principals': not expired, nor a CLI token unused too long.
    pub active_tokens: i64,
}

/// The overview's sign-in section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OverviewSignIn {
    /// The method in force: `password_and_second_step`, `passkey_only` or `oidc_only`.
    pub methods: String,
    /// How many OIDC providers there are.
    pub oidc_providers_total: i64,
    /// The first of the OIDC providers, by name.
    pub oidc_providers: Vec<OverviewProvider>,
}

/// An OIDC provider as the overview names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OverviewProvider {
    /// Its name.
    pub name: String,
    /// Whether people may sign in with it.
    pub enabled: bool,
}

/// The overview's workspaces.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct OverviewWorkspaces {
    /// How many there are.
    pub total: i64,
    /// The first twenty.
    pub items: Vec<OverviewWorkspace>,
}

/// A workspace as the overview names it.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct OverviewWorkspace {
    /// Its id.
    pub id: krishiv_platform_types::WorkspaceId,
    /// Its name.
    pub name: String,
    /// Its state; one that is deleted is not listed.
    pub state: crate::tenancy::WorkspaceState,
}

/// The overview's administrators.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct OverviewAdministrators {
    /// How many active principals hold the organization admin role.
    pub total: i64,
    /// The first twenty.
    pub items: Vec<PrincipalRef>,
}

/// The overview's system section; `GET /api/v1/org/system/health` has the parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct OverviewSystem {
    /// The install's state.
    pub state: krishiv_platform_api::health::HealthState,
}

/// Something that needs an admin's attention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Attention {
    /// What it is.
    pub kind: AttentionKind,
    /// How many it concerns; absent when it is not a count.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub count: Option<i64>,
}

/// What needs attention (a closed list; adding one is an API change).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// The install's health is not `ok`.
    System,
    /// One principal alone holds the organization admin role.
    SingleAdministrator,
    /// Active people have no credential the sign-in method accepts.
    NeedsReset,
    /// Invitations ended before they were accepted.
    InvitationsExpired,
    /// Invitations end within two days.
    InvitationsExpiring,
}

/// A person's state (`principals.state`). There is no suspended state: a suspended person is `deactivated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PersonState {
    /// Added, invitation not accepted yet.
    Pending,
    /// Signs in.
    Active,
    /// Signs in no more; sessions and tokens are gone.
    Deactivated,
}

/// A person of the organization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Person {
    /// Its id.
    pub id: krishiv_platform_types::PersonId,
    /// The name.
    pub name: String,
    /// The address.
    pub email: String,
    /// The state.
    pub state: PersonState,
    /// Whether the person has no credential the organization's setting accepts and needs a reset.
    pub needs_reset: bool,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When the person was added (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When the person last signed in (RFC 3339; `principals.last_sign_in_at`, set by every session opened); absent
    /// before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub last_sign_in_at: Option<String>,
    /// The teams the person is a member of, by name.
    pub teams: Vec<TeamRef>,
    /// The workspaces the person is a member of in their own right (not through a team), by name, with the role.
    pub workspaces: Vec<WorkspaceRole>,
}

/// A team as a person's row names it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TeamRef {
    /// Its id.
    pub id: krishiv_platform_types::TeamId,
    /// Its name.
    pub name: String,
}

/// A workspace as a person's row names it, with the person's role there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WorkspaceRole {
    /// Its id.
    pub id: krishiv_platform_types::WorkspaceId,
    /// Its name.
    pub name: String,
    /// The strongest role bound there (`admin`, `operator`, `viewer`), or `member` for a member with none.
    pub role: String,
}

/// `POST /api/v1/org/people`: adds a `pending` person and makes an invitation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPerson {
    /// The name.
    pub name: String,
    /// The address.
    pub email: String,
}

/// A field that may be absent but not `null`: a client that sends `null` meant a value, so it is told.
fn given<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

/// `POST /api/v1/org/people/{person}:reset-credentials` and `:reset-second-step`; the body is optional.
#[derive(Debug, Clone, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResetSignIn {
    /// Emails the link to this address, which must be the person's own. Whoever reads that mailbox can take over the
    /// account, and the platform does not check whose it is: give it only when you know it is theirs. Absent: no
    /// email, only the link of the answer.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub email_to: Option<String>,
}

/// A one-use code shown once to the admin: an invitation or a reset.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OneUseCode {
    /// The code, shown once.
    pub code: krishiv_platform_types::Secret,
    /// The page that takes it.
    pub url: krishiv_platform_types::Secret,
    /// When it ends (RFC 3339), 7 days on.
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// What happened to the email with the link.
    pub email: EmailResult,
}

/// What happened to an email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailOutcome {
    /// The mail server accepted it, which does not say that it arrived.
    Sent,
    /// It was not sent; `reason` says why.
    Failed,
    /// The organization has no mail server.
    NotConfigured,
    /// None was asked for: a reset is emailed only to an address that the admin gives, and a new invitation of a person
    /// who was deactivated before is not emailed.
    NotRequested,
}

impl EmailOutcome {
    /// The word of the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::NotConfigured => "not_configured",
            Self::NotRequested => "not_requested",
        }
    }
}

/// Why an email was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailReason {
    /// The server's name has no address.
    Unresolved,
    /// The server's address is one that this install does not connect to.
    AddressRefused,
    /// No connection to the server, or it ended early.
    Connect,
    /// The server offers no TLS, or its certificate is not trusted or is for another name.
    Tls,
    /// The server did not accept the user name and password.
    SignIn,
    /// The server does not take mail from the from address.
    SenderRefused,
    /// The server does not take mail for the person's address.
    RecipientRefused,
    /// The server did not take the message.
    MessageRefused,
    /// No answer in time.
    Timeout,
    /// The organization's emails of the day are used up.
    DailyLimit,
    /// The stored settings are no longer accepted by the operator's configuration.
    SettingsRefused,
    /// The stored settings or the password cannot be read now.
    SettingsUnreadable,
    /// The server's reply is not one that a mail server gives.
    Protocol,
}

impl EmailReason {
    /// The word of the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unresolved => "unresolved",
            Self::AddressRefused => "address_refused",
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::SignIn => "sign_in",
            Self::SenderRefused => "sender_refused",
            Self::RecipientRefused => "recipient_refused",
            Self::MessageRefused => "message_refused",
            Self::Timeout => "timeout",
            Self::DailyLimit => "daily_limit",
            Self::SettingsRefused => "settings_refused",
            Self::SettingsUnreadable => "settings_unreadable",
            Self::Protocol => "protocol",
        }
    }
}

/// The result of an email; it holds nothing the mail server said but its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct EmailResult {
    /// What happened.
    pub outcome: EmailOutcome,
    /// Why it was not sent; only with `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reason: Option<EmailReason>,
    /// The number of the mail server's reply, when it refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub smtp_code: Option<u16>,
}

impl EmailResult {
    /// The server accepted it.
    #[must_use]
    pub const fn sent() -> Self {
        Self {
            outcome: EmailOutcome::Sent,
            reason: None,
            smtp_code: None,
        }
    }

    /// There is no mail server.
    #[must_use]
    pub const fn not_configured() -> Self {
        Self {
            outcome: EmailOutcome::NotConfigured,
            reason: None,
            smtp_code: None,
        }
    }

    /// Nobody asked for it.
    #[must_use]
    pub const fn not_requested() -> Self {
        Self {
            outcome: EmailOutcome::NotRequested,
            reason: None,
            smtp_code: None,
        }
    }

    /// It was not sent, for `reason`.
    #[must_use]
    pub const fn failed(reason: EmailReason) -> Self {
        Self {
            outcome: EmailOutcome::Failed,
            reason: Some(reason),
            smtp_code: None,
        }
    }
}

/// The port of a mail server: one of [`krishiv_platform_mail::PORTS`].
fn mail_port() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::Integer)
        .description(Some("The port."))
        .enum_values(Some(krishiv_platform_mail::PORTS))
        .build()
}

/// `PUT /api/v1/org/mail`.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewMailServer {
    /// The host name or IP address, an IPv6 one in brackets.
    pub host: String,
    /// The port: 25, 465, 587 or 2525.
    #[schema(schema_with = mail_port)]
    pub port: u16,
    /// How the connection is protected.
    pub encryption: krishiv_platform_mail::Encryption,
    /// The user name to sign in with; absent for a server that asks for none.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub username: Option<String>,
    /// The password. Absent with a user name: the stored one is kept, while host, port and user name stay the same.
    #[serde(default, deserialize_with = "given")]
    #[schema(nullable = false)]
    pub password: Option<krishiv_platform_types::Secret>,
    /// The address the emails come from.
    pub from_address: String,
    /// The name shown with it.
    #[serde(default)]
    pub from_name: String,
}

/// The organization's mail server; the password is never shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct MailServer {
    /// The host name or IP address.
    pub host: String,
    /// The port.
    #[schema(schema_with = mail_port)]
    pub port: u16,
    /// How the connection is protected.
    pub encryption: krishiv_platform_mail::Encryption,
    /// The user name to sign in with.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub username: Option<String>,
    /// Whether a password is stored.
    pub has_password: bool,
    /// The address the emails come from.
    pub from_address: String,
    /// The name shown with it.
    pub from_name: String,
    /// The version, for `If-Match`.
    pub version: i64,
    /// When it was set (RFC 3339).
    #[schema(format = DateTime)]
    pub set_at: String,
}

/// The answer of an add: the person and the invitation's code.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AddedPerson {
    /// The `pending` person.
    pub person: Person,
    /// The invitation.
    pub invitation: OneUseCode,
}

/// `PATCH /api/v1/org/people/{person}` (a JSON merge patch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PersonPatch {
    /// The new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
}

/// `POST /api/v1/org/people/{person}:deactivate`; the body is optional (no `Content-Type` and no content: no
/// `reassign_to`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Deactivate {
    /// The person or unmanaged service principal that becomes owner of everything the person owns; without it the
    /// objects keep their owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub reassign_to: Option<String>,
}

/// One object a person owns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OwnedObject {
    /// The workspace it is in.
    pub workspace: krishiv_platform_types::WorkspaceId,
    /// Its kind (`job`, `compute`).
    pub kind: String,
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// A team.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Team {
    /// Its id.
    pub id: krishiv_platform_types::TeamId,
    /// Its name, unique in the organization by its folded form.
    pub name: String,
    /// How many people and service principals are its members (the rows of `GET …/teams/{team}/members`).
    pub member_count: i64,
    /// The workspaces the team is a direct member of, by name, each with the strongest role bound to the team
    /// there (`member` for none). A team never owns an object (an owner is a person or a service principal), so
    /// it has no `owned` list and its delete asks for no new owner.
    pub workspaces: Vec<WorkspaceRole>,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// The body that makes or renames a team or a service principal (a merge patch for a rename).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Named {
    /// The name.
    #[schema(schema_with = crate::field_schema::resource_name)]
    pub name: String,
}

/// A member of a team or of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Member {
    /// The principal's id.
    pub id: String,
    /// The principal.
    pub principal: PrincipalRef,
    /// Its name.
    pub name: String,
    /// A person's address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub email: Option<String>,
    /// When it was added (RFC 3339).
    #[schema(format = DateTime)]
    pub added_at: String,
    /// The teams that make it a member of the workspace, by name, when it has no membership of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub through: Vec<PrincipalRef>,
}

/// The body that adds a member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewMember {
    /// The principal's id: a person or a service principal for a team; also a team for a workspace.
    pub principal: String,
}

/// A service principal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ServicePrincipal {
    /// Its id.
    pub id: krishiv_platform_types::ServicePrincipalId,
    /// Its name.
    pub name: String,
    /// Whether it is deactivated (`:deactivate`): its tokens were deleted and it is denied everything until
    /// `:reactivate`.
    pub deactivated: bool,
    /// Raised by every change; the `ETag`.
    pub version: i64,
    /// When it was made (RFC 3339).
    #[schema(format = DateTime)]
    pub created_at: String,
}

/// An organization's OIDC provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OidcProvider {
    /// Its id.
    pub id: krishiv_platform_types::OidcProviderId,
    /// The name the sign-in page shows.
    pub name: String,
    /// The issuer.
    pub issuer: String,
    /// The client id.
    pub client_id: String,
    /// The client secret's reference, never the secret: `env:NAME` (the variable
    /// `KRISHIV_PLATFORM_OIDC_SECRET_<organization id, 32 hex>_<NAME>`) or `file:NAME` (the file `<NAME>` in
    /// the organization's directory under the install's secrets directory); `NAME` is 1 to 64 ASCII letters,
    /// digits or `_`.
    pub client_secret_ref: String,
    /// Marked by an organization admin: the provider owns its address domains, so a token without
    /// `email_verified` still binds a pending person (Entra and Okta tenants). Never for a
    /// provider with open registration.
    pub owns_email_domains: bool,
    /// Whether the sign-in page offers it.
    pub enabled: bool,
    /// Raised by every change; the `ETag`.
    pub version: i64,
}

/// The body that adds an OIDC provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewOidcProvider {
    /// The name the sign-in page shows.
    pub name: String,
    /// The issuer.
    pub issuer: String,
    /// The client id.
    pub client_id: String,
    /// The client secret's reference: `env:NAME` (the variable `KRISHIV_PLATFORM_OIDC_SECRET_<organization id,
    /// 32 hex>_<NAME>`) or `file:NAME` (the file `<NAME>` in the organization's directory under the install's
    /// secrets directory); `NAME` is 1 to 64 ASCII letters, digits or `_`.
    pub client_secret_ref: String,
    /// The provider owns its address domains; `false` when absent.
    #[serde(default)]
    pub owns_email_domains: bool,
}

/// `PATCH /api/v1/org/oidc-providers/{provider}` (a JSON merge patch). Disabling the only provider of an
/// organization admin under `oidc_only` is `409 admins_would_lose_access`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OidcProviderPatch {
    /// The new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// The new client secret's reference, in one of the forms `NewOidcProvider` takes: `env:NAME` or `file:NAME`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub client_secret_ref: Option<String>,
    /// Whether the provider owns its address domains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub owns_email_domains: Option<bool>,
    /// On or off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub enabled: Option<bool>,
}

/// One check of a provider's test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderCheck {
    /// What was checked (`discovery`, `key_set`).
    pub check: String,
    /// `ok`, or a reason word.
    pub outcome: String,
}

impl ProviderCheck {
    /// The check `check` with `outcome`.
    #[must_use]
    pub fn new(check: &str, outcome: &str) -> Self {
        Self {
            check: check.to_owned(),
            outcome: outcome.to_owned(),
        }
    }
}

/// `POST /api/v1/org/oidc-providers/{provider}:test`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProviderTest {
    /// The checks, in the order run.
    pub checks: Vec<ProviderCheck>,
}

const VERSIONED: VersionField = VersionField::Version;
const BY_NAME: &[&str] = &["name", "id"];
const BY_AGE: &[&str] = &["created_at", "id"];

macro_rules! entry {
    (holder $cred:ident, $(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr
     $(, lists $order:expr)?) => {
        $(#[$meta])*
        pub static $name: RouteEntry = RouteEntry::new(Method::$method, $path, $cred, $audit)
            .phase(1)
            $(.lists($order))?
            .doc($doc);
    };
    ($(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr) => {
        $(#[$meta])*
        pub static $name: RouteEntry =
            RouteEntry::new(Method::$method, $path, ORG_ADMIN, $audit).phase(1).doc($doc);
    };
    ($(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr, console_session, optional_body) => {
        $(#[$meta])*
        pub static $name: RouteEntry = RouteEntry::new(Method::$method, $path, ORG_ADMIN, $audit)
            .phase(1)
            .console_session()
            .optional_body()
            .doc($doc);
    };
    ($(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr, console_session) => {
        $(#[$meta])*
        pub static $name: RouteEntry = RouteEntry::new(Method::$method, $path, ORG_ADMIN, $audit)
            .phase(1)
            .console_session()
            .doc($doc);
    };
    ($(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr, versioned) => {
        $(#[$meta])*
        pub static $name: RouteEntry = RouteEntry::new(Method::$method, $path, ORG_ADMIN, $audit)
            .phase(1)
            .versioned(VERSIONED)
            .doc($doc);
    };
    ($(#[$meta:meta])* $name:ident, $method:ident, $path:literal, $audit:expr, $doc:expr, lists $order:expr) => {
        $(#[$meta])*
        pub static $name: RouteEntry = RouteEntry::new(Method::$method, $path, ORG_ADMIN, $audit)
            .phase(1)
            .lists($order)
            .doc($doc);
    };
}

const fn doc(
    operation_id: &'static str,
    summary: &'static str,
    request: Option<krishiv_platform_api::openapi::SchemaFn>,
    answers: &'static [Answer],
) -> Doc {
    Doc {
        operation_id,
        summary,
        request,
        answers,
    }
}

const DELETED: &[Answer] = &[Answer::empty(204, "Deleted.")];
const DONE: &[Answer] = &[Answer::empty(204, "Done.")];

entry!(
    /// `GET /api/v1/org/overview`.
    OVERVIEW,
    Get,
    "/api/v1/org/overview",
    Audit::ReadNotRecorded,
    doc(
        "get_org_overview",
        "The organization on one screen: counts, who administers it, and what needs attention.",
        None,
        &[Answer::json(200, "The overview.", schema::<Overview>)]
    )
);
entry!(
    /// `GET /api/v1/org/people`.
    PEOPLE, Get, "/api/v1/org/people", Audit::ReadNotRecorded,
    doc("list_people", "The organization's people, by name.", None,
        &[Answer::json(200, "One page.", page_of::<Person>)]),
    lists BY_NAME
);
entry!(
    /// `POST /api/v1/org/people`.
    PERSON_ADD,
    Post,
    "/api/v1/org/people",
    Audit::Action("person.add"),
    doc(
        "add_person",
        "Adds a `pending` person and makes their invitation, shown once. A console session only: a token is `403 session_required`.",
        Some(schema::<NewPerson>),
        &[Answer::json(
            201,
            "The person and the invitation.",
            schema::<AddedPerson>
        )]
    ),
    console_session
);
entry!(
    /// `GET /api/v1/org/people/{person}`.
    PERSON,
    Get,
    "/api/v1/org/people/{person}",
    Audit::ReadNotRecorded,
    doc(
        "get_person",
        "One person.",
        None,
        &[Answer::json(200, "The person.", schema::<Person>)]
    ),
    versioned
);
entry!(
    /// `PATCH /api/v1/org/people/{person}`.
    PERSON_UPDATE,
    Patch,
    "/api/v1/org/people/{person}",
    Audit::Action("person.update"),
    doc(
        "update_person",
        "Renames a person.",
        Some(schema::<PersonPatch>),
        &[Answer::json(200, "The person.", schema::<Person>)]
    ),
    versioned
);
entry!(
    /// `POST /api/v1/org/people/{person}:deactivate`.
    PERSON_DEACTIVATE,
    Post,
    "/api/v1/org/people/{person}:deactivate",
    Audit::Action("person.deactivate"),
    doc(
        "deactivate_person",
        "Deactivates a person: sessions, tokens and MCP token ids go; optionally moves what they own. The caller \
         themself is `400 deactivate_self`, the last organization admin `409 last_admin`.",
        Some(schema::<Deactivate>),
        &[Answer::json(200, "The person.", schema::<Person>)]
    )
);
entry!(
    /// `POST /api/v1/org/people/{person}:reactivate`.
    PERSON_REACTIVATE,
    Post,
    "/api/v1/org/people/{person}:reactivate",
    Audit::Action("person.reactivate"),
    doc(
        "reactivate_person",
        "Makes a deactivated person active again; one who never accepted their invitation is `pending` again \
         (reinvite them). An organization admin with no credential that `sign_in.methods` accepts is \
         `409 admins_would_lose_access`.",
        None,
        &[Answer::json(200, "The person.", schema::<Person>)]
    )
);
entry!(
    /// `POST /api/v1/org/people/{person}:reset-second-step`.
    PERSON_RESET_SECOND,
    Post,
    "/api/v1/org/people/{person}:reset-second-step",
    Audit::Action("person.reset_second_step"),
    doc(
        "reset_person_second_step",
        "Deletes a person's passkeys, authenticator app and recovery codes, keeps their password, API tokens and \
         MCP token ids, ends their sessions, and makes a reset code, shown once, that is redeemed together with \
         the password. To cut off the tokens too, use `:reset-credentials`. The body is optional: with `email_to` \
         the link is emailed too. A retry with the same `Idempotency-Key` resets nothing again: it is \
         `409 answer_shown_once`. A console session only: a token is `403 session_required`.",
        Some(schema::<ResetSignIn>),
        &[Answer::json(200, "The reset code.", schema::<OneUseCode>)]
    ),
    console_session,
    optional_body
);
entry!(
    /// `POST /api/v1/org/people/{person}:reset-credentials`.
    PERSON_RESET,
    Post,
    "/api/v1/org/people/{person}:reset-credentials",
    Audit::Action("person.reset_credentials"),
    doc(
        "reset_person_credentials",
        "Deletes a person's credentials, ends their sessions and tokens, and makes a reset code, shown once. The \
         body is optional: with `email_to` the link is emailed too. A retry with the same `Idempotency-Key` resets \
         nothing again: it is `409 answer_shown_once`. A console session only: a token is `403 session_required`.",
        Some(schema::<ResetSignIn>),
        &[Answer::json(200, "The reset code.", schema::<OneUseCode>)]
    ),
    console_session,
    optional_body
);
entry!(
    /// `POST /api/v1/org/people/{person}:reinvite`.
    PERSON_REINVITE,
    Post,
    "/api/v1/org/people/{person}:reinvite",
    Audit::Action("person.reinvite"),
    doc(
        "reinvite_person",
        "Makes a new invitation for a `pending` person and voids the earlier one; another state is \
         `409 person_not_pending`. The link is emailed as an add's is, except to a person who was deactivated before: \
         `email` is then `not_requested`, and the admin gives them the link. A retry with the same \
         `Idempotency-Key` makes no second one: it is `409 answer_shown_once`. A console session only: a token is \
         `403 session_required`.",
        None,
        &[Answer::json(200, "The invitation.", schema::<OneUseCode>)]
    ),
    console_session
);
entry!(
    /// `GET /api/v1/org/people/{person}/owned`.
    PERSON_OWNED,
    Get,
    "/api/v1/org/people/{person}/owned",
    Audit::ReadNotRecorded,
    doc(
        "list_person_owned",
        "What a person owns, for the reassignment of `:deactivate`.",
        None,
        &[Answer::json(200, "One page.", page_of::<OwnedObject>)]
    ),
    lists & ["workspace", "kind", "id"]
);
entry!(
    /// `POST /api/v1/org/people/{person}/sessions:revoke-all`.
    PERSON_REVOKE_ALL,
    Post,
    "/api/v1/org/people/{person}/sessions:revoke-all",
    Audit::Action("session.revoke_all"),
    doc(
        "revoke_person_sessions",
        "Ends another person's sessions and CLI tokens.",
        None,
        DONE
    )
);

entry!(
    /// `GET /api/v1/org/teams`.
    TEAMS, Get, "/api/v1/org/teams", Audit::ReadNotRecorded,
    doc("list_teams", "The organization's teams, by name.", None,
        &[Answer::json(200, "One page.", page_of::<Team>)]),
    lists BY_NAME
);
entry!(
    /// `POST /api/v1/org/teams`.
    TEAM_CREATE,
    Post,
    "/api/v1/org/teams",
    Audit::Action("team.create"),
    doc(
        "create_team",
        "Makes a team.",
        Some(schema::<Named>),
        &[Answer::json(201, "The team.", schema::<Team>)]
    )
);
entry!(
    /// `GET /api/v1/org/teams/{team}`.
    TEAM,
    Get,
    "/api/v1/org/teams/{team}",
    Audit::ReadNotRecorded,
    doc(
        "get_team",
        "One team.",
        None,
        &[Answer::json(200, "The team.", schema::<Team>)]
    ),
    versioned
);
entry!(
    /// `PATCH /api/v1/org/teams/{team}`.
    TEAM_UPDATE,
    Patch,
    "/api/v1/org/teams/{team}",
    Audit::Action("team.update"),
    doc(
        "update_team",
        "Renames a team.",
        Some(schema::<Named>),
        &[Answer::json(200, "The team.", schema::<Team>)]
    ),
    versioned
);
entry!(
    /// `DELETE /api/v1/org/teams/{team}`.
    TEAM_DELETE,
    Delete,
    "/api/v1/org/teams/{team}",
    Audit::Action("team.delete"),
    doc(
        "delete_team",
        "Deletes a team; its grants and bindings go with it.",
        None,
        DELETED
    ),
    versioned
);
entry!(
    holder TEAM_MANAGE,
    /// `GET /api/v1/org/teams/{team}/members`.
    TEAM_MEMBERS, Get, "/api/v1/org/teams/{team}/members", Audit::ReadNotRecorded,
    doc("list_team_members", "A team's members, by name.", None,
        &[Answer::json(200, "One page.", page_of::<Member>)]),
    lists BY_NAME
);
entry!(
    holder TEAM_MANAGE,
    /// `POST /api/v1/org/teams/{team}/members`.
    TEAM_MEMBER_ADD, Post, "/api/v1/org/teams/{team}/members", Audit::Action("team.member_add"),
    doc("add_team_member", "Adds a person or a service principal to a team.", Some(schema::<NewMember>),
        &[Answer::json(201, "The member.", schema::<Member>)])
);
entry!(
    holder TEAM_MANAGE,
    /// `DELETE /api/v1/org/teams/{team}/members/{principal}`.
    TEAM_MEMBER_REMOVE, Delete, "/api/v1/org/teams/{team}/members/{principal}", Audit::Action("team.member_remove"),
    doc("remove_team_member", "Takes a principal out of a team.", None, DELETED)
);

entry!(
    /// `GET /api/v1/org/service-principals`.
    SERVICE_PRINCIPALS, Get, "/api/v1/org/service-principals", Audit::ReadNotRecorded,
    doc("list_service_principals", "The organization's service principals, by name.", None,
        &[Answer::json(200, "One page.", page_of::<ServicePrincipal>)]),
    lists BY_NAME
);
entry!(
    /// `POST /api/v1/org/service-principals`.
    SERVICE_PRINCIPAL_CREATE,
    Post,
    "/api/v1/org/service-principals",
    Audit::Action("service_principal.create"),
    doc(
        "create_service_principal",
        "Makes a service principal.",
        Some(schema::<Named>),
        &[Answer::json(
            201,
            "The service principal.",
            schema::<ServicePrincipal>
        )]
    )
);
entry!(
    /// `GET /api/v1/org/service-principals/{service_principal}`.
    SERVICE_PRINCIPAL,
    Get,
    "/api/v1/org/service-principals/{service_principal}",
    Audit::ReadNotRecorded,
    doc(
        "get_service_principal",
        "One service principal.",
        None,
        &[Answer::json(
            200,
            "The service principal.",
            schema::<ServicePrincipal>
        )]
    ),
    versioned
);
entry!(
    /// `PATCH /api/v1/org/service-principals/{service_principal}`.
    SERVICE_PRINCIPAL_UPDATE,
    Patch,
    "/api/v1/org/service-principals/{service_principal}",
    Audit::Action("service_principal.update"),
    doc(
        "update_service_principal",
        "Renames a service principal.",
        Some(schema::<Named>),
        &[Answer::json(
            200,
            "The service principal.",
            schema::<ServicePrincipal>
        )]
    ),
    versioned
);
entry!(
    /// `POST /api/v1/org/service-principals/{service_principal}:deactivate` (ux-1's finding SP2).
    SERVICE_PRINCIPAL_DEACTIVATE,
    Post,
    "/api/v1/org/service-principals/{service_principal}:deactivate",
    Audit::Action("service_principal.deactivate"),
    doc(
        "deactivate_service_principal",
        "Deactivates a service principal: its tokens and MCP token ids are deleted, and the decision denies it \
         whatever it holds; an already deactivated one is answered as it is, with no record.",
        None,
        &[Answer::json(
            200,
            "The service principal.",
            schema::<ServicePrincipal>
        )]
    )
);
entry!(
    /// `POST /api/v1/org/service-principals/{service_principal}:reactivate` (ux-1's finding SP2).
    SERVICE_PRINCIPAL_REACTIVATE,
    Post,
    "/api/v1/org/service-principals/{service_principal}:reactivate",
    Audit::Action("service_principal.reactivate"),
    doc(
        "reactivate_service_principal",
        "Makes a deactivated service principal active again; its old tokens stay deleted, so it needs a new \
         one. An active one is answered as it is, with no record.",
        None,
        &[Answer::json(
            200,
            "The service principal.",
            schema::<ServicePrincipal>
        )]
    )
);
entry!(
    /// `DELETE /api/v1/org/service-principals/{service_principal}`.
    SERVICE_PRINCIPAL_DELETE,
    Delete,
    "/api/v1/org/service-principals/{service_principal}",
    Audit::Action("service_principal.delete"),
    doc(
        "delete_service_principal",
        "Deletes a service principal with its tokens; one that still holds grants, role bindings or memberships, \
         or owns objects, is `409 principal_in_use`. A deleted workspace does not count.",
        None,
        DELETED
    ),
    versioned
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `GET /api/v1/org/service-principals/{service_principal}/tokens`.
    SERVICE_TOKENS, Get, "/api/v1/org/service-principals/{service_principal}/tokens", Audit::ReadNotRecorded,
    doc("list_service_tokens", "A service principal's tokens, oldest first.", None,
        &[Answer::json(200, "One page.", page_of::<Token>)]),
    lists BY_AGE
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `POST /api/v1/org/service-principals/{service_principal}/tokens`.
    SERVICE_TOKEN_CREATE, Post, "/api/v1/org/service-principals/{service_principal}/tokens",
    Audit::Action("token.create"),
    doc("create_service_token", "Makes a service token; its secret is in this answer only.",
        Some(schema::<NewToken>), &[Answer::json(201, "The token.", schema::<CreatedToken>)])
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `DELETE /api/v1/org/service-principals/{service_principal}/tokens/{token}`.
    SERVICE_TOKEN_DELETE, Delete, "/api/v1/org/service-principals/{service_principal}/tokens/{token}",
    Audit::Action("token.delete"),
    doc("delete_service_token", "Ends a service token.", None, DELETED)
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `GET /api/v1/org/service-principals/{service_principal}/trust-rules`.
    TRUST_RULES, Get, "/api/v1/org/service-principals/{service_principal}/trust-rules", Audit::ReadNotRecorded,
    doc("list_trust_rules",
        "A service principal's trust rules, oldest first, with who made them and when an exchange last used them.",
        None, &[Answer::json(200, "One page.", page_of::<TrustRule>)]),
    lists BY_AGE
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `POST /api/v1/org/service-principals/{service_principal}/trust-rules`.
    TRUST_RULE_CREATE, Post, "/api/v1/org/service-principals/{service_principal}/trust-rules",
    Audit::Action("trust_rule.create"),
    doc("create_trust_rule",
        "Makes a trust rule: what a GitHub Actions, GitLab CI or Kubernetes token must show to be exchanged for a \
         token of this service principal. A console session only; another issuer than github.com's or \
         gitlab.com's, a Kubernetes rule and a rule without an end need an organization admin. At most 20 per \
         service principal.",
        Some(schema::<NewTrustRule>), &[Answer::json(201, "The rule.", schema::<CreatedTrustRule>)])
);
entry!(
    holder SERVICE_PRINCIPAL_MANAGE,
    /// `DELETE /api/v1/org/service-principals/{service_principal}/trust-rules/{rule}`.
    TRUST_RULE_DELETE, Delete, "/api/v1/org/service-principals/{service_principal}/trust-rules/{rule}",
    Audit::Action("trust_rule.delete"),
    doc("delete_trust_rule", "Deletes a trust rule and the tokens it issued.", None, DELETED)
);

entry!(
    /// `GET /api/v1/org/oidc-providers`.
    OIDC_PROVIDERS, Get, "/api/v1/org/oidc-providers", Audit::ReadNotRecorded,
    doc("list_oidc_providers", "The organization's OIDC providers, by name.", None,
        &[Answer::json(200, "One page.", page_of::<OidcProvider>)]),
    lists BY_NAME
);
entry!(
    /// `POST /api/v1/org/oidc-providers`.
    OIDC_PROVIDER_CREATE,
    Post,
    "/api/v1/org/oidc-providers",
    Audit::Action("oidc_provider.create"),
    doc(
        "create_oidc_provider",
        "Adds an OIDC provider.",
        Some(schema::<NewOidcProvider>),
        &[Answer::json(201, "The provider.", schema::<OidcProvider>)]
    )
);
entry!(
    /// `GET /api/v1/org/oidc-providers/{provider}`.
    OIDC_PROVIDER,
    Get,
    "/api/v1/org/oidc-providers/{provider}",
    Audit::ReadNotRecorded,
    doc(
        "get_oidc_provider",
        "One OIDC provider.",
        None,
        &[Answer::json(200, "The provider.", schema::<OidcProvider>)]
    ),
    versioned
);
entry!(
    /// `PATCH /api/v1/org/oidc-providers/{provider}`.
    OIDC_PROVIDER_UPDATE,
    Patch,
    "/api/v1/org/oidc-providers/{provider}",
    Audit::Action("oidc_provider.update"),
    doc(
        "update_oidc_provider",
        "Changes an OIDC provider.",
        Some(schema::<OidcProviderPatch>),
        &[Answer::json(200, "The provider.", schema::<OidcProvider>)]
    ),
    versioned
);
entry!(
    /// `DELETE /api/v1/org/oidc-providers/{provider}`.
    OIDC_PROVIDER_DELETE,
    Delete,
    "/api/v1/org/oidc-providers/{provider}",
    Audit::Action("oidc_provider.delete"),
    doc(
        "delete_oidc_provider",
        "Deletes an OIDC provider; its subjects stay bound. `409 admins_would_lose_access` under `oidc_only`.",
        None,
        DELETED
    ),
    versioned
);
entry!(
    /// `POST /api/v1/org/oidc-providers/{provider}:test`.
    OIDC_PROVIDER_TEST,
    Post,
    "/api/v1/org/oidc-providers/{provider}:test",
    Audit::Action("oidc_provider.test"),
    doc(
        "test_oidc_provider",
        "Runs the provider's discovery and key-set fetch; changes nothing.",
        None,
        &[Answer::json(
            200,
            "Each check's outcome.",
            schema::<ProviderTest>
        )]
    )
);

entry!(
    /// `GET /api/v1/org/settings/{key}`.
    SETTING,
    Get,
    "/api/v1/org/settings/{key}",
    Audit::ReadNotRecorded,
    doc(
        "get_org_setting",
        "One organization setting; a key not on the list is `404`.",
        None,
        &[Answer::json(200, "The setting.", schema::<Setting>)]
    ),
    versioned
);
entry!(
    /// `PUT /api/v1/org/settings/{key}`. `cost_tags` must never be on its list of keys: that list is checked and
    /// recorded by `PUT /api/v1/org/cost-tags`.
    SETTING_PUT,
    Put,
    "/api/v1/org/settings/{key}",
    Audit::Action("org_setting.set"),
    doc(
        "set_org_setting",
        "Sets one organization setting; a `sign_in.methods` that leaves an admin no way in is `409`.",
        Some(schema::<SettingValue>),
        &[Answer::json(200, "The setting.", schema::<Setting>)]
    ),
    versioned
);

entry!(
    /// `GET /api/v1/org/mail`.
    MAIL,
    Get,
    "/api/v1/org/mail",
    Audit::ReadNotRecorded,
    doc(
        "get_org_mail",
        "The organization's mail server, without its password; `404` when none is set.",
        None,
        &[Answer::json(200, "The mail server.", schema::<MailServer>)]
    ),
    versioned
);
entry!(
    /// `PUT /api/v1/org/mail`.
    MAIL_PUT,
    Put,
    "/api/v1/org/mail",
    Audit::Action("org_mail.set"),
    doc(
        "set_org_mail",
        "Sets the organization's mail server, which sends invitation and reset emails; a console session only.",
        Some(schema::<NewMailServer>),
        &[Answer::json(200, "The mail server.", schema::<MailServer>)]
    ),
    versioned
);
entry!(
    /// `DELETE /api/v1/org/mail`.
    MAIL_DELETE,
    Delete,
    "/api/v1/org/mail",
    Audit::Action("org_mail.delete"),
    doc(
        "delete_org_mail",
        "Removes the organization's mail server and its password; invitations are links again. A console session only.",
        None,
        DELETED
    ),
    versioned
);
entry!(
    /// `POST /api/v1/org/mail:test`.
    MAIL_TEST,
    Post,
    "/api/v1/org/mail:test",
    Audit::Action("org_mail.test"),
    doc(
        "test_org_mail",
        "Sends a test email to the caller's own address; a console session only. A retry with the same \
         `Idempotency-Key` sends no second one: while the first is under way, or when its end was lost, it is \
         answered `failed` with `timeout`.",
        None,
        &[Answer::json(
            200,
            "What happened to the email.",
            schema::<EmailResult>
        )]
    ),
    console_session
);

/// The organization admin's entries.
pub(crate) fn entries() -> [&'static RouteEntry; 45] {
    [
        &OVERVIEW,
        &PEOPLE,
        &PERSON_ADD,
        &PERSON,
        &PERSON_UPDATE,
        &PERSON_DEACTIVATE,
        &PERSON_REACTIVATE,
        &PERSON_RESET,
        &PERSON_RESET_SECOND,
        &PERSON_REINVITE,
        &PERSON_OWNED,
        &PERSON_REVOKE_ALL,
        &TEAMS,
        &TEAM_CREATE,
        &TEAM,
        &TEAM_UPDATE,
        &TEAM_DELETE,
        &TEAM_MEMBERS,
        &TEAM_MEMBER_ADD,
        &TEAM_MEMBER_REMOVE,
        &SERVICE_PRINCIPALS,
        &SERVICE_PRINCIPAL_CREATE,
        &SERVICE_PRINCIPAL,
        &SERVICE_PRINCIPAL_UPDATE,
        &SERVICE_PRINCIPAL_DEACTIVATE,
        &SERVICE_PRINCIPAL_REACTIVATE,
        &SERVICE_PRINCIPAL_DELETE,
        &SERVICE_TOKENS,
        &SERVICE_TOKEN_CREATE,
        &SERVICE_TOKEN_DELETE,
        &TRUST_RULES,
        &TRUST_RULE_CREATE,
        &TRUST_RULE_DELETE,
        &OIDC_PROVIDERS,
        &OIDC_PROVIDER_CREATE,
        &OIDC_PROVIDER,
        &OIDC_PROVIDER_UPDATE,
        &OIDC_PROVIDER_DELETE,
        &OIDC_PROVIDER_TEST,
        &SETTING,
        &SETTING_PUT,
        &MAIL,
        &MAIL_PUT,
        &MAIL_DELETE,
        &MAIL_TEST,
    ]
}
