// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ticket a page shows the relay, and the check of it.
//!
//! `platformd` signs a ticket for one person, one notebook and one right, for 60 seconds. The relay checks the signature
//! and every claim itself, so it asks nobody on a request, and a ticket that was changed or made for another service is
//! worth nothing. The keys come from `platformd`, the program loads them: [`TicketKeys::replace`].

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;
use tokio::sync::Notify;
use uuid::Uuid;

/// The audience of a relay ticket. A token for any other one is refused.
pub const TICKET_AUDIENCE: &str = "krishiv-notebook-relay";

/// The issuer of every ticket.
const ISSUER: &str = "platform";

/// The longest life a ticket may have.
const MAX_LIFE: Duration = Duration::from_secs(60);

/// How far the clocks of the two programs may differ.
const SKEW: Duration = Duration::from_secs(60);

/// The bytes a ticket may have. A real one has under 1 KiB.
const MAX_TICKET_BYTES: usize = 4 * 1024;

/// A ticket as it was presented. It is a credential, so it is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Presented(String);

impl Presented {
    /// The ticket's text, for `platformd`, which checks it again.
    #[must_use]
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Presented {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Presented(..)")
    }
}

/// What a checked ticket allows. Only [`TicketKeys::verify`] makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Ticket {
    /// The text it was checked from.
    pub presented: Presented,
    /// The ticket's own id.
    pub id: Uuid,
    /// The person it was given to.
    pub person: Uuid,
    /// The person's organisation.
    pub org: Uuid,
    /// The notebook's workspace.
    pub workspace: Uuid,
    /// What it is for.
    pub subject: Subject,
    /// What it allows.
    pub right: Right,
    /// The kernel a run ticket may use; `None` for a SQL cell's output and for every other right.
    pub kernel: Option<Uuid>,
    /// The generation of the person's hold on the notebook: an edit ticket has one, no other does.
    pub generation: Option<i64>,
    /// A personal or CLI token asked for it, not a signed-in browser.
    pub by_token: bool,
    /// When it ends.
    pub expires: SystemTime,
}

/// What a ticket is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    /// A notebook file.
    File(Uuid),
    /// A person's Git copy, whose conflicts they read.
    GitCopy(Uuid),
}

/// What a ticket allows. Each right is its own: an edit ticket writes no output, and a run ticket saves nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Right {
    /// Read the notebook, and read and clear the person's own outputs.
    Read,
    /// Also save it.
    Edit,
    /// Also run cells.
    Run,
}

/// Why a ticket is refused. It names the rule and never quotes the ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TicketError {
    /// No key is loaded: none yet, or the last ones became too old. No ticket can be checked.
    #[error("no signing key is loaded")]
    NoKeys,
    /// Not a signed token of the one form that is taken.
    #[error("not an ES256 token")]
    Form,
    /// Signed with a key that is not loaded. A reload is asked for: [`TicketKeys::reload_wanted`].
    #[error("signed with an unknown key")]
    UnknownKey,
    /// The signature does not fit.
    #[error("the signature does not fit")]
    Signature,
    /// For another service, or from another issuer.
    #[error("not a ticket for the relay")]
    Audience,
    /// Ended, not valid yet, or given for longer than a ticket lives.
    #[error("outside its time")]
    Time,
    /// A claim is missing, has another type, or does not go with another one.
    #[error("the claims do not fit together")]
    Claims,
}

/// The public keys `platformd` signs with, as its key list gives them (a JWK set).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct KeyList {
    /// The keys.
    pub keys: Vec<ListedKey>,
}

/// One key of a [`KeyList`].
#[derive(Clone, Debug, Deserialize)]
pub struct ListedKey {
    /// The key's id.
    pub kid: String,
    /// `EC`.
    pub kty: String,
    /// `P-256`.
    #[serde(default)]
    pub crv: String,
    /// The point's x, in base64url.
    #[serde(default)]
    pub x: String,
    /// The point's y, in base64url.
    #[serde(default)]
    pub y: String,
    /// `ES256`, if it is there.
    #[serde(default)]
    pub alg: Option<String>,
    /// `sig`, if it is there.
    #[serde(default, rename = "use")]
    pub usage: Option<String>,
}

impl ListedKey {
    fn key(&self) -> Option<VerifyingKey> {
        let fits = self.kty == "EC"
            && self.crv == "P-256"
            && self.alg.as_deref().is_none_or(|a| a == "ES256")
            && self.usage.as_deref().is_none_or(|u| u == "sig");
        let x = URL_SAFE_NO_PAD.decode(&self.x).ok()?;
        let y = URL_SAFE_NO_PAD.decode(&self.y).ok()?;
        if !fits || x.len() != 32 || y.len() != 32 {
            return None;
        }
        // SEC 1: 4 is the mark of an uncompressed point.
        let point: Vec<u8> = std::iter::once(4).chain(x).chain(y).collect();
        VerifyingKey::from_sec1_bytes(&point).ok()
    }
}

/// The loaded keys, shared by every request.
#[derive(Default)]
pub struct TicketKeys {
    keys: RwLock<BTreeMap<String, VerifyingKey>>,
    wanted: Notify,
}

impl fmt::Debug for TicketKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys = self.keys.read().unwrap_or_else(PoisonError::into_inner);
        f.debug_list().entries(keys.keys()).finish()
    }
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    crit: Option<serde_json::Value>,
}

/// Only the claims that say who the token is for, read first so that another service's token is told apart from a
/// damaged ticket.
#[derive(Deserialize)]
struct Addressed {
    iss: String,
    aud: String,
}

/// A claim this release does not know is let through: one that narrows a ticket needs a new audience.
#[derive(Deserialize)]
struct Claims {
    jti: Uuid,
    sub: Uuid,
    org_id: Uuid,
    workspace_id: Uuid,
    #[serde(default)]
    file_id: Option<Uuid>,
    #[serde(default)]
    git_copy_id: Option<Uuid>,
    right: Right,
    #[serde(default)]
    kernel_id: Option<Uuid>,
    #[serde(default)]
    generation: Option<i64>,
    #[serde(default)]
    client: Option<String>,
    iat: u64,
    exp: u64,
    #[serde(default)]
    nbf: Option<u64>,
}

impl TicketKeys {
    /// No keys: every ticket is refused with [`TicketError::NoKeys`] until [`TicketKeys::replace`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes `list` in place of every key there was, and answers the ids of the keys it cannot use.
    pub fn replace(&self, list: &KeyList) -> Vec<String> {
        let mut keys = BTreeMap::new();
        let mut unusable = Vec::new();
        for listed in &list.keys {
            match listed.key() {
                Some(key) => {
                    keys.insert(listed.kid.clone(), key);
                }
                None => unusable.push(listed.kid.clone()),
            }
        }
        *self.keys.write().unwrap_or_else(PoisonError::into_inner) = keys;
        unusable
    }

    /// Waits until a ticket named a key that is not loaded. Anybody can send such a ticket, so the program that loads
    /// the keys keeps a pause between two loads.
    pub async fn reload_wanted(&self) {
        self.wanted.notified().await;
    }

    /// Checks a ticket at the time `now`.
    ///
    /// # Errors
    /// [`TicketError`]; nothing of the ticket may be used then.
    pub fn verify(&self, token: &str, now: SystemTime) -> Result<Ticket, TicketError> {
        if token.len() > MAX_TICKET_BYTES {
            return Err(TicketError::Form);
        }
        let (signed, signature) = token.rsplit_once('.').ok_or(TicketError::Form)?;
        let (header, claims) = signed.split_once('.').ok_or(TicketError::Form)?;
        if claims.contains('.') {
            return Err(TicketError::Form);
        }
        let header: Header = part(header).ok_or(TicketError::Form)?;
        let typ_fits = header.typ.as_deref().is_none_or(|t| t == "JWT");
        if header.alg != "ES256" || !typ_fits || header.crit.is_some() {
            return Err(TicketError::Form);
        }
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .ok()
            .and_then(|s| Signature::from_slice(&s).ok())
            .ok_or(TicketError::Form)?;
        self.key(&header.kid)?
            .verify(signed.as_bytes(), &signature)
            .map_err(|_| TicketError::Signature)?;

        let to: Addressed = part(claims).ok_or(TicketError::Audience)?;
        if to.iss != ISSUER || to.aud != TICKET_AUDIENCE {
            return Err(TicketError::Audience);
        }
        let claims: Claims = part(claims).ok_or(TicketError::Claims)?;
        claims.checked(token, now)
    }

    fn key(&self, kid: &str) -> Result<VerifyingKey, TicketError> {
        let keys = self.keys.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(key) = keys.get(kid) {
            return Ok(*key);
        }
        self.wanted.notify_one();
        Err(if keys.is_empty() {
            TicketError::NoKeys
        } else {
            TicketError::UnknownKey
        })
    }
}

/// One part of a token as JSON. A field that comes twice is refused by the struct it is read into.
fn part<T: for<'de> Deserialize<'de>>(text: &str) -> Option<T> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    // A JSON list would also fill a struct.
    (bytes.first() == Some(&b'{')).then_some(())?;
    serde_json::from_slice(&bytes).ok()
}

impl Claims {
    fn checked(self, token: &str, now: SystemTime) -> Result<Ticket, TicketError> {
        let now = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| TicketError::Time)?
            .as_secs();
        let life = self.exp.checked_sub(self.iat).ok_or(TicketError::Time)?;
        let latest_start = now.saturating_add(SKEW.as_secs());
        if life > MAX_LIFE.as_secs()
            || self.exp.saturating_add(SKEW.as_secs()) <= now
            || self.iat > latest_start
            || self.nbf.is_some_and(|nbf| nbf > latest_start)
        {
            return Err(TicketError::Time);
        }
        let subject = match (self.file_id, self.git_copy_id) {
            (Some(file), None) => Subject::File(file),
            (None, Some(copy)) => Subject::GitCopy(copy),
            _ => return Err(TicketError::Claims),
        };
        let by_token = match self.client.as_deref() {
            None => false,
            Some("token") => true,
            Some(_) => return Err(TicketError::Claims),
        };
        if self.generation.is_some() != (self.right == Right::Edit)
            || (self.kernel_id.is_some() && self.right != Right::Run)
        {
            return Err(TicketError::Claims);
        }
        Ok(Ticket {
            presented: Presented(token.to_owned()),
            id: self.jti,
            person: self.sub,
            org: self.org_id,
            workspace: self.workspace_id,
            subject,
            right: self.right,
            kernel: self.kernel_id,
            generation: self.generation,
            by_token,
            expires: UNIX_EPOCH
                .checked_add(Duration::from_secs(self.exp))
                .ok_or(TicketError::Time)?,
        })
    }
}
