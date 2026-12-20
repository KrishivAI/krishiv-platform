// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's token signer, key-file form, and the mints that use it: the compute-internal token of a
//! compute's member (the internal-token row), a person's MCP access token ([`Signer::mcp_token`]) and the notebook ticket.
//!
//! **The key.** One P-256 key in [`SIGNER_FILE`] beside the install authority's keys (the authority directory,
//! owner-only), written under a fresh name and put in place without replacing, as the authority's file is; a file
//! that is open to others, another version or not a key stops the start, never replaced. Its `kid` is the RFC 7638
//! thumbprint of its public key, so a `kid` names one key. Notes: RustCrypto `p256` signs (deterministic, RFC
//! 6979), the crate the authority already uses, not aws-lc-rs (no new dependency for the first key); there is
//! **one** key and no rotation yet: the first key is published `current` at once, since no verifier holds an older
//! set; the file is not wrapped under the install's root key, as the authority's is not until that key exists.
//!
//! **The tokens** are compact JWS, `alg` `ES256`, `kid` in the header, `typ` `JWT`, the signature the two raw 32-byte
//! numbers. [`Signer::compute_internal_token`] is the compute manager's mint (here because the claims type lives with
//! the verifier's check): audience [`COMPUTE_INTERNAL_AUDIENCE`], kind `compute`, the member, workspace and
//! organisation, no workload (a compute a person or a job starts has none), [`COMPUTE_TOKEN_LIFE`].
//! [`Signer::notebook_ticket`] signs what a browser or a client shows the notebook relay: audience
//! [`NOTEBOOK_RELAY_AUDIENCE`] alone, so no other listener takes it, and no `kind`, so it is no internal token.
//!
//! [`Signer::jwks`] is the `platform` key set as a JWKS document, what a member is given as its verification keys.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::{Audience, COMPUTE_INTERNAL_AUDIENCE, InternalClaims};
use krishiv_platform_types::{McpClientId, PlatformId as _, WorkspaceId};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::authority::{
    AuthorityError, new_key, owner_only, remove_stale_temps, rename_noreplace, write_new_key,
};

/// The signer's file in the authority directory.
pub const SIGNER_FILE: &str = "platform-signer.json";
/// The version of [`SIGNER_FILE`] this binary writes and reads.
pub const SIGNER_VERSION: u32 = 1;
/// The issuer whose key this is (`signing_keys.issuer`), the `iss` of its tokens.
pub const PLATFORM_ISSUER: &str = "platform";
/// A compute-internal token's life (renewed at half).
pub const COMPUTE_TOKEN_LIFE: Duration = Duration::from_secs(10 * 60);
/// An MCP access token's life.
pub const MCP_TOKEN_LIFE: Duration = Duration::from_secs(15 * 60);
/// The only audience of a notebook ticket: the relay *(mine)*.
pub const NOTEBOOK_RELAY_AUDIENCE: &str = "krishiv-notebook-relay";
/// The internal token's caller kind of a compute's member.
pub const KIND_COMPUTE: &str = "compute";

const TEMP_PREFIX: &str = ".platform-signer.json.";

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
    pub client_id: McpClientId,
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
    pub client_id: McpClientId,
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
    /// The notebook's file.
    pub file_id: Uuid,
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

#[derive(Serialize, Deserialize)]
struct SignerFile {
    version: u32,
    kid: String,
    key: String,
    /// Unix seconds.
    not_before: u64,
}

/// The `platform` issuer's key (see the module doc). The key is never in `Debug`.
pub struct Signer {
    kid: String,
    key: SigningKey,
    not_before: SystemTime,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("kid", &self.kid)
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
fn coordinates(key: &SigningKey) -> Result<(String, String), AuthorityError> {
    let point = key.verifying_key().to_sec1_point(false);
    let (Some(x), Some(y)) = (point.x(), point.y()) else {
        return Err(build_err("the public key has no coordinates"));
    };
    Ok((URL_SAFE_NO_PAD.encode(x), URL_SAFE_NO_PAD.encode(y)))
}

/// RFC 7638's thumbprint of the key: SHA-256 of its required members in lexical order, base64url.
fn thumbprint(key: &SigningKey) -> Result<String, AuthorityError> {
    let (x, y) = coordinates(key)?;
    let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())))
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
        let key = new_key()?;
        let made = Self {
            kid: thumbprint(&key)?,
            key,
            not_before: now,
        };
        let text = Zeroizing::new(
            serde_json::to_vec_pretty(&SignerFile {
                version: SIGNER_VERSION,
                kid: made.kid.clone(),
                key: made
                    .key
                    .to_pkcs8_pem(LineEnding::LF)
                    .map_err(build_err)?
                    .as_str()
                    .to_owned(),
                not_before: unix_secs(now),
            })
            .map_err(build_err)?,
        );
        if write_new_key(dir, SIGNER_FILE, TEMP_PREFIX, &text, rename)? {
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
        let read_key = Zeroizing::new(read.key);
        if read.version != SIGNER_VERSION {
            return Err(corrupt(&format!(
                "version {} (this binary reads {SIGNER_VERSION})",
                read.version
            )));
        }
        let key = SigningKey::from_pkcs8_pem(&read_key).map_err(|_| corrupt("signer key"))?;
        if thumbprint(&key)? != read.kid {
            return Err(corrupt("the kid is not its key's"));
        }
        let not_before = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(read.not_before))
            .ok_or_else(|| corrupt("not_before"))?;
        Ok(Self {
            kid: read.kid,
            key,
            not_before,
        })
    }

    /// The key's id.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// When the key was made (`signing_keys.not_before`).
    #[must_use]
    pub fn not_before(&self) -> SystemTime {
        self.not_before
    }

    /// The public key, SEC1 uncompressed (`signing_keys.public_key`).
    #[must_use]
    pub fn public_key(&self) -> Vec<u8> {
        self.key.verifying_key().to_sec1_bytes().into_vec()
    }

    /// The `platform` key set as a JWKS document (RFC 7517): this key, `use` `sig`, `alg` `ES256`.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the key cannot be encoded.
    pub fn jwks(&self) -> Result<String, AuthorityError> {
        let (x, y) = coordinates(&self.key)?;
        Ok(json!({
            "keys": [{
                "kty": "EC",
                "crv": "P-256",
                "x": x,
                "y": y,
                "kid": self.kid,
                "use": "sig",
                "alg": "ES256",
            }]
        })
        .to_string())
    }

    /// A compact JWS of `claims` under this key.
    fn sign(&self, claims: &Value) -> Result<String, AuthorityError> {
        let header = json!({ "alg": "ES256", "kid": self.kid, "typ": "JWT" });
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature: Signature = self.key.try_sign(input.as_bytes()).map_err(build_err)?;
        Ok(format!(
            "{input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }

    /// The MCP access token `jti` of `subject`, issued at `now` for [`MCP_TOKEN_LIFE`]. The caller writes its live row.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn mcp_token(
        &self,
        subject: &McpSubject,
        jti: Uuid,
        now: SystemTime,
    ) -> Result<String, AuthorityError> {
        let iat = unix_secs(now);
        let claims = McpClaims {
            iss: PLATFORM_ISSUER.to_owned(),
            aud: mcp_audience(subject.workspace_id),
            sub: subject.principal_id,
            org_id: subject.org_id,
            workspace_id: subject.workspace_id.as_uuid(),
            client_id: subject.client_id,
            jti: jti.to_string(),
            iat,
            exp: iat + MCP_TOKEN_LIFE.as_secs(),
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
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
        let iat = unix_secs(now);
        let mut registered = std::collections::BTreeMap::new();
        registered.insert("iss".to_owned(), Value::from(PLATFORM_ISSUER));
        registered.insert("sub".to_owned(), Value::from(member.to_string()));
        registered.insert("iat".to_owned(), Value::from(iat));
        registered.insert(
            "exp".to_owned(),
            Value::from(iat + COMPUTE_TOKEN_LIFE.as_secs()),
        );
        registered.insert("jti".to_owned(), Value::from(Uuid::new_v4().to_string()));
        let claims = InternalClaims {
            aud: Audience::One(COMPUTE_INTERNAL_AUDIENCE.to_owned()),
            kind: KIND_COMPUTE.to_owned(),
            member_id: Some(member),
            sandbox_id: None,
            workspace_id: workspace,
            org_id: org,
            profile: None,
            workload: None,
            person_id: None,
            other: registered,
        };
        self.sign(&serde_json::to_value(&claims).map_err(build_err)?)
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
