// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's token signer, key-file form, and the mints that use it: the compute-internal token of a
//! compute's member (the internal-token row), the compute token and the page's statement token.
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
//! [`Signer::compute_token`] and [`Signer::statement_token`] are the mints of [`crate::compute_token`]'s routes, over
//! [`WorkspaceClaims`], for [`WORKSPACE_TOKEN_LIFE`] and [`STATEMENT_TOKEN_LIFE`]: one function a kind, and neither can
//! set a sandbox's claims.
//!
//! [`Signer::jwks`] is the `platform` key set as a JWKS document, what a member is given as its verification keys.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use krishiv_platform_api::internal::{Audience, COMPUTE_INTERNAL_AUDIENCE, InternalClaims};
use krishiv_platform_api::workspace_token::{Subject, WorkspaceClaims};
use krishiv_platform_types::Secret;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::authority::{
    AuthorityError, new_key, owner_only, place_new, remove_stale_temps, rename_noreplace,
};

/// The signer's file in the authority directory.
pub const SIGNER_FILE: &str = "platform-signer.json";
/// The version of [`SIGNER_FILE`] this binary writes and reads.
pub const SIGNER_VERSION: u32 = 1;
/// The issuer whose key this is (`signing_keys.issuer`), the `iss` of its tokens.
pub const PLATFORM_ISSUER: &str = "platform";
/// A compute-internal token's life (renewed at half).
pub const COMPUTE_TOKEN_LIFE: Duration = Duration::from_secs(10 * 60);
/// A compute token's life. It is neither renewed nor recalled: the holder asks for a new one, which is decided again,
/// so this is also how long one outlives its holder's `RUN`.
pub const WORKSPACE_TOKEN_LIFE: Duration = Duration::from_secs(15 * 60);
/// A statement token's life, as [`WORKSPACE_TOKEN_LIFE`] in all else. Shorter, because a page holds it and asks for
/// the next one itself.
pub const STATEMENT_TOKEN_LIFE: Duration = Duration::from_secs(5 * 60);
/// The internal token's caller kind of a compute's member.
pub const KIND_COMPUTE: &str = "compute";

const TEMP_PREFIX: &str = ".platform-signer.json.";

#[derive(Serialize, Deserialize)]
struct SignerFile {
    version: u32,
    kid: String,
    key: String,
    /// Unix seconds.
    not_before: u64,
}

/// A signed token and its end.
#[derive(Debug)]
pub struct Minted {
    /// The compact JWS.
    pub token: Secret,
    /// Its `exp`.
    pub expires_at: Timestamp,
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
    let (x, y) = coordinates(&key)?;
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
        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix).map_err(build_err)?;
        let temp = dir.join(format!("{TEMP_PREFIX}{}", u64::from_le_bytes(suffix)));
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(io_err(&temp))?;
        let written = out.write_all(&text).and_then(|()| out.sync_all());
        drop(out);
        let renamed = written.and_then(|()| place_new(&temp, &file, rename));
        if renamed.is_err() {
            let _removed = fs::remove_file(&temp);
        }
        let synced = fs::File::open(dir).and_then(|d| d.sync_all());
        match renamed {
            Ok(()) => {
                synced.map_err(io_err(dir))?;
                Ok((made, true))
            }
            // Another start made it first: theirs is the signer.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Self::load(&file).map(|s| (s, false))
            }
            Err(e) => Err(io_err(&file)(e)),
        }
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
        Ok(json!({ "keys": [jwk(&self.kid, &self.public_key())?] }).to_string())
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

    /// The compute token of `subject` (section 3a rule 4): good at every compute of its workspace, issued at `now` for
    /// [`WORKSPACE_TOKEN_LIFE`].
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn compute_token(
        &self,
        subject: Subject,
        now: SystemTime,
    ) -> Result<Minted, AuthorityError> {
        self.workspace_token(
            &WorkspaceClaims::compute(subject),
            WORKSPACE_TOKEN_LIFE,
            now,
        )
    }

    /// The page's statement token of `subject` for the compute `compute_id` (section 3a rule 4a), issued at `now` for
    /// [`STATEMENT_TOKEN_LIFE`].
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the claims cannot be encoded or signed.
    pub fn statement_token(
        &self,
        subject: Subject,
        compute_id: Uuid,
        now: SystemTime,
    ) -> Result<Minted, AuthorityError> {
        self.workspace_token(
            &WorkspaceClaims::statement(subject, compute_id),
            STATEMENT_TOKEN_LIFE,
            now,
        )
    }

    /// `claims` with `iss`, `iat`, `exp` (`life` after `now`) and a fresh `jti`, signed. Private: a caller names the
    /// kind it mints, and the kind sets the life.
    fn workspace_token(
        &self,
        claims: &WorkspaceClaims,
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
}
