// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's token signer, key-file form, and the mints that use it: the compute-internal token of a
//! compute's member (the internal-token row), the compute token and the two of a sandbox, an MCP access token
//! ([`Signer::mcp_token`]) and the notebook ticket.
//!
//! **The key.** One P-256 key in [`SIGNER_FILE`] beside the install authority's keys (the authority directory,
//! owner-only), written under a fresh name and put in place without replacing, as the authority's file is; a file
//! that is open to others, another version or not a key stops the start, never replaced. Its `kid` is the RFC 7638
//! thumbprint of its public key, so a `kid` names one key. Notes: RustCrypto `p256` signs (deterministic, RFC
//! 6979), the crate the authority already uses, not aws-lc-rs (no new dependency for the first key); the
//! first key is published `current` at once, since no verifier holds an older set; the file is not wrapped under the
//! install's root key, as the authority's is not until that key exists. How a key follows another is [`rotate`]'s.
//!
//! **The tokens** are compact JWS, `alg` `ES256`, `kid` in the header, `typ` `JWT`, the signature the two raw 32-byte
//! numbers. [`Signer::compute_internal_token`] is the compute manager's mint (here because the claims type lives with
//! the verifier's check): audience [`COMPUTE_INTERNAL_AUDIENCE`], kind `compute`, the member, workspace and
//! organisation, no workload (a compute a person or a job starts has none), [`COMPUTE_TOKEN_LIFE`].
//! [`Signer::compute_token`] is the mint of [`crate::compute_token`]'s route, over [`WorkspaceClaims`], for
//! [`WORKSPACE_TOKEN_LIFE`]; it cannot set a sandbox's claims. Those are [`Signer::sandbox_token`]'s, the only mint that
//! takes a [`SandboxIdentity`]: a notebook kernel's as its person, a job attempt's as the job's `run_as` principal. A
//! Git operation's sandbox has no workspace token: [`Signer::git_sandbox_token`] is a compute-internal one that names
//! the sandbox and no one else.
//! [`Signer::gateway_token`] is the mint for the AI gateway, over [`GatewayClaims`], for at most
//! [`WORKSPACE_TOKEN_LIFE`].
//! [`Signer::notebook_ticket`] signs what a browser or a client shows the notebook relay: audience
//! [`NOTEBOOK_RELAY_AUDIENCE`] alone, so no other listener takes it, and no `kind`, so it is no internal token.
//!
//! The statement assertion and the statement token (C-6) are [`statement`]'s.
//!
//! [`Signer::jwks`] is the `platform` key set as a JWKS document, what a member is given as its verification keys.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use krishiv_platform_api::internal::{
    Audience, COMPUTE_INTERNAL_AUDIENCE, InternalClaims, Profile,
};
use krishiv_platform_api::workspace_token::{
    GatewayClaims, KIND_SANDBOX, SandboxRun, Subject, WorkspaceClaims,
};
use krishiv_platform_types::{
    AgentCredentialId, ComputeId, McpClientId, PlatformId as _, Secret, WorkspaceId,
};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::authority::{
    AuthorityError, new_key, owner_only, remove_stale_temps, rename_noreplace, write_new_key,
};

pub mod rotate;
pub mod statement;

/// The signer's file in the authority directory.
pub const SIGNER_FILE: &str = "platform-signer.json";
/// The version of [`SIGNER_FILE`] this binary writes. It reads this one and the one before, which has no `next` and no
/// `previous`.
pub const SIGNER_VERSION: u32 = 2;
/// The issuer whose key this is (`signing_keys.issuer`), the `iss` of its tokens.
pub const PLATFORM_ISSUER: &str = "platform";
/// A compute-internal token's life (renewed at half).
pub const COMPUTE_TOKEN_LIFE: Duration = Duration::from_secs(10 * 60);
/// An MCP access token's life.
pub const MCP_TOKEN_LIFE: Duration = Duration::from_secs(15 * 60);
/// A compute token's life. It is neither renewed nor recalled: the holder asks for a new one, which is decided again,
/// so this is also how long one outlives its holder's `RUN`.
pub const WORKSPACE_TOKEN_LIFE: Duration = Duration::from_secs(15 * 60);
/// The page's statement token's life. Not renewed: the page mints again before the end, and each mint is decided
/// again.
pub const STATEMENT_TOKEN_LIFE: Duration = Duration::from_secs(10 * 60);
/// The only audience of a notebook ticket: the relay *(mine)*.
pub const NOTEBOOK_RELAY_AUDIENCE: &str = "krishiv-notebook-relay";
/// The internal token's caller kind of a compute's member.
pub const KIND_COMPUTE: &str = "compute";

const TEMP_PREFIX: &str = ".platform-signer.json.";

/// Who holds an MCP access token: a registered client a person signed in with, or an agent by one of its credentials.
/// As text and in the token it is the id alone, whose prefix names the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpHolder {
    /// A registered client.
    Client(McpClientId),
    /// An agent's credential.
    Agent(AgentCredentialId),
}

impl fmt::Display for McpHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(id) => id.fmt(f),
            Self::Agent(id) => id.fmt(f),
        }
    }
}

impl From<McpClientId> for McpHolder {
    fn from(id: McpClientId) -> Self {
        Self::Client(id)
    }
}

impl From<AgentCredentialId> for McpHolder {
    fn from(id: AgentCredentialId) -> Self {
        Self::Agent(id)
    }
}

/// For whom, where and to which client an MCP access token is issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpSubject {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace whose MCP address the token is good at.
    pub workspace_id: WorkspaceId,
    /// The principal it acts as.
    pub principal_id: Uuid,
    /// The client that holds it.
    pub client_id: McpHolder,
}

/// The claims of an MCP access token (RFC 9068's, without its `typ`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpClaims {
    /// [`PLATFORM_ISSUER`].
    pub iss: String,
    /// The workspace's MCP audience ([`mcp_audience`]).
    pub aud: String,
    /// The principal's id, bare UUID text as in the workspace tokens.
    pub sub: Uuid,
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The client.
    pub client_id: McpHolder,
    /// The token's id; the token is good while `mcp_token_ids` holds it.
    pub jti: String,
    /// When it was issued, unix seconds.
    pub iat: u64,
    /// When it ends, unix seconds.
    pub exp: u64,
}

/// The audience of a workspace's MCP address. Not the workspace's own, so neither token is good at the other's door.
#[must_use]
pub fn mcp_audience(workspace: WorkspaceId) -> String {
    format!("krishiv:ws:{workspace}:mcp")
}

/// What a notebook ticket says. The times are Unix seconds; [`Signer::notebook_ticket`] adds `iss`, `aud` and `jti`.
#[derive(Debug, Clone, Serialize)]
pub struct NotebookTicket<'a> {
    /// The person it was given to.
    #[serde(rename = "sub")]
    pub person_id: Uuid,
    /// The person's organisation.
    pub org_id: Uuid,
    /// The notebook's workspace.
    pub workspace_id: Uuid,
    /// The notebook's file; absent from a ticket for a Git copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
    /// The Git copy whose conflicts it lets its person read, in place of a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_copy_id: Option<Uuid>,
    /// `read`, `edit` or `run`.
    pub right: &'a str,
    /// The kernel a `run` ticket may use; absent from every other ticket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel_id: Option<Uuid>,
    /// The presence row's generation; an `edit` ticket's only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// `token` when a personal or CLI token asked for it, absent for a signed-in browser.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<&'a str>,
    /// When it was given.
    #[serde(rename = "iat")]
    pub issued_at: i64,
    /// When it ends.
    #[serde(rename = "exp")]
    pub expires_at: i64,
}

/// A [`NotebookTicket`] with the claims the signer adds.
#[derive(Serialize)]
struct TicketClaims<'a> {
    iss: &'a str,
    aud: &'a str,
    jti: Uuid,
    #[serde(flatten)]
    ticket: &'a NotebookTicket<'a>,
}

/// Every time is in Unix seconds. The first four fields are the key that signs.
#[derive(Serialize, Deserialize)]
struct SignerFile {
    version: u32,
    kid: String,
    key: String,
    not_before: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<NextEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<PreviousEntry>,
}

#[derive(Serialize, Deserialize)]
struct NextEntry {
    kid: String,
    key: String,
    not_before: u64,
    /// When the database was seen to hold it; absent until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    published_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct PreviousEntry {
    kid: String,
    /// SEC1 uncompressed, base64url.
    public_key: String,
    until: u64,
}

/// Who a sandbox's workspace token is for, and where it is good. Only [`Signer::sandbox_token`] takes one, so no
/// other mint can set a sandbox's claims.
#[derive(Debug, Clone)]
pub struct SandboxIdentity {
    subject: Subject,
    compute_id: Uuid,
    sandbox_id: Uuid,
    run: SandboxRun,
}

impl SandboxIdentity {
    /// The sandbox `sandbox_id` of compute `compute_id`, running `run` as `subject`: the kernel's person, or the job's
    /// `run_as` principal. The caller has decided that the principal may run there, at each renewal as at the start.
    #[must_use]
    pub fn new(subject: Subject, compute_id: Uuid, sandbox_id: Uuid, run: SandboxRun) -> Self {
        Self {
            subject,
            compute_id,
            sandbox_id,
            run,
        }
    }
}

/// A signed token and its end.
#[derive(Debug)]
pub struct Minted {
    /// The compact JWS.
    pub token: Secret,
    /// Its `exp`.
    pub expires_at: Timestamp,
}

/// `life`, shortened so that a token issued at `now` (in whole seconds, as its `iat`) ends no later than `ends_by`.
fn capped_life(life: Duration, now: SystemTime, ends_by: Option<Timestamp>) -> Duration {
    let Some(end) = ends_by else {
        return life;
    };
    let left = end
        .as_second()
        .saturating_sub(i64::try_from(unix_secs(now)).unwrap_or(i64::MAX));
    life.min(Duration::from_secs(u64::try_from(left).unwrap_or(0)))
}

/// A private key with its id.
#[derive(Clone)]
struct HeldKey {
    kid: String,
    key: SigningKey,
    not_before: SystemTime,
}

/// The key that signs after the current one.
#[derive(Clone)]
struct NextKey {
    held: HeldKey,
    published_at: Option<SystemTime>,
}

/// A key that signs no more, whose tokens pass until `until`. Its private half is gone.
#[derive(Clone)]
struct PreviousKey {
    kid: String,
    public_key: Vec<u8>,
    until: SystemTime,
}

/// The `platform` issuer's keys (see the module doc): the one that signs, with the next and the previous ones while a
/// rotation is under way. No key is ever in `Debug`.
#[derive(Clone)]
pub struct Signer {
    current: HeldKey,
    next: Option<NextKey>,
    previous: Vec<PreviousKey>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("kid", &self.current.kid)
            .finish_non_exhaustive()
    }
}

fn build_err(e: impl std::fmt::Display) -> AuthorityError {
    AuthorityError::Build(e.to_string())
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The public key's two coordinates, base64url.
fn coordinates(key: &VerifyingKey) -> Result<(String, String), AuthorityError> {
    let point = key.to_sec1_point(false);
    let (Some(x), Some(y)) = (point.x(), point.y()) else {
        return Err(build_err("the public key has no coordinates"));
    };
    Ok((URL_SAFE_NO_PAD.encode(x), URL_SAFE_NO_PAD.encode(y)))
}

/// The JWK (RFC 7517) of the verification key `kid`, its SEC1 public key given: `use` `sig`, `alg` `ES256`.
///
/// # Errors
/// [`AuthorityError::Build`] when `public_key` is no P-256 public key.
pub fn jwk(kid: &str, public_key: &[u8]) -> Result<Value, AuthorityError> {
    let key = VerifyingKey::from_sec1_bytes(public_key).map_err(build_err)?;
    key_jwk(kid, &key)
}

/// [`jwk`] of a decoded key.
pub(crate) fn key_jwk(kid: &str, key: &VerifyingKey) -> Result<Value, AuthorityError> {
    let (x, y) = coordinates(key)?;
    Ok(json!({
        "kty": "EC",
        "crv": "P-256",
        "x": x,
        "y": y,
        "kid": kid,
        "use": "sig",
        "alg": "ES256",
    }))
}

/// RFC 7638's thumbprint of the key: SHA-256 of its required members in lexical order, base64url.
fn thumbprint(key: &SigningKey) -> Result<String, AuthorityError> {
    let (x, y) = coordinates(key.verifying_key())?;
    let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())))
}

fn at(secs: u64) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

impl HeldKey {
    fn new(now: SystemTime) -> Result<Self, AuthorityError> {
        let key = new_key()?;
        Ok(Self {
            kid: thumbprint(&key)?,
            key,
            not_before: now,
        })
    }

    /// The key of a file's entry; the reason when it is not one.
    fn read(kid: String, pem: String, not_before: u64) -> Result<Self, &'static str> {
        let pem = Zeroizing::new(pem);
        let key = SigningKey::from_pkcs8_pem(&pem).map_err(|_| "signer key")?;
        if thumbprint(&key).map_err(|_| "signer key")? != kid {
            return Err("the kid is not its key's");
        }
        Ok(Self {
            kid,
            key,
            not_before: at(not_before).ok_or("not_before")?,
        })
    }

    fn pem(&self) -> Result<String, AuthorityError> {
        let pem = self.key.to_pkcs8_pem(LineEnding::LF).map_err(build_err)?;
        Ok(pem.as_str().to_owned())
    }

    fn public_key(&self) -> Vec<u8> {
        self.key.verifying_key().to_sec1_bytes().into_vec()
    }
}

/// `text` in a new owner-only temp file of `dir`, synced.
fn write_temp(dir: &Path, text: &[u8]) -> Result<PathBuf, AuthorityError> {
    let mut suffix = [0_u8; 8];
    getrandom::fill(&mut suffix).map_err(build_err)?;
    let temp = dir.join(format!("{TEMP_PREFIX}{}", u64::from_le_bytes(suffix)));
    let io_err = |source| AuthorityError::Io {
        path: temp.clone(),
        source,
    };
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io_err)?;
    let written = out.write_all(text).and_then(|()| out.sync_all());
    drop(out);
    if written.is_err() {
        let _removed = fs::remove_file(&temp);
    }
    written.map_err(io_err)?;
    Ok(temp)
}

/// The claims every compute-internal token has: `kind`, `sub` (the caller itself), where it runs and the registered
/// ones. No caller is named yet.
fn internal_claims(
    kind: &str,
    org: Uuid,
    workspace: Uuid,
    sub: Uuid,
    now: SystemTime,
    life: Duration,
) -> InternalClaims {
    let iat = unix_secs(now);
    let registered = [
        ("iss", Value::from(PLATFORM_ISSUER)),
        ("sub", Value::from(sub.to_string())),
        ("iat", Value::from(iat)),
        ("exp", Value::from(iat + life.as_secs())),
        ("jti", Value::from(Uuid::new_v4().to_string())),
    ];
    InternalClaims {
        aud: Audience::One(COMPUTE_INTERNAL_AUDIENCE.to_owned()),
        kind: kind.to_owned(),
        member_id: None,
        sandbox_id: None,
        workspace_id: workspace,
        org_id: org,
        profile: None,
        workload: None,
        person_id: None,
        statement_id: None,
        principal_id: None,
        other: registered
            .map(|(name, value)| (name.to_owned(), value))
            .into(),
    }
}

impl Signer {
    /// The signer in `dir` (the authority directory, which must be there and owner-only), made with a new key when
    /// there is none; `true` with a signer this call made.
    ///
    /// # Errors
    /// [`AuthorityError`] when the file cannot be made or read, is open to others, is another version, or its
    /// `kid` is not its key's. Never replaces a file that is there.
    pub fn load_or_create(dir: &Path, now: SystemTime) -> Result<(Self, bool), AuthorityError> {
        Self::load_or_create_with(dir, now, &rename_noreplace)
    }

    fn load_or_create_with(
        dir: &Path,
        now: SystemTime,
        rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    ) -> Result<(Self, bool), AuthorityError> {
        let io_err = |path: &Path| {
            let path = path.to_path_buf();
            move |source| AuthorityError::Io { path, source }
        };
        owner_only(dir, &fs::metadata(dir).map_err(io_err(dir))?)?;
        let file = dir.join(SIGNER_FILE);
        match Self::load(&file) {
            Err(AuthorityError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
            other => return other.map(|s| (s, false)),
        }
        // A start that ended between its temp file and the rename left a key that was never published.
        remove_stale_temps(dir, TEMP_PREFIX, now);
        let made = Self {
            current: HeldKey::new(now)?,
            next: None,
            previous: Vec::new(),
        };
        if write_new_key(dir, SIGNER_FILE, TEMP_PREFIX, &made.to_file()?, rename)? {
            return Ok((made, true));
        }
        // Another start made it first: theirs is the signer.
        Self::load(&file).map(|s| (s, false))
    }

    fn load(file: &Path) -> Result<Self, AuthorityError> {
        let corrupt = |reason: &str| AuthorityError::Corrupt {
            path: file.to_path_buf(),
            reason: reason.to_owned(),
        };
        let meta = fs::metadata(file).map_err(|source| AuthorityError::Io {
            path: file.to_path_buf(),
            source,
        })?;
        owner_only(file, &meta)?;
        let text = Zeroizing::new(fs::read(file).map_err(|source| AuthorityError::Io {
            path: file.to_path_buf(),
            source,
        })?);
        let read: SignerFile =
            serde_json::from_slice(&text).map_err(|_| corrupt("not a signer file"))?;
        if !(SIGNER_VERSION - 1..=SIGNER_VERSION).contains(&read.version) {
            return Err(corrupt(&format!(
                "version {} (this binary reads {} and {SIGNER_VERSION})",
                read.version,
                SIGNER_VERSION - 1
            )));
        }
        Self::from_file(read).map_err(corrupt)
    }

    /// The signer a file's fields name; the reason when they do not make one.
    fn from_file(read: SignerFile) -> Result<Self, &'static str> {
        let next = read
            .next
            .map(|next| {
                Ok::<_, &'static str>(NextKey {
                    held: HeldKey::read(next.kid, next.key, next.not_before)?,
                    published_at: next
                        .published_at
                        .map(|secs| at(secs).ok_or("published_at"))
                        .transpose()?,
                })
            })
            .transpose()?;
        let previous = read
            .previous
            .into_iter()
            .map(|old| {
                let public_key = URL_SAFE_NO_PAD
                    .decode(&old.public_key)
                    .ok()
                    .filter(|key| VerifyingKey::from_sec1_bytes(key).is_ok())
                    .ok_or("previous key")?;
                Ok(PreviousKey {
                    kid: old.kid,
                    public_key,
                    until: at(old.until).ok_or("until")?,
                })
            })
            .collect::<Result<_, &'static str>>()?;
        Ok(Self {
            current: HeldKey::read(read.kid, read.key, read.not_before)?,
            next,
            previous,
        })
    }

    /// The bytes of the signer's file.
    fn to_file(&self) -> Result<Zeroizing<Vec<u8>>, AuthorityError> {
        let next = self
            .next
            .as_ref()
            .map(|next| {
                Ok::<_, AuthorityError>(NextEntry {
                    kid: next.held.kid.clone(),
                    key: next.held.pem()?,
                    not_before: unix_secs(next.held.not_before),
                    published_at: next.published_at.map(unix_secs),
                })
            })
            .transpose()?;
        let file = SignerFile {
            version: SIGNER_VERSION,
            kid: self.current.kid.clone(),
            key: self.current.pem()?,
            not_before: unix_secs(self.current.not_before),
            next,
            previous: self
                .previous
                .iter()
                .map(|old| PreviousEntry {
                    kid: old.kid.clone(),
                    public_key: URL_SAFE_NO_PAD.encode(&old.public_key),
                    until: unix_secs(old.until),
                })
                .collect(),
        };
        serde_json::to_vec_pretty(&file)
            .map(Zeroizing::new)
            .map_err(build_err)
    }

    /// The id of the key that signs.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.current.kid
    }

    /// When the key that signs was made (`signing_keys.not_before`).
    #[must_use]
    pub fn not_before(&self) -> SystemTime {
        self.current.not_before
    }

    /// The public key of the key that signs, SEC1 uncompressed (`signing_keys.public_key`).
    #[must_use]
    pub fn public_key(&self) -> Vec<u8> {
        self.current.public_key()
    }

    /// The `platform` key set as a JWKS document (RFC 7517), each key `use` `sig`, `alg` `ES256`: the one that signs,
    /// then the next one and the previous ones, if any.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when a key cannot be encoded.
    pub fn jwks(&self) -> Result<String, AuthorityError> {
        let mut keys = vec![jwk(self.kid(), &self.public_key())?];
        if let Some(next) = &self.next {
            keys.push(jwk(&next.held.kid, &next.held.public_key())?);
        }
        for old in &self.previous {
            keys.push(jwk(&old.kid, &old.public_key)?);
        }
        Ok(json!({ "keys": keys }).to_string())
    }

    /// A compact JWS of `claims` under this key.
    fn sign(&self, claims: &Value) -> Result<String, AuthorityError> {
        self.sign_typed("JWT", claims)
    }

    /// [`Self::sign`] with the header's `typ` given: `JWT` for every token but the statement assertion's `at+jwt`.
    fn sign_typed(&self, typ: &str, claims: &Value) -> Result<String, AuthorityError> {
        let header = json!({ "alg": "ES256", "kid": self.current.kid, "typ": typ });
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature: Signature = self
            .current
            .key
            .try_sign(input.as_bytes())
            .map_err(build_err)?;
        Ok(format!(
            "{input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }

    /// The MCP access token `jti` of `subject`, issued at `now` for [`MCP_TOKEN_LIFE`], or until `ends_by` when
    /// that is sooner. The caller writes its live row.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn mcp_token(
        &self,
        subject: &McpSubject,
        jti: Uuid,
        now: SystemTime,
        ends_by: Option<Timestamp>,
    ) -> Result<Minted, AuthorityError> {
        let iat = unix_secs(now);
        let exp = iat + capped_life(MCP_TOKEN_LIFE, now, ends_by).as_secs();
        let claims = McpClaims {
            iss: PLATFORM_ISSUER.to_owned(),
            aud: mcp_audience(subject.workspace_id),
            sub: subject.principal_id,
            org_id: subject.org_id,
            workspace_id: subject.workspace_id.as_uuid(),
            client_id: subject.client_id,
            jti: jti.to_string(),
            iat,
            exp,
        };
        let token = self.sign(&serde_json::to_value(&claims).map_err(build_err)?)?;
        let expires_at = i64::try_from(exp)
            .map_err(build_err)
            .and_then(|s| Timestamp::from_second(s).map_err(build_err))?;
        Ok(Minted {
            token: Secret::new(token),
            expires_at,
        })
    }

    /// The compute-internal token of member `member` of a compute of workspace `workspace` in organisation `org`,
    /// issued at `now` for [`COMPUTE_TOKEN_LIFE`] (see the module doc). The claims are [`InternalClaims`], the type
    /// the compute-internal listener's check reads, plus `iss`, `sub` (the member), `iat`, `exp` and a fresh `jti`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn compute_internal_token(
        &self,
        org: Uuid,
        workspace: Uuid,
        member: Uuid,
        now: SystemTime,
    ) -> Result<String, AuthorityError> {
        let claims = InternalClaims {
            member_id: Some(member),
            ..internal_claims(
                KIND_COMPUTE,
                org,
                workspace,
                member,
                now,
                COMPUTE_TOKEN_LIFE,
            )
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
    }

    /// The compute-internal token of the sandbox `sandbox`, which runs one Git operation in workspace `workspace` of
    /// organisation `org`, issued at `now` for [`COMPUTE_TOKEN_LIFE`]. It names no person and no workload: it is good
    /// on the Git module's operation routes only, which know the operation by its sandbox.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn git_sandbox_token(
        &self,
        org: Uuid,
        workspace: Uuid,
        sandbox: Uuid,
        now: SystemTime,
    ) -> Result<String, AuthorityError> {
        let claims = InternalClaims {
            sandbox_id: Some(sandbox),
            profile: Some(Profile::Task.as_str().to_owned()),
            ..internal_claims(
                KIND_SANDBOX,
                org,
                workspace,
                sandbox,
                now,
                COMPUTE_TOKEN_LIFE,
            )
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
    }

    /// The workspace token of a sandbox, for the compute `identity` names: what a notebook kernel or a job's attempt
    /// asks the engine with. Issued at `now` for [`WORKSPACE_TOKEN_LIFE`]; the role is always `user`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn sandbox_token(
        &self,
        identity: SandboxIdentity,
        now: SystemTime,
    ) -> Result<Minted, AuthorityError> {
        let SandboxIdentity {
            subject,
            compute_id,
            sandbox_id,
            run,
        } = identity;
        self.workspace_token(
            &WorkspaceClaims::sandbox(subject, compute_id, sandbox_id, run),
            WORKSPACE_TOKEN_LIFE,
            now,
        )
    }

    /// The compute token of `subject` (section 3a rule 4): good at every compute of its workspace, issued at `now` for
    /// [`WORKSPACE_TOKEN_LIFE`], and never past `ends_by`, the end of the credential that asked for it (token exchange
    /// note [R 6]: a token made with a 15-minute exchange token does not outlive it). An `ends_by` at or before `now`
    /// gives a token that ends as it is issued.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn compute_token(
        &self,
        subject: Subject,
        now: SystemTime,
        ends_by: Option<Timestamp>,
    ) -> Result<Minted, AuthorityError> {
        self.workspace_token(
            &WorkspaceClaims::compute(subject),
            capped_life(WORKSPACE_TOKEN_LIFE, now, ends_by),
            now,
        )
    }

    /// The page's statement token of `subject` for `compute` (HQ2): that compute's own audience, issued at `now` for
    /// [`STATEMENT_TOKEN_LIFE`] and never past `ends_by`, as [`Signer::compute_token`]; role `user`, no `kind`,
    /// `profile` or `workload`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn statement_token(
        &self,
        subject: Subject,
        compute: ComputeId,
        now: SystemTime,
        ends_by: Option<Timestamp>,
    ) -> Result<Minted, AuthorityError> {
        self.workspace_token(
            &WorkspaceClaims::statement(subject, compute),
            capped_life(STATEMENT_TOKEN_LIFE, now, ends_by),
            now,
        )
    }

    /// The token of `claims` for the AI gateway, issued at `now` for `asked`, at most [`WORKSPACE_TOKEN_LIFE`].
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn gateway_token(
        &self,
        claims: &GatewayClaims,
        asked: Duration,
        now: SystemTime,
    ) -> Result<Minted, AuthorityError> {
        self.workspace_token(claims, asked.min(WORKSPACE_TOKEN_LIFE), now)
    }

    /// `claims` with `iss`, `iat`, `exp` (`life` after `now`) and a fresh `jti`, signed. Private: a caller names the
    /// kind it mints, and the kind sets the life.
    fn workspace_token(
        &self,
        claims: &impl Serialize,
        life: Duration,
        now: SystemTime,
    ) -> Result<Minted, AuthorityError> {
        let iat = unix_secs(now);
        let exp = iat + life.as_secs();
        let expires_at = i64::try_from(exp)
            .map_err(build_err)
            .and_then(|s| Timestamp::from_second(s).map_err(build_err))?;
        let mut claims = serde_json::to_value(claims).map_err(build_err)?;
        claims["iss"] = Value::from(PLATFORM_ISSUER);
        claims["iat"] = Value::from(iat);
        claims["exp"] = Value::from(exp);
        claims["jti"] = Value::from(Uuid::new_v4().to_string());
        Ok(Minted {
            token: Secret::new(self.sign(&claims)?),
            expires_at,
        })
    }
    /// The signed form of `ticket` (see the module doc), each with a fresh `jti`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn notebook_ticket(&self, ticket: &NotebookTicket<'_>) -> Result<String, AuthorityError> {
        let claims = TicketClaims {
            iss: PLATFORM_ISSUER,
            aud: NOTEBOOK_RELAY_AUDIENCE,
            jti: Uuid::new_v4(),
            ticket,
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
    }
}
