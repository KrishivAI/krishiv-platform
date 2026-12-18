// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Redeeming the setup or recover link of `platformd init` (D 7; `tenancy.md` section 4 rule 7).
//!
//! The request is public and runs as the application role. It reads the open edition's one organization id from
//! `install_settings` ([`Store::install_identity`]), sets it, and in **one transaction** redeems the link through
//! `setup_link_redeem` and does what the link's kind says:
//! - `setup`: the organization's row with that id, its first workspace `default`, and the first person, who is
//!   organization admin and admin (and member) of `default`;
//! - `recover`: one more person, organization admin of the existing organization, and admin (and member) of
//!   `default` if that workspace exists; nothing else.
//!
//! Either person has a password and no second step: their enrolment window opens for 24 hours (section 6a rule
//! 1). Any failure rolls the whole transaction back, so the link stays unused. The session the answer opens and
//! the audit record are the handler's, in the same transaction ([`Redeemed::tx`]). For `setup` the handler also
//! asks the [`SetupCompute`] it was given (`platformd`'s compute manager) to make the compute `default` in that
//! transaction (`computes.md` section 10, "The `default` compute").

use std::fmt;

use krishiv_platform_store::install::{InstallIdentity, link_hash};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::ApiError;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::names::{name_key, nfc};
use uuid::Uuid;

use crate::auth::{SetupLink, SetupLinkKind};
use crate::credential::{CredentialError, password};

/// The name of the first workspace (F 20).
pub const DEFAULT_WORKSPACE: &str = "default";

/// How long the enrolment window that the link's code opens lasts (section 6a rule 1), in hours.
pub const ENROL_WINDOW_HOURS: i32 = 24;

/// What the request asks for, after its fields were checked for form. `Debug` shows no field: the code and the
/// password are secrets, the rest is the person's.
pub struct SetupRequest<'a> {
    /// The link's one-use code.
    pub code: &'a str,
    /// The organization's name: required by a `setup` link, refused by a `recover` link.
    pub organization: Option<&'a str>,
    /// The person's name.
    pub name: &'a str,
    /// The person's address.
    pub email: &'a str,
    /// The person's password.
    pub password: &'a str,
}

impl fmt::Debug for SetupRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupRequest").finish_non_exhaustive()
    }
}

/// Which kind of link was redeemed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redemption {
    /// The organization, `default` and the first person were made.
    Setup,
    /// One more organization admin was made in the existing organization.
    Recover,
}

/// A redeemed link, its transaction still open: the caller opens the session and writes the audit record in it,
/// then commits.
#[derive(Debug)]
pub struct Redeemed {
    /// The open transaction, scoped to the organization (and to `default` when it exists).
    pub tx: TenantTx,
    /// The link's kind.
    pub kind: Redemption,
    /// The organization.
    pub org_id: Uuid,
    /// The person made.
    pub principal_id: Uuid,
    /// `default`, when it exists.
    pub workspace_id: Option<Uuid>,
    /// The person's name as stored (trimmed, NFC).
    pub name: String,
    /// The organization's name as stored, when this redemption made the organization.
    pub organization: Option<String>,
}

/// What a `setup` redemption also makes in its transaction: the compute `default` of the workspace `default`, owned by
/// the first person (`computes.md` section 10, "The `default` compute"). This crate does not depend on the compute
/// manager; `platformd` gives one ([`crate::routes::AuthApi::with_setup_compute`]).
pub trait SetupCompute: Send + Sync + fmt::Debug {
    /// Makes the compute in `tx` (scoped to `workspace_id`), owned by `owner`. An error rolls setup back as a
    /// whole: the link stays unused.
    fn make<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org_id: Uuid,
        workspace_id: Uuid,
        owner: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>>;
}

/// Why a redemption made nothing.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// No `init` ran, or the code is unknown, used or expired: one answer for all (the code is the secret).
    #[error("the setup link is unknown, used or expired")]
    LinkInvalid,
    /// A `setup` link without the organization's name.
    #[error("a setup link needs the organization's name")]
    OrganizationNameMissing,
    /// A `recover` link with an organization's name: it makes no organization.
    #[error("a recover link makes no organization, so it takes no organization name")]
    OrganizationNameNotExpected,
    /// A name or address that is empty or too long: the request's field and the problem.
    #[error("{problem}")]
    Invalid {
        /// The request's field: `name`, `organization` or `email`.
        field: &'static str,
        /// What is wrong with it.
        problem: String,
    },
    /// The address is a person's who is not deactivated (D 6).
    #[error("the address is already a person's")]
    AddressTaken,
    /// The password is refused (its length).
    #[error("the password is refused: {0}")]
    Password(String),
    /// argon2 or the hashing slot failed: ours, not the request's.
    #[error("the password could not be hashed: {0}")]
    Hash(CredentialError),
    /// A link whose kind does not match the organization's state (a `setup` link once the organization exists, or
    /// a `recover` link before it does): `init` refuses to make either, so this is a race or a damaged install.
    #[error("the link does not fit the organization's state: {}", .0.as_str())]
    Conflict(Cause),
    /// The store refused.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for SetupError {
    fn from(e: sqlx::Error) -> Self {
        let unique = e
            .as_database_error()
            .filter(|d| d.code().as_deref() == Some("23505"))
            .and_then(|d| d.constraint().map(str::to_owned));
        match unique.as_deref() {
            Some("principals_live_email") => Self::AddressTaken,
            _ => Self::Store(StoreError::Database(e)),
        }
    }
}

/// The longest organization, workspace or person name, in characters.
pub const MAX_NAME_CHARS: usize = 255;

/// The longest address, in bytes (RFC 5321's path limit).
pub const MAX_EMAIL_BYTES: usize = 254;

fn checked_name(what: &'static str, name: &str) -> Result<String, SetupError> {
    valid_name(what, name).map_err(|problem| SetupError::Invalid {
        field: what,
        problem,
    })
}

/// A name trimmed and in NFC; the refusal's text when it is empty, longer than [`MAX_NAME_CHARS`] or holds a
/// control character. The length is the trimmed name's as sent, before NFC: the API document's `maxLength` counts
/// those characters, and NFC lengthens some (U+0958 becomes two), so a name the schema admits is never refused for
/// its length. NFC creates and removes no control character.
pub(crate) fn valid_name(what: &str, name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    let chars = trimmed.chars().count();
    let name = nfc(trimmed);
    if chars == 0 || chars > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!(
            "{what} is 1 to {MAX_NAME_CHARS} characters without control characters"
        ));
    }
    Ok(name)
}

fn checked_email(email: &str) -> Result<(String, String), SetupError> {
    valid_email(email).map_err(|problem| SetupError::Invalid {
        field: "email",
        problem,
    })
}

/// An address trimmed and in NFC with its `email_key`; the refusal's text when it is longer than
/// [`MAX_EMAIL_BYTES`], has no `@` between characters, or holds a space or control character.
pub(crate) fn valid_email(email: &str) -> Result<(String, String), String> {
    let email = nfc(email.trim());
    let at = email.find('@');
    let ok = email.len() <= MAX_EMAIL_BYTES
        && at.is_some_and(|i| i > 0 && i + 1 < email.len())
        && !email.chars().any(|c| c.is_whitespace() || c.is_control());
    if !ok {
        return Err(format!(
            "email is an address of at most {MAX_EMAIL_BYTES} bytes"
        ));
    }
    // The one-address rule compares one key (section 2 rule 3, D 6).
    let key = krishiv_platform_types::names::email_key(&email);
    Ok((email, key))
}

/// A workspace's `endpoint_label`: 26 characters of the lower-case base32 alphabet, safe in a host name, drawn
/// at random (never the id; `tenancy.md` section 2 rule 2).
fn endpoint_label() -> Result<String, SetupError> {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bytes = [0_u8; 26];
    getrandom::fill(&mut bytes)
        .map_err(|e| SetupError::Store(StoreError::Schema(format!("no randomness: {e}"))))?;
    Ok(bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b & 31)]))
        .collect())
}

/// `GET /api/v1/auth/setup/{code}`: the live link's kind and end, for the page shown before the form is sent;
/// `host` and `version` are the serving `platformd`'s. `None` for an unknown, used or expired code, and before any
/// `init` ran: one answer for all (the code is the secret). The link is not marked used.
///
/// # Errors
/// A store refusal.
pub async fn peek(
    store: &Store,
    code: &str,
    host: &str,
    version: &str,
) -> Result<Option<SetupLink>, StoreError> {
    let Some(identity) = store.install_identity().await? else {
        return Ok(None);
    };
    let mut tx = store.organization(identity.org_id).await?;
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT kind, to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
         FROM setup_link_peek($1)",
    )
    .bind(link_hash(code))
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some((kind, expires_at)) = row else {
        return Ok(None);
    };
    let kind = match kind.as_str() {
        "setup" => SetupLinkKind::Setup,
        "recover" => SetupLinkKind::Recover,
        other => {
            return Err(StoreError::Schema(format!(
                "setup_links.kind holds {other:?}"
            )));
        }
    };
    Ok(Some(SetupLink {
        kind,
        host: host.to_owned(),
        version: version.to_owned(),
        expires_at,
    }))
}

/// Redeems the link and makes what its kind says, in one transaction left open in the answer.
///
/// # Errors
/// [`SetupError`]: every refusal leaves the link unused (the transaction is dropped, so rolled back).
pub async fn redeem(store: &Store, request: &SetupRequest<'_>) -> Result<Redeemed, SetupError> {
    let name = checked_name("name", request.name)?;
    let (email, email_key) = checked_email(request.email)?;
    let organization = request
        .organization
        .map(|o| checked_name("organization", o))
        .transpose()?;
    password::check_new(request.password).map_err(|e| SetupError::Password(e.to_string()))?;
    // A live link first, so an anonymous call with any code costs no argon2 run and no slot of the hashing
    // semaphore; the redemption inside the transaction stays the proof.
    if peek(store, request.code, "", "").await?.is_none() {
        return Err(SetupError::LinkInvalid);
    }
    // Hashed before the transaction opens: argon2 is slow by design and holds no lock.
    let phc = password::hash_in_slot(request.password)
        .await
        .map_err(SetupError::Hash)?;
    let Some(identity) = store.install_identity().await? else {
        return Err(SetupError::LinkInvalid);
    };
    let org_id = identity.org_id;

    // Where the transaction is scoped: `default`'s workspace when it exists or is about to, so its member and role
    // rows pass their policies; the organization's own tables are seen from a workspace transaction too.
    let (org_exists, default_ws) = {
        let mut peek = store.organization(org_id).await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
                .bind(org_id)
                .fetch_one(&mut *peek)
                .await?;
        let ws: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM workspaces WHERE name_key = $1 AND deleted_at IS NULL",
        )
        .bind(name_key(DEFAULT_WORKSPACE))
        .fetch_optional(&mut *peek)
        .await?;
        peek.rollback().await?;
        (exists, ws)
    };
    let workspace_id = if org_exists {
        default_ws
    } else {
        Some(Uuid::new_v4())
    };
    let mut tx = match workspace_id {
        Some(ws) => store.workspace(org_id, ws).await?,
        None => store.organization(org_id).await?,
    };

    let kind: Option<String> = sqlx::query_scalar("SELECT setup_link_redeem($1)")
        .bind(link_hash(request.code))
        .fetch_one(&mut *tx)
        .await?;
    let kind = match kind.as_deref() {
        Some("setup") => Redemption::Setup,
        Some("recover") => Redemption::Recover,
        _ => return Err(SetupError::LinkInvalid),
    };
    match (kind, org_exists, &organization) {
        (Redemption::Setup, true, _) => {
            return Err(SetupError::Conflict(
                Cause::new("organization ")
                    .plain(&org_id.to_string())
                    .words(" exists already"),
            ));
        }
        (Redemption::Recover, false, _) => {
            return Err(SetupError::Conflict(
                Cause::new("organization ")
                    .plain(&org_id.to_string())
                    .words(" does not exist yet"),
            ));
        }
        (Redemption::Setup, false, None) => return Err(SetupError::OrganizationNameMissing),
        (Redemption::Recover, true, Some(_)) => {
            return Err(SetupError::OrganizationNameNotExpected);
        }
        _ => {}
    }

    if let (Redemption::Setup, Some(org_name), Some(ws)) = (kind, &organization, workspace_id) {
        make_organization(&mut tx, &identity, org_name, ws).await?;
    }
    let principal_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state, enrol_until) \
         VALUES ($1, $2, 'person', $3, $4, $5, $6, 'active', \
                 clock_timestamp() + make_interval(hours => $7))",
    )
    .bind(org_id)
    .bind(principal_id)
    .bind(&name)
    .bind(name_key(&name))
    .bind(&email)
    .bind(&email_key)
    .bind(ENROL_WINDOW_HOURS)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) VALUES ($1, $2, $3, 'password', $4)",
    )
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(principal_id)
    .bind(phc.as_bytes())
    .execute(&mut *tx)
    .await?;
    // The person binds themself: no other principal exists to name (`bound_by`, `added_by` have no key).
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org_id)
    .bind(principal_id)
    .execute(&mut *tx)
    .await?;
    if let Some(ws) = workspace_id {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org_id)
        .bind(ws)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $3)",
        )
        .bind(org_id)
        .bind(ws)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
    }
    Ok(Redeemed {
        tx,
        kind,
        org_id,
        principal_id,
        workspace_id,
        name,
        organization,
    })
}

/// The organization's row with the install's id, cell and region, and `default` with a fresh endpoint label.
async fn make_organization(
    tx: &mut TenantTx,
    identity: &InstallIdentity,
    name: &str,
    workspace_id: Uuid,
) -> Result<(), SetupError> {
    sqlx::query("INSERT INTO organizations (id, name, name_key, cell) VALUES ($1, $2, $3, $4)")
        .bind(identity.org_id)
        .bind(name)
        .bind(name_key(name))
        .bind(&identity.cell)
        .execute(&mut **tx)
        .await?;
    let label = endpoint_label()?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ($1, $2)")
        .bind(&identity.region)
        .bind(&label)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, $3, $4, $5, $6, 'active')",
    )
    .bind(identity.org_id)
    .bind(workspace_id)
    .bind(DEFAULT_WORKSPACE)
    .bind(name_key(DEFAULT_WORKSPACE))
    .bind(&label)
    .bind(&identity.region)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MAX_NAME_CHARS, SetupRequest, valid_name};

    #[test]
    fn a_name_counts_its_characters_before_nfc() -> Result<(), String> {
        // U+0958 is a composition exclusion: NFC makes it two characters.
        let at_limit = "\u{958}".repeat(MAX_NAME_CHARS);
        let stored = valid_name("name", &at_limit)?;
        assert_eq!(stored.chars().count(), 2 * MAX_NAME_CHARS);
        assert!(valid_name("name", &"\u{958}".repeat(MAX_NAME_CHARS + 1)).is_err());
        let one_in = format!("{}\u{958}", "a".repeat(MAX_NAME_CHARS - 1));
        assert!(valid_name("name", &one_in).is_ok());
        assert!(valid_name("name", &format!("  {at_limit}  ")).is_ok());
        assert!(valid_name("name", "   ").is_err());
        assert!(valid_name("name", "a\u{7}b").is_err());
        Ok(())
    }

    #[test]
    fn a_request_shows_nothing_in_debug() {
        let request = SetupRequest {
            code: "hunter2",
            organization: Some("o"),
            name: "n",
            email: "e",
            password: "hunter3",
        };
        assert_eq!(format!("{request:?}"), "SetupRequest { .. }");
    }
}
