// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` signer's key file and the compute-internal mint (`signer.rs`): the file is made once, owner-only,
//! and read back as the same key; one open to others or naming another key's `kid` stops the start; a token
//! verifies under the JWKS it publishes and passes the compute-internal listener's claims check as this member. The two
//! workspace tokens carry their kind's claims and no other.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::{InternalClaims, TokenKind};
use krishiv_platform_api::workspace_token::Subject;
use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_identity::signer::{COMPUTE_TOKEN_LIFE, PLATFORM_ISSUER, SIGNER_FILE, Signer};
use krishiv_platform_types::{PlatformId as _, WorkspaceId};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An owner-only directory of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-signer-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn decode(text: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|e| format!("base64url: {e}").into())
}

fn part(text: &str) -> Result<Value, Box<dyn Error>> {
    Ok(serde_json::from_slice(&decode(text)?)?)
}

#[test]
fn the_key_file_is_made_once_owner_only_and_read_back_as_the_same_key() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (made, created) = Signer::load_or_create(&dir.0, now)?;
    assert!(created);
    let mode = fs::metadata(dir.0.join(SIGNER_FILE))?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let (again, created) = Signer::load_or_create(&dir.0, now + Duration::from_secs(60))?;
    assert!(!created);
    assert_eq!(again.kid(), made.kid());
    assert_eq!(again.public_key(), made.public_key());
    assert_eq!(made.public_key().len(), 65, "SEC1 uncompressed");
    assert!(!format!("{made:?}").contains("BEGIN"), "{made:?}");
    Ok(())
}

#[test]
fn a_file_open_to_others_or_with_another_keys_kid_stops_the_start() -> TestResult {
    let dir = Dir::new()?;
    let _ = Signer::load_or_create(&dir.0, SystemTime::now())?;
    let file = dir.0.join(SIGNER_FILE);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    assert!(matches!(
        Signer::load_or_create(&dir.0, SystemTime::now()),
        Err(AuthorityError::Open { .. })
    ));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let mut text: Value = serde_json::from_slice(&fs::read(&file)?)?;
    text["kid"] = Value::from("another");
    fs::write(&file, serde_json::to_vec(&text)?)?;
    assert!(matches!(
        Signer::load_or_create(&dir.0, SystemTime::now()),
        Err(AuthorityError::Corrupt { .. })
    ));
    // Never replaced: the bad file is still there.
    let kept: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(kept["kid"], "another");
    // A `not_before` past the clock's range is a damaged file, not a panic.
    fs::remove_file(&file)?;
    let (made, _) = Signer::load_or_create(&dir.0, SystemTime::now())?;
    let mut text: Value = serde_json::from_slice(&fs::read(&file)?)?;
    text["not_before"] = Value::from(u64::MAX);
    fs::write(&file, serde_json::to_vec(&text)?)?;
    match Signer::load_or_create(&dir.0, SystemTime::now()) {
        Err(AuthorityError::Corrupt { reason, .. }) => assert_eq!(reason, "not_before"),
        other => return Err(format!("{other:?} for {}", made.kid()).into()),
    }
    Ok(())
}

#[test]
fn a_crashed_starts_temp_file_is_kept_while_young_and_removed_after_ten_minutes() -> TestResult {
    let dir = Dir::new()?;
    let temp = dir.0.join(".platform-signer.json.1");
    fs::write(&temp, b"a key that was never published")?;
    let now = SystemTime::now();
    let (_, created) = Signer::load_or_create(&dir.0, now)?;
    assert!(created);
    assert!(temp.exists(), "young: it may be a concurrent start's");
    fs::remove_file(dir.0.join(SIGNER_FILE))?;
    let (_, created) = Signer::load_or_create(&dir.0, now + Duration::from_secs(11 * 60))?;
    assert!(created);
    assert!(!temp.exists(), "eleven minutes old: a crashed start's");
    Ok(())
}

#[test]
fn a_compute_internal_token_verifies_under_the_jwks_and_is_this_members() -> TestResult {
    let dir = Dir::new()?;
    let (signer, _) = Signer::load_or_create(&dir.0, SystemTime::now())?;
    let (org, workspace, member) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let now = SystemTime::now();
    let token = signer.compute_internal_token(org, workspace, member, now)?;
    let parts: Vec<&str> = token.split('.').collect();
    let [header, claims, signature] = parts.as_slice() else {
        return Err(format!("not a compact JWS: {} parts", parts.len()).into());
    };
    let header = part(header)?;
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["kid"], signer.kid());

    // The key the JWKS publishes verifies the signature over the first two parts.
    let jwks: Value = serde_json::from_str(&signer.jwks()?)?;
    let keys = jwks["keys"].as_array().ok_or("keys")?;
    assert_eq!(keys.len(), 1);
    let jwk = &keys[0];
    assert_eq!(
        (&jwk["kty"], &jwk["crv"], &jwk["alg"], &jwk["kid"]),
        (
            &Value::from("EC"),
            &Value::from("P-256"),
            &Value::from("ES256"),
            &Value::from(signer.kid())
        )
    );
    let coordinate = |name: &str| -> Result<Vec<u8>, Box<dyn Error>> {
        decode(jwk[name].as_str().ok_or(name.to_owned())?)
    };
    let mut sec1 = vec![4_u8];
    sec1.extend(coordinate("x")?);
    sec1.extend(coordinate("y")?);
    assert_eq!(sec1, signer.public_key());
    let key = VerifyingKey::from_sec1_bytes(&sec1)?;
    let sig = Signature::from_slice(&decode(signature)?)?;
    let input = format!("{}.{}", parts[0], parts[1]);
    key.verify(input.as_bytes(), &sig)?;
    let mut tampered = input.into_bytes();
    tampered[0] ^= 1;
    assert!(key.verify(&tampered, &sig).is_err());

    // The claims are the compute-internal listener's: this member, its workspace and organisation, no workload.
    let claims = part(claims)?;
    assert_eq!(claims["iss"], PLATFORM_ISSUER);
    assert_eq!(claims["sub"], member.to_string());
    let iat = claims["iat"].as_u64().ok_or("iat")?;
    assert_eq!(
        claims["exp"].as_u64(),
        Some(iat + COMPUTE_TOKEN_LIFE.as_secs())
    );
    let caller = serde_json::from_value::<InternalClaims>(claims)?.caller()?;
    assert_eq!(caller.kind, TokenKind::Compute);
    assert_eq!(
        (caller.holder_id, caller.workspace_id, caller.org_id),
        (member, workspace, org)
    );
    assert_eq!(caller.workload, None);
    // Each token is its own (`jti`).
    assert_ne!(
        token,
        signer.compute_internal_token(org, workspace, member, now)?
    );
    Ok(())
}

/// The whole payload is compared, so a claim too many fails: neither kind may look like a sandbox's identity, and only
/// the statement token names a compute.
#[test]
fn the_two_workspace_tokens_carry_their_kinds_claims_and_no_other() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let (org, workspace, person, compute) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let subject = Subject {
        org_id: org,
        workspace_id: WorkspaceId::from_uuid(workspace),
        principal_id: person,
    };
    let key = VerifyingKey::from_sec1_bytes(&signer.public_key())?;
    let mut ids = Vec::new();
    // The lives in seconds, not the constants: 15 minutes for a driver's token, 5 for the page's.
    for (minted, compute_id, life) in [
        (signer.compute_token(subject, now)?, None, 15 * 60),
        (
            signer.statement_token(subject, compute, now)?,
            Some(compute),
            5 * 60,
        ),
    ] {
        let parts: Vec<&str> = minted.token.expose().split('.').collect();
        let [header, claims, signature] = parts.as_slice() else {
            return Err(format!("not a compact JWS: {} parts", parts.len()).into());
        };
        let signature = Signature::from_slice(&decode(signature)?)?;
        key.verify(format!("{header}.{claims}").as_bytes(), &signature)?;
        assert_eq!(part(header)?["kid"], signer.kid());
        let claims = part(claims)?;
        let iat = claims["iat"].as_u64().ok_or("iat")?;
        let exp = iat + life;
        let jti = claims["jti"].as_str().ok_or("jti")?.to_owned();
        let mut want = json!({
            "iss": "platform",
            "aud": format!("krishiv:ws:{}", WorkspaceId::from_uuid(workspace)),
            "sub": person.to_string(),
            "org_id": org,
            "workspace_id": workspace,
            "role": "user",
            "iat": iat,
            "exp": exp,
            "jti": jti,
        });
        if let Some(id) = compute_id {
            want["compute_id"] = json!(id);
        }
        assert_eq!(claims, want);
        assert_eq!(minted.expires_at.as_second(), i64::try_from(exp)?);
        ids.push(jti);
    }
    assert_ne!(ids[0], ids[1]);
    Ok(())
}
