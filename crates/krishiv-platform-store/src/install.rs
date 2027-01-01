// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's identity in `install_settings`: the one organization's id (open edition), its region and its
//! cell (`tenancy.md` section 4 rule 7 and section 6 "Region"), and the key that signs an OIDC sign-in's `state`
//! ([`OIDC_STATE_KEY`]). `platformd init` writes each only when the table has none; a later run keeps what is there,
//! and a run that names another region or cell is refused with both values.

use uuid::Uuid;

use crate::{CrossOrgTx, StoreError};

/// The value `region` and `cell` take when the installer gives none.
pub const DEFAULT_LABEL: &str = "local";

/// The `install_settings` key of the key that signs an OIDC sign-in's `state` (the callback row): 32 random bytes
/// in unpadded base64url, drawn by the first `init` that finds none (an install from before it gets one from
/// `platformd init --no-link`) and never changed, so every `platformd` process of the install signs and checks with
/// the same key. Read by [`crate::Store::oidc_state_key`].
pub const OIDC_STATE_KEY: &str = "oidc.state_key";

/// The `install_settings` key of the key that marks `platformd`'s own copies of a volume's files, in
/// [`OIDC_STATE_KEY`]'s form: drawn by the first start that finds none and never changed, so a
/// copy whose answer was lost is known again after a restart. Read by [`volume_copy_key`].
pub const VOLUME_COPY_KEY: &str = "volumes.copy_key";

/// The `install_settings` key of the key product analytics hashes a principal and a session with
/// (HMAC-SHA256), in [`OIDC_STATE_KEY`]'s form: drawn by the first start that finds none and never changed, so
/// one actor keeps one hash across restarts and replicas. Read by [`analytics_actor_key`].
pub const ANALYTICS_ACTOR_KEY: &str = "analytics.actor_key";

/// The `install_settings` key that tells an install made by 0.2 or later from an older one: the `init` that draws the
/// organization's id writes `line`, so a new compute that names no engine takes the minor line of the shipped one.
/// An older install has no such row, and its new computes keep the setting `stable`. Read by [`new_computes_take_line`].
pub const NEW_COMPUTE_ENGINE: &str = "computes.new_engine";

/// [`NEW_COMPUTE_ENGINE`]'s one value.
const ENGINE_LINE: &str = "line";

/// Whether a new compute that names no engine takes the shipped engine's minor line ([`NEW_COMPUTE_ENGINE`]).
///
/// # Errors
/// The database.
pub async fn new_computes_take_line(conn: &mut sqlx::PgConnection) -> Result<bool, StoreError> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(NEW_COMPUTE_ENGINE)
            .fetch_optional(conn)
            .await?;
    Ok(stored.as_deref() == Some(ENGINE_LINE))
}

/// 32 random bytes in unpadded base64url, the candidate for a key none is stored of.
fn fresh_key() -> Result<String, StoreError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| StoreError::Schema(format!("no randomness for a key of the install: {e}")))?;
    use base64::Engine as _;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// What `init` keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallIdentity {
    /// The one organization's id: drawn by the first `init`, kept by every later run.
    pub org_id: Uuid,
    /// The install's region, a host-name label.
    pub region: String,
    /// The install's cell, a host-name label.
    pub cell: String,
}

/// Checks a region or cell: one RFC 1123 host-name label (lower case), and not reserved (`--` as the third and
/// fourth characters).
///
/// # Errors
/// [`StoreError::Refused`] naming the value and the rule.
pub fn check_label(what: &str, value: &str) -> Result<(), StoreError> {
    let bytes = value.as_bytes();
    let inner = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-';
    let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let ok = (1..=63).contains(&bytes.len())
        && bytes.iter().all(inner)
        && edge(bytes.first())
        && edge(bytes.last());
    if !ok {
        return Err(StoreError::Refused(format!(
            "{what} `{value}` is not a host-name label (1 to 63 of a-z, 0-9 and `-`, beginning and ending with a \
             letter or a digit)"
        )));
    }
    if bytes.get(2..4) == Some(b"--") {
        return Err(StoreError::Refused(format!(
            "{what} `{value}` is a reserved label (`--` as its third and fourth characters)"
        )));
    }
    Ok(())
}

/// Writes the install's identity where it has none and returns what is stored.
///
/// `new_org_id` is used only when no organization id is stored. `region` and `cell` are the installer's inputs:
/// `None` keeps what is stored, or writes [`DEFAULT_LABEL`] on the first run; a value that differs from a stored
/// one is refused; the caller then drops the transaction, so nothing of the run is kept.
///
/// # Errors
/// [`StoreError::Refused`] for a bad label or another value than the stored one; a database refusal otherwise.
pub async fn init_identity(
    tx: &mut CrossOrgTx,
    new_org_id: Uuid,
    region: Option<&str>,
    cell: Option<&str>,
) -> Result<InstallIdentity, StoreError> {
    for (what, value) in [("region", region), ("cell", cell)] {
        if let Some(value) = value {
            check_label(what, value)?;
        }
    }
    let org = keep(tx, "org_id", None, &new_org_id.to_string()).await?;
    let org_id = Uuid::parse_str(&org).map_err(|_| {
        StoreError::Schema(format!("install_settings org_id `{org}` is not a UUID"))
    })?;
    let region = keep(tx, "region", region, DEFAULT_LABEL).await?;
    let cell = keep(tx, "cell", cell, DEFAULT_LABEL).await?;
    keep(tx, OIDC_STATE_KEY, None, &fresh_key()?).await?;
    // Only by the run that drew the id: a later `init` of an older install leaves its default as it was.
    if org_id == new_org_id {
        keep(tx, NEW_COMPUTE_ENGINE, None, ENGINE_LINE).await?;
    }
    Ok(InstallIdentity {
        org_id,
        region,
        cell,
    })
}

/// The key of [`VOLUME_COPY_KEY`], drawn when the install has none. Two first starts at once get the same one.
///
/// # Errors
/// The database; [`StoreError::Schema`] for a stored value that is not 32 bytes of unpadded base64url.
pub async fn volume_copy_key(tx: &mut CrossOrgTx) -> Result<[u8; 32], StoreError> {
    let stored = keep(tx, VOLUME_COPY_KEY, None, &fresh_key()?).await?;
    decode_key(VOLUME_COPY_KEY, &stored)
}

/// The key of [`ANALYTICS_ACTOR_KEY`], drawn when the install has none. Two first starts at once get the same one.
///
/// # Errors
/// The database; [`StoreError::Schema`] for a stored value that is not 32 bytes of unpadded base64url.
pub async fn analytics_actor_key(tx: &mut CrossOrgTx) -> Result<[u8; 32], StoreError> {
    let stored = keep(tx, ANALYTICS_ACTOR_KEY, None, &fresh_key()?).await?;
    decode_key(ANALYTICS_ACTOR_KEY, &stored)
}

/// A stored key's bytes; the error names the setting, never its value.
pub(crate) fn decode_key(name: &str, value: &str) -> Result<[u8; 32], StoreError> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value.as_bytes())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .ok_or_else(|| {
            StoreError::Schema(format!(
                "install_settings {name} is not 32 bytes of base64url"
            ))
        })
}

/// Inserts `given` (or `default`) under `key` when no row is there, and returns the stored value; refuses a given
/// value that differs from a stored one.
async fn keep(
    tx: &mut CrossOrgTx,
    key: &str,
    given: Option<&str>,
    default: &str,
) -> Result<String, StoreError> {
    let candidate = given.unwrap_or(default);
    sqlx::query!(
        "INSERT INTO install_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
        key,
        candidate,
    )
    .execute(&mut **tx)
    .await?;
    let stored = sqlx::query_scalar!("SELECT value FROM install_settings WHERE key = $1", key)
        .fetch_one(&mut **tx)
        .await?;
    if let Some(given) = given
        && given != stored
    {
        return Err(StoreError::Refused(format!(
            "this install's {key} is `{stored}`; `init` was given `{given}`, and a stored {key} is never changed"
        )));
    }
    Ok(stored)
}

/// The kind of a one-use link `init` prints: `setup` creates the organization, `recover` one more
/// organization admin in the existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// `platformd init`: allowed only while the organization's row does not exist.
    Setup,
    /// `platformd init --recover`: allowed only once the organization's row exists.
    Recover,
}

impl LinkKind {
    /// The word `setup_links.kind` stores and `setup_link_redeem` answers.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Recover => "recover",
        }
    }
}

/// A link `init` made: the secret goes into the printed link once and is never stored (only its SHA-256 is).
/// `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq)]
pub struct NewLink {
    /// The secret, 32 random bytes in unpadded base64url (43 characters).
    pub secret: String,
    /// When the link stops working: one hour after it was made.
    pub expires_at: jiff::Timestamp,
}

impl std::fmt::Debug for NewLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewLink")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// How long a link works (section 2 rule 1).
pub const LINK_LIFETIME_SECONDS: i32 = 3_600;

/// The value `setup_links.hash` holds for a link's secret, and the argument of `setup_link_redeem`.
#[must_use]
pub fn link_hash(secret: &str) -> Vec<u8> {
    use sha2::Digest as _;
    sha2::Sha256::digest(secret.as_bytes()).to_vec()
}

/// Makes the one live link of the install for `org_id` (the id [`init_identity`] returned).
///
/// A `setup` link is refused once the organization's row exists, with or without an admin (that state is
/// `--recover`'s); a `recover` link is refused while it does not exist. On success every earlier row of
/// `setup_links` is deleted, expired or not, so the link the run prints is the only one that works.
///
/// # Errors
/// [`StoreError::Refused`] for the two refusals; [`StoreError::Schema`] when no randomness is to be had; a
/// database refusal otherwise.
pub async fn mint_link(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    kind: LinkKind,
) -> Result<NewLink, StoreError> {
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1) AS "exists!""#,
        org_id,
    )
    .fetch_one(&mut **tx)
    .await?;
    match (kind, exists) {
        (LinkKind::Setup, true) => {
            return Err(StoreError::Refused(format!(
                "organization {org_id} exists: `init` makes no second organization; run it again with \
                 `--recover` for a link that makes one more organization admin"
            )));
        }
        (LinkKind::Recover, false) => {
            return Err(StoreError::Refused(format!(
                "organization {org_id} does not exist yet: run it again without `--recover` for the setup link"
            )));
        }
        _ => {}
    }
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| StoreError::Schema(format!("no randomness for the link: {e}")))?;
    let secret = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    };
    sqlx::query!("DELETE FROM setup_links")
        .execute(&mut **tx)
        .await?;
    let expires = sqlx::query_scalar!(
        r#"INSERT INTO setup_links (hash, kind, expires_at)
           VALUES ($1, $2, clock_timestamp() + make_interval(secs => $3))
           RETURNING floor(extract(epoch FROM expires_at))::bigint AS "expires!""#,
        link_hash(&secret),
        kind.as_str(),
        f64::from(LINK_LIFETIME_SECONDS),
    )
    .fetch_one(&mut **tx)
    .await?;
    let expires_at = jiff::Timestamp::from_second(expires)
        .map_err(|e| StoreError::Schema(format!("setup_links.expires_at {expires}: {e}")))?;
    Ok(NewLink { secret, expires_at })
}

#[cfg(test)]
mod tests {
    use super::{NewLink, check_label};

    #[test]
    fn a_links_secret_is_not_in_debug() {
        let link = NewLink {
            secret: "hunter2".to_owned(),
            expires_at: jiff::Timestamp::UNIX_EPOCH,
        };
        assert_eq!(
            format!("{link:?}"),
            "NewLink { expires_at: 1970-01-01T00:00:00Z, .. }"
        );
    }

    #[test]
    fn labels() {
        for good in ["local", "eu-1", "e--1", "1eu", "a", &"a".repeat(63)] {
            assert!(check_label("region", good).is_ok(), "{good} refused");
        }
        for bad in [
            "",
            "eu-",
            "-eu",
            "-",
            "EU",
            "eu_1",
            "eu--1",
            "xn--abc",
            "eu.1",
            &"a".repeat(64),
        ] {
            assert!(check_label("region", bad).is_err(), "{bad} passed");
        }
    }
}
