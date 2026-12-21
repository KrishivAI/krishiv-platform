// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement assertion and the statement token (C-6, `signer/statement.rs`, `verifier/assertion.rs`): the
//! assertion reads back as its statement, member and owner, and is refused where an internal token is taken; an
//! internal token (a member's or a statement's) is refused as an assertion; every other shape of assertion is
//! refused: another `typ`, issuer or audience, a `kind`, a `scope` or `jti` that do not name one statement, a `sub`
//! that is no principal, a life past a day, past its end. The statement token is an internal token of kind
//! `statement` that lives 15 minutes.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::{InternalClaims, StatementClaim, TokenKind};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::signer::statement::{
    ASSERTION_LIFE, ASSERTION_TYPE, AssertedStatement, STATEMENT_TOKEN_LIFE, StatementAssertion,
    member_audience,
};
use krishiv_platform_identity::verifier::{PlatformKeys, SKEW};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ISSUER: &str = "http://127.0.0.1:7400/";

/// An owner-only directory of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-statement-{}", Uuid::new_v4()));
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

fn parts(token: &str) -> Result<(Value, Value), Box<dyn Error>> {
    let mut it = token.split('.');
    let header = it.next().ok_or("no header")?;
    let claims = it.next().ok_or("no claims")?;
    Ok((
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).map_err(|e| e.to_string())?)?,
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).map_err(|e| e.to_string())?)?,
    ))
}

fn b64(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

fn token(key: &SigningKey, header: &Value, claims: &Value) -> Result<String, Box<dyn Error>> {
    let input = format!("{}.{}", b64(header), b64(claims));
    let signature: Signature = key.try_sign(input.as_bytes())?;
    Ok(format!(
        "{input}.{}",
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    ))
}

fn unix(time: SystemTime) -> Result<u64, Box<dyn Error>> {
    Ok(time.duration_since(SystemTime::UNIX_EPOCH)?.as_secs())
}

fn set(signer: &Signer) -> PlatformKeys {
    let keys = PlatformKeys::new();
    keys.replace([(signer.kid().to_owned(), signer.public_key())]);
    keys
}

#[test]
fn the_assertion_reads_back_as_its_statement_and_is_no_internal_token() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let keys = set(&signer);
    let (member, principal, statement) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let submitted = now - Duration::from_secs(3600);
    let assertion = signer.statement_assertion(&StatementAssertion {
        issuer: ISSUER,
        member_id: member,
        principal_id: principal,
        groups: &["krishiv-statement"],
        actor: "platformd",
        statement_id: statement,
        submitted,
    })?;

    let (header, claims) = parts(&assertion)?;
    assert_eq!(header["typ"], ASSERTION_TYPE);
    assert_eq!(header["alg"], "ES256");
    assert_eq!(claims["iss"], ISSUER);
    assert_eq!(claims["aud"], member_audience(member));
    assert_eq!(claims["sub"], principal.to_string());
    assert_eq!(claims["groups"], json!(["krishiv-statement"]));
    assert_eq!(claims["act"], json!({ "sub": "platformd" }));
    assert_eq!(claims["scope"], format!("statement:{statement}"));
    assert_eq!(claims["jti"], statement.to_string());
    assert_eq!(claims["iat"], unix(submitted)?);
    assert_eq!(claims["exp"], unix(submitted)? + ASSERTION_LIFE.as_secs());
    assert!(claims.get("kind").is_none(), "an assertion has no kind");

    assert_eq!(
        keys.verify_assertion_at(&assertion, ISSUER, now)?,
        AssertedStatement {
            member_id: member,
            principal_id: principal,
            statement_id: statement,
        }
    );
    // Not an internal token: another `typ` and another issuer.
    let refused = keys.verify_at(&assertion, now).err().ok_or("internal")?;
    assert!(refused.contains("type"), "{refused}");
    // Another listener's issuer is refused.
    let other = keys
        .verify_assertion_at(&assertion, "http://127.0.0.1:7401/", now)
        .err()
        .ok_or("another issuer")?;
    assert!(other.contains("issuer"), "{other}");
    // A day after its submit time (plus the skew) it is refused.
    let late = submitted + ASSERTION_LIFE + SKEW + Duration::from_secs(1);
    let expired = keys
        .verify_assertion_at(&assertion, ISSUER, late)
        .err()
        .ok_or("expired")?;
    assert!(expired.contains("expired"), "{expired}");
    Ok(())
}

#[test]
fn the_statement_token_is_an_internal_token_of_its_statement() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let keys = set(&signer);
    let (org, workspace, member) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (statement, principal) = (Uuid::new_v4(), Uuid::new_v4());
    let minted = signer.statement_token(org, workspace, member, statement, principal, now)?;

    let claims = keys.verify_at(&minted, now)?;
    assert_eq!(claims["exp"], unix(now)? + STATEMENT_TOKEN_LIFE.as_secs());
    assert_eq!(STATEMENT_TOKEN_LIFE, Duration::from_secs(15 * 60));
    let caller = serde_json::from_value::<InternalClaims>(claims)?.caller()?;
    assert_eq!(caller.kind, TokenKind::Statement);
    assert_eq!(
        (caller.holder_id, caller.workspace_id, caller.org_id),
        (member, workspace, org)
    );
    assert_eq!(
        caller.statement,
        Some(StatementClaim {
            statement_id: statement,
            principal_id: principal
        })
    );

    // Neither a statement token nor a member's token is taken as an assertion.
    let member_token = signer.compute_internal_token(org, workspace, member, now)?;
    for internal in [&minted, &member_token] {
        let refused = keys
            .verify_assertion_at(internal, ISSUER, now)
            .err()
            .ok_or("an internal token as an assertion")?;
        assert!(refused.contains("type"), "{refused}");
    }
    Ok(())
}

#[test]
fn every_other_shape_of_assertion_is_refused() -> TestResult {
    let now = SystemTime::now();
    let at = unix(now)?;
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    let ours = SigningKey::from_slice(&bytes)?;
    let keys = PlatformKeys::new();
    keys.replace([(
        "k1".to_owned(),
        ours.verifying_key().to_sec1_bytes().into_vec(),
    )]);
    let (member, principal, statement) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let header = json!({ "alg": "ES256", "kid": "k1", "typ": "at+jwt" });
    let claims = json!({
        "iss": ISSUER, "aud": member_audience(member), "sub": principal.to_string(),
        "groups": ["g"], "act": { "sub": "platformd" }, "scope": format!("statement:{statement}"),
        "jti": statement.to_string(), "iat": at, "exp": at + 600,
    });
    keys.verify_assertion_at(&token(&ours, &header, &claims)?, ISSUER, now)?;

    let refused = |header: &Value, claims: &Value, why: &str| -> TestResult {
        let error = keys
            .verify_assertion_at(&token(&ours, header, claims)?, ISSUER, now)
            .err()
            .ok_or(format!("refused: {why}"))?;
        assert!(error.contains(why), "{why}: {error}");
        Ok(())
    };
    let with = |key: &str, value: Value| {
        let mut changed = claims.clone();
        changed[key] = value;
        changed
    };
    let without = |key: &str| {
        let mut changed = claims.clone();
        if let Some(map) = changed.as_object_mut() {
            map.remove(key);
        }
        changed
    };
    for typ in [json!("JWT"), json!("at+JWT"), Value::Null] {
        let mut h = header.clone();
        if typ.is_null() {
            if let Some(map) = h.as_object_mut() {
                map.remove("typ");
            }
        } else {
            h["typ"] = typ;
        }
        refused(&h, &claims, "type")?;
    }
    refused(&header, &with("iss", json!("platform")), "issuer")?;
    refused(&header, &with("kind", json!("compute")), "kind")?;
    refused(&header, &with("kind", json!("statement")), "kind")?;
    refused(
        &header,
        &with("aud", json!("krishiv-compute-internal")),
        "audience",
    )?;
    refused(
        &header,
        &with("aud", json!([member_audience(member)])),
        "audience",
    )?;
    refused(
        &header,
        &with("aud", json!("krishiv:member:nope")),
        "audience",
    )?;
    refused(&header, &without("aud"), "audience")?;
    refused(&header, &with("scope", json!("statement:nope")), "scope")?;
    refused(
        &header,
        &with("scope", json!(format!("job:{statement}"))),
        "scope",
    )?;
    refused(&header, &without("scope"), "scope")?;
    refused(
        &header,
        &with("jti", json!(Uuid::new_v4().to_string())),
        "jti",
    )?;
    refused(&header, &with("sub", json!("someone")), "sub")?;
    refused(&header, &without("act"), "act")?;
    refused(&header, &with("act", json!({ "sub": 3 })), "act")?;
    refused(
        &header,
        &with("exp", json!(at + ASSERTION_LIFE.as_secs() + 1)),
        "longer",
    )?;
    refused(&header, &with("exp", json!(at - 3600)), "expired")?;
    Ok(())
}
