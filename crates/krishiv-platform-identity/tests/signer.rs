// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` signer's key file and the compute-internal mint (`signer.rs`): the file is made once, owner-only,
//! and read back as the same key; one open to others or naming another key's `kid` stops the start; a token
//! verifies under the JWKS it publishes and passes the compute-internal listener's claims check as this member. The
//! compute token carries its claims and no other, and so do a sandbox's two. One key follows another
//! (`signer/rotate.rs`) only once verifiers have had time to read it, and the one before is accepted a while longer.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::{InternalClaims, TokenKind};
use krishiv_platform_api::workspace_token::{
    GatewayClaims, GatewayPrincipal, JobAttempt, SandboxRun, Subject,
};
use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_identity::signer::rotate::{
    KeyRotation, KeyStep, OVERLAP, PUBLISH_AHEAD, ROTATE_AFTER,
};
use krishiv_platform_identity::signer::{
    COMPUTE_TOKEN_LIFE, NOTEBOOK_RELAY_AUDIENCE, NotebookTicket, PLATFORM_ISSUER, SIGNER_FILE,
    SandboxIdentity, Signer,
};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_types::{ComputeId, PlatformId as _, WorkspaceId};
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

/// The whole payload is compared, so a claim too many fails: the token may not look like a sandbox's identity, and it
/// names no compute.
#[test]
fn the_compute_token_carries_its_claims_and_no_other() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let (org, workspace, person) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let subject = Subject {
        org_id: org,
        workspace_id: WorkspaceId::from_uuid(workspace),
        principal_id: person,
    };
    let key = VerifyingKey::from_sec1_bytes(&signer.public_key())?;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let minted = signer.compute_token(subject, now, None)?;
        let parts: Vec<&str> = minted.token.expose().split('.').collect();
        let [header, claims, signature] = parts.as_slice() else {
            return Err(format!("not a compact JWS: {} parts", parts.len()).into());
        };
        let signature = Signature::from_slice(&decode(signature)?)?;
        key.verify(format!("{header}.{claims}").as_bytes(), &signature)?;
        assert_eq!(part(header)?["kid"], signer.kid());
        let claims = part(claims)?;
        let iat = claims["iat"].as_u64().ok_or("iat")?;
        // In seconds, not the constant.
        let exp = iat + 15 * 60;
        let jti = claims["jti"].as_str().ok_or("jti")?.to_owned();
        let want = json!({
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
        assert_eq!(claims, want);
        assert_eq!(minted.expires_at.as_second(), i64::try_from(exp)?);
        ids.push(jti);
    }
    assert_ne!(ids[0], ids[1]);
    Ok(())
}

/// The page's statement token: that compute's own audience and claim, ten minutes, nothing of a sandbox.
#[test]
fn a_gateway_token_lives_as_long_as_asked_and_at_most_fifteen_minutes() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let workspace = WorkspaceId::from_uuid(Uuid::new_v4());
    let subject = Subject {
        org_id: Uuid::new_v4(),
        workspace_id: workspace,
        principal_id: Uuid::new_v4(),
    };
    let claims = GatewayClaims::new(subject, GatewayPrincipal::Person, None, None);
    for (asked, want) in [(60, 60), (60 * 60, 15 * 60)] {
        let minted = signer.gateway_token(&claims, Duration::from_secs(asked), now)?;
        let claims = checked(&signer, minted.token.expose())?;
        let iat = claims["iat"].as_u64().ok_or("iat")?;
        assert_eq!(claims["exp"], json!(iat + want));
        assert_eq!(claims["iss"], json!("platform"));
        assert_eq!(
            claims["aud"],
            json!(format!("krishiv:ws:{workspace}:gateway"))
        );
        assert_eq!(minted.expires_at.as_second(), i64::try_from(iat + want)?);
    }
    Ok(())
}

#[test]
fn the_statement_token_has_its_computes_audience_and_ten_minutes() -> TestResult {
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
    let compute_id = ComputeId::from_uuid(compute);
    let minted = signer.statement_token(subject, compute_id, now, None)?;
    let claims = checked(&signer, minted.token.expose())?;
    let iat = claims["iat"].as_u64().ok_or("iat")?;
    let exp = iat + 10 * 60;
    let want = json!({
        "iss": "platform",
        "aud": format!("krishiv:cmp:{}/{compute_id}", WorkspaceId::from_uuid(workspace)),
        "sub": person.to_string(),
        "org_id": org,
        "workspace_id": workspace,
        "role": "user",
        "compute_id": compute,
        "iat": iat,
        "exp": exp,
        "jti": claims["jti"].as_str().ok_or("jti")?,
    });
    assert_eq!(claims, want);
    assert_eq!(minted.expires_at.as_second(), i64::try_from(exp)?);
    Ok(())
}

/// The header and claims of `token`, once its signature is checked under `signer`'s key.
fn checked(signer: &Signer, token: &str) -> Result<Value, Box<dyn Error>> {
    let parts: Vec<&str> = token.split('.').collect();
    let [header, claims, signature] = parts.as_slice() else {
        return Err(format!("not a compact JWS: {} parts", parts.len()).into());
    };
    let key = VerifyingKey::from_sec1_bytes(&signer.public_key())?;
    let signature = Signature::from_slice(&decode(signature)?)?;
    key.verify(format!("{header}.{claims}").as_bytes(), &signature)?;
    assert_eq!(part(header)?["kid"], signer.kid());
    part(claims)
}

#[test]
fn a_notebook_ticket_is_signed_for_the_relay_alone_and_is_no_internal_token() -> TestResult {
    let dir = Dir::new()?;
    let (signer, _) = Signer::load_or_create(&dir.0, SystemTime::now())?;
    let kernel = Uuid::new_v4();
    let ticket = NotebookTicket {
        person_id: Uuid::new_v4(),
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        file_id: Some(Uuid::new_v4()),
        git_copy_id: None,
        right: "run",
        kernel_id: Some(kernel),
        generation: None,
        client: Some("token"),
        issued_at: 1_000,
        expires_at: 1_060,
    };
    let token = signer.notebook_ticket(&ticket)?;
    let parts: Vec<&str> = token.split('.').collect();
    let [header, claims, signature] = parts.as_slice() else {
        return Err(format!("not a compact JWS: {} parts", parts.len()).into());
    };
    let key = VerifyingKey::from_sec1_bytes(&signer.public_key())?;
    let signature = Signature::from_slice(&decode(signature)?)?;
    key.verify(format!("{header}.{claims}").as_bytes(), &signature)?;

    let claims = part(claims)?;
    let jti = claims["jti"].as_str().ok_or("jti")?;
    assert_eq!(
        claims,
        serde_json::json!({
            "iss": PLATFORM_ISSUER,
            "aud": NOTEBOOK_RELAY_AUDIENCE,
            "jti": jti,
            "sub": ticket.person_id,
            "org_id": ticket.org_id,
            "workspace_id": ticket.workspace_id,
            "file_id": ticket.file_id,
            "right": "run",
            "kernel_id": kernel,
            "client": "token",
            "iat": 1_000,
            "exp": 1_060,
        }),
        "a claim without a value is absent, so `generation` is not there"
    );
    assert!(
        serde_json::from_value::<InternalClaims>(claims).is_err(),
        "it has no caller kind"
    );
    assert_ne!(token, signer.notebook_ticket(&ticket)?);
    Ok(())
}

/// The whole payload is compared here too: a kernel's token names no job, a run's names its attempt.
#[test]
fn a_sandboxs_workspace_token_names_its_sandbox_and_its_run() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let [org, workspace, person, compute, sandbox, job, run] =
        std::array::from_fn(|_| Uuid::new_v4());
    let subject = Subject {
        org_id: org,
        workspace_id: WorkspaceId::from_uuid(workspace),
        principal_id: person,
    };
    let attempt = JobAttempt {
        job_id: job,
        job_run_id: run,
        task_key: "load".to_owned(),
        task_repair_pass: 0,
        task_attempt: 1,
    };
    let attempt_claims = json!({
        "job_id": job, "job_run_id": run, "task_key": "load", "task_repair_pass": 0, "task_attempt": 1,
    });
    for (of, profile, job_claims) in [
        (SandboxRun::Session, "session", None),
        (SandboxRun::Task(attempt), "task", Some(attempt_claims)),
    ] {
        let minted =
            signer.sandbox_token(SandboxIdentity::new(subject, compute, sandbox, of), now)?;
        let claims = checked(&signer, minted.token.expose())?;
        let iat = claims["iat"].as_u64().ok_or("iat")?;
        let mut want = json!({
            "iss": "platform",
            "aud": format!("krishiv:ws:{}", WorkspaceId::from_uuid(workspace)),
            "sub": person.to_string(),
            "org_id": org,
            "workspace_id": workspace,
            "role": "user",
            "compute_id": compute,
            "kind": "sandbox",
            "profile": profile,
            "sandbox_id": sandbox,
            "iat": iat,
            "exp": iat + 15 * 60,
            "jti": claims["jti"],
        });
        if let Some(job_claims) = job_claims {
            want["job"] = job_claims;
        }
        assert_eq!(claims, want);
        assert_eq!(minted.expires_at.as_second(), i64::try_from(iat + 15 * 60)?);
    }
    Ok(())
}

/// Good on the internal routes only, and it names neither a person nor a workload.
#[test]
fn a_git_operations_sandbox_holds_an_internal_token_of_ten_minutes() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let (org, workspace, sandbox) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let token = signer.git_sandbox_token(org, workspace, sandbox, now)?;
    let claims = checked(&signer, &token)?;
    let iat = claims["iat"].as_u64().ok_or("iat")?;
    assert_eq!(
        claims,
        json!({
            "iss": "platform",
            "aud": "krishiv:internal:compute",
            "sub": sandbox.to_string(),
            "org_id": org,
            "workspace_id": workspace,
            "kind": "sandbox",
            "profile": "task",
            "sandbox_id": sandbox,
            "iat": iat,
            "exp": iat + 10 * 60,
            "jti": claims["jti"],
        })
    );
    let caller = serde_json::from_value::<InternalClaims>(claims)?.caller()?;
    assert_eq!(caller.holder_id, sandbox);
    assert_eq!(caller.workload, None);
    Ok(())
}

/// A whole second, since the file keeps no finer time.
fn start() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// The `kid`s of the signer's key set, in its order.
fn published(signer: &Signer) -> Result<Vec<String>, Box<dyn Error>> {
    let jwks: Value = serde_json::from_str(&signer.jwks()?)?;
    let keys = jwks["keys"].as_array().ok_or("keys")?;
    keys.iter()
        .map(|key| Ok(key["kid"].as_str().ok_or("kid")?.to_owned()))
        .collect()
}

/// The signer's file, as JSON.
fn file_of(dir: &Dir) -> Result<Value, Box<dyn Error>> {
    Ok(serde_json::from_slice(&fs::read(dir.0.join(SIGNER_FILE))?)?)
}

#[test]
fn a_key_is_followed_by_the_next_one_with_no_token_refused() -> TestResult {
    let dir = Dir::new()?;
    let t0 = start();
    let (made, _) = Signer::load_or_create(&dir.0, t0)?;
    let first = made.kid().to_owned();
    let old_key = file_of(&dir)?["key"].as_str().ok_or("the key")?.to_owned();
    let rotation = KeyRotation::take(&dir.0)?;

    // One second early: no step, and the file is as it was.
    let before = fs::read(dir.0.join(SIGNER_FILE))?;
    let due = t0 + ROTATE_AFTER - PUBLISH_AHEAD;
    let (signer, steps) = rotation.advance(due - Duration::from_secs(1))?;
    assert_eq!((signer.kid(), steps), (first.as_str(), vec![]));
    assert_eq!(fs::read(dir.0.join(SIGNER_FILE))?, before);

    // Due: the next key is made and in the set, and signs nothing.
    let (signer, steps) = rotation.advance(due)?;
    let second = match steps.as_slice() {
        [KeyStep::Made(kid)] => kid.clone(),
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(signer.kid(), first);
    assert_eq!(signer.unpublished(), Some(second.as_str()));
    assert_eq!(published(&signer)?, [first.clone(), second.clone()]);
    let set = signer.key_set();
    assert!(set.has(&first) && set.has(&second) && !set.has("another"));
    assert_eq!(set.next.ok_or("a next key")?.kid, second);

    // Never seen in the database, it never signs, however late.
    let (signer, steps) = rotation.advance(due + ROTATE_AFTER)?;
    assert_eq!((signer.kid(), steps), (first.as_str(), vec![]));

    // Another key's id starts no wait; its own does, once.
    let seen = due + Duration::from_secs(60);
    let signer = rotation.mark_published("another", seen)?;
    assert_eq!(signer.unpublished(), Some(second.as_str()));
    let signer = rotation.mark_published(&second, seen)?;
    assert_eq!(signer.unpublished(), None);
    let _again = rotation.mark_published(&second, seen + Duration::from_secs(600))?;
    let (signer, steps) = rotation.advance(seen + PUBLISH_AHEAD - Duration::from_secs(1))?;
    assert_eq!((signer.kid(), steps), (first.as_str(), vec![]));

    // It takes over: the old key is still accepted, and its private half is gone.
    let over = seen + PUBLISH_AHEAD;
    let (signer, steps) = rotation.advance(over)?;
    assert_eq!(steps, [KeyStep::Signs(second.clone())]);
    assert_eq!(signer.kid(), second);
    assert_eq!(published(&signer)?, [second.clone(), first.clone()]);
    assert_eq!(signer.key_set().previous, std::slice::from_ref(&first));
    let text = fs::read_to_string(dir.0.join(SIGNER_FILE))?;
    assert!(!text.contains(&serde_json::to_string(&old_key)?));
    assert_eq!(text.matches("BEGIN PRIVATE KEY").count(), 1);
    let mode = fs::metadata(dir.0.join(SIGNER_FILE))?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // The overlap ends, and only then.
    let (signer, steps) = rotation.advance(over + OVERLAP - Duration::from_secs(1))?;
    assert_eq!(steps, []);
    assert!(signer.key_set().has(&first));
    let (signer, steps) = rotation.advance(over + OVERLAP)?;
    assert_eq!(steps, [KeyStep::Ended(first.clone())]);
    assert_eq!(published(&signer)?, std::slice::from_ref(&second));
    assert!(!signer.key_set().has(&first));

    // What a start reads is what the last step wrote.
    drop(rotation);
    let (read, created) = Signer::load_or_create(&dir.0, over + OVERLAP)?;
    assert!(!created);
    assert_eq!(read.key_set(), signer.key_set());
    Ok(())
}

#[test]
fn a_token_of_the_key_before_is_accepted_while_that_key_is_in_the_set() -> TestResult {
    let dir = Dir::new()?;
    let t0 = start();
    let (made, _) = Signer::load_or_create(&dir.0, t0)?;
    let first = (made.kid().to_owned(), made.public_key());
    let rotation = KeyRotation::take(&dir.0)?;
    let due = t0 + ROTATE_AFTER - PUBLISH_AHEAD;
    let (_, steps) = rotation.advance(due)?;
    let [KeyStep::Made(next)] = steps.as_slice() else {
        return Err(format!("{steps:?}").into());
    };
    let _marked = rotation.mark_published(next, due)?;
    let over = due + PUBLISH_AHEAD;
    let (signer, _) = rotation.advance(over)?;
    let second = (signer.kid().to_owned(), signer.public_key());
    // A process that has not looked yet signs with the old key a moment later.
    let ids = || (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (org, workspace, member) = ids();
    let old = made.compute_internal_token(org, workspace, member, over)?;
    let new = signer.compute_internal_token(org, workspace, member, over)?;

    let keys = PlatformKeys::new();
    assert!(keys.replace([second.clone(), first]).is_empty());
    let _claims = keys.verify_at(&old, over)?;
    let _claims = keys.verify_at(&new, over)?;
    // The set once the overlap is over.
    assert!(keys.replace([second]).is_empty());
    assert!(keys.verify_at(&old, over).is_err());
    let _claims = keys.verify_at(&new, over)?;
    Ok(())
}

#[test]
fn a_clock_that_went_back_shortens_no_wait_and_leaves_no_key_accepted_for_long() -> TestResult {
    let dir = Dir::new()?;
    let t0 = start();
    let _made = Signer::load_or_create(&dir.0, t0)?;
    let rotation = KeyRotation::take(&dir.0)?;
    let due = t0 + ROTATE_AFTER;
    let (signer, _) = rotation.advance(due)?;
    let next = signer.unpublished().ok_or("a next key")?.to_owned();

    // Seen an hour ahead of what the clock says now: it is to be seen again.
    let _marked = rotation.mark_published(&next, due + PUBLISH_AHEAD)?;
    let (signer, steps) = rotation.advance(due)?;
    assert_eq!(steps, []);
    assert_eq!(signer.unpublished(), Some(next.as_str()));

    // The overlap counted from a clock a day ahead is counted again from now.
    let _marked = rotation.mark_published(&next, due)?;
    let ahead = due + Duration::from_secs(24 * 60 * 60);
    let (signer, steps) = rotation.advance(ahead)?;
    assert_eq!(steps, [KeyStep::Signs(next)]);
    let old = signer.key_set().previous;
    let (_, steps) = rotation.advance(due)?;
    assert_eq!(steps, []);
    let (_, steps) = rotation.advance(due + OVERLAP)?;
    assert_eq!(steps, [KeyStep::Ended(old.concat())]);
    Ok(())
}

/// A key believed stolen is taken away by removing the file; only a start makes another.
#[test]
fn a_rotation_makes_no_file() -> TestResult {
    let dir = Dir::new()?;
    let _made = Signer::load_or_create(&dir.0, start())?;
    let rotation = KeyRotation::take(&dir.0)?;
    fs::remove_file(dir.0.join(SIGNER_FILE))?;
    assert!(rotation.advance(start() + ROTATE_AFTER).is_err());
    assert!(rotation.mark_published("k", start()).is_err());
    assert!(!dir.0.join(SIGNER_FILE).exists());
    Ok(())
}

#[test]
fn the_file_of_the_version_before_is_read_and_of_a_later_one_is_not() -> TestResult {
    let dir = Dir::new()?;
    let (made, _) = Signer::load_or_create(&dir.0, start())?;
    let file = dir.0.join(SIGNER_FILE);
    let mut text = file_of(&dir)?;
    assert_eq!(text["version"], 2);
    assert!(text.get("next").is_none() && text.get("previous").is_none());
    text["version"] = json!(1);
    fs::write(&file, serde_json::to_vec(&text)?)?;
    let (read, created) = Signer::load_or_create(&dir.0, start())?;
    assert!(!created);
    assert_eq!(read.key_set(), made.key_set());
    // The first step writes the new version.
    let (_, steps) = KeyRotation::take(&dir.0)?.advance(start() + ROTATE_AFTER)?;
    assert_eq!(steps.len(), 1);
    assert_eq!(file_of(&dir)?["version"], 2);

    for version in [0, 3] {
        text["version"] = json!(version);
        fs::write(&file, serde_json::to_vec(&text)?)?;
        assert!(
            matches!(
                Signer::load_or_create(&dir.0, start()),
                Err(AuthorityError::Corrupt { .. })
            ),
            "version {version}"
        );
    }
    Ok(())
}
