// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `platform` verifier (`verifier.rs`): a token the signer mints passes and reads as its member; every other
//! shape is refused: another algorithm, no or an unknown `kid` (which asks for a reload), `crit`, another `typ`, a
//! signature by another key or over other bytes, another issuer, no `sub`, `exp` or `iat`, past its end or issued
//! ahead beyond the skew, and anything with an empty key set. The loader: the owner's ask loads at once, an unknown
//! `kid`'s waits out the bound, and a failed load keeps the set.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::{InternalClaims, TokenKind};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::verifier::{PlatformKeys, SKEW};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An owner-only directory of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-verifier-{}", Uuid::new_v4()));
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

fn b64(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

/// A compact JWS of `header` and `claims` under `key`.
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

fn key() -> Result<SigningKey, Box<dyn Error>> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(SigningKey::from_slice(&bytes)?)
}

fn sec1(key: &SigningKey) -> Vec<u8> {
    key.verifying_key().to_sec1_bytes().into_vec()
}

#[test]
fn the_signers_token_passes_and_reads_as_its_member() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let keys = PlatformKeys::new();
    let (org, workspace, member) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let minted = signer.compute_internal_token(org, workspace, member, now)?;
    assert!(
        keys.verify_at(&minted, now).is_err(),
        "an empty set refuses"
    );

    assert!(
        keys.replace([(signer.kid().to_owned(), signer.public_key())])
            .is_empty()
    );
    let claims = keys.verify_at(&minted, now)?;
    let caller = serde_json::from_value::<InternalClaims>(claims)?.caller()?;
    assert_eq!(caller.kind, TokenKind::Compute);
    assert_eq!(
        (caller.holder_id, caller.workspace_id, caller.org_id),
        (member, workspace, org)
    );

    // Ten minutes of life plus the skew; past that it is refused.
    let late = now + Duration::from_secs(10 * 60) + SKEW - Duration::from_secs(1);
    keys.verify_at(&minted, late)?;
    let expired = keys
        .verify_at(&minted, late + Duration::from_secs(2))
        .err()
        .ok_or("expired")?;
    assert!(expired.contains("expired"), "{expired}");

    // A key that does not decode is left out and named; the set is the rest.
    let bad = keys.replace([
        ("bad".to_owned(), vec![4, 1, 2]),
        (signer.kid().to_owned(), signer.public_key()),
    ]);
    assert_eq!(bad, ["bad"]);
    keys.verify_at(&minted, now)?;
    Ok(())
}

#[test]
fn every_other_shape_is_refused() -> TestResult {
    let now = SystemTime::now();
    let at = unix(now)?;
    let (ours, theirs) = (key()?, key()?);
    let keys = PlatformKeys::new();
    keys.replace([("k1".to_owned(), sec1(&ours))]);
    let header = json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" });
    let claims = json!({ "iss": "platform", "sub": "m", "iat": at, "exp": at + 600, "aud": "x" });
    keys.verify_at(&token(&ours, &header, &claims)?, now)?;

    let refused = |header: Value, claims: Value, signer: &SigningKey, why: &str| -> TestResult {
        let error = keys
            .verify_at(&token(signer, &header, &claims)?, now)
            .err()
            .ok_or(format!("refused: {why}"))?;
        assert!(error.contains(why), "{why}: {error}");
        Ok(())
    };
    let with = |base: &Value, key: &str, value: Value| {
        let mut changed = base.clone();
        changed[key] = value;
        changed
    };
    let without = |base: &Value, key: &str| {
        let mut changed = base.clone();
        changed.as_object_mut().map(|m| m.remove(key));
        changed
    };

    refused(
        with(&header, "alg", "HS256".into()),
        claims.clone(),
        &ours,
        "ES256",
    )?;
    refused(
        with(&header, "alg", "none".into()),
        claims.clone(),
        &ours,
        "ES256",
    )?;
    refused(without(&header, "kid"), claims.clone(), &ours, "no `kid`")?;
    refused(
        with(&header, "kid", "k2".into()),
        claims.clone(),
        &ours,
        "no `platform` key",
    )?;
    refused(
        with(&header, "crit", json!(["exp"])),
        claims.clone(),
        &ours,
        "crit",
    )?;
    refused(
        with(&header, "typ", "at+jwt".into()),
        claims.clone(),
        &ours,
        "JWT",
    )?;
    refused(header.clone(), claims.clone(), &theirs, "does not verify")?;
    refused(
        header.clone(),
        with(&claims, "iss", "app-identity".into()),
        &ours,
        "issuer",
    )?;
    refused(header.clone(), without(&claims, "iss"), &ours, "issuer")?;
    refused(header.clone(), without(&claims, "sub"), &ours, "`sub`")?;
    refused(header.clone(), without(&claims, "exp"), &ours, "`exp`")?;
    refused(header.clone(), without(&claims, "iat"), &ours, "`iat`")?;
    refused(
        header.clone(),
        with(&claims, "exp", "soon".into()),
        &ours,
        "exp",
    )?;
    let past = with(&claims, "exp", (at - SKEW.as_secs() - 1).into());
    refused(header.clone(), past, &ours, "expired")?;
    let ahead = with(&claims, "iat", (at + SKEW.as_secs() + 1).into());
    refused(header.clone(), ahead, &ours, "future")?;
    let not_yet = with(&claims, "nbf", (at + SKEW.as_secs() + 1).into());
    refused(header.clone(), not_yet, &ours, "not valid yet")?;
    let within = with(&claims, "iat", (at + SKEW.as_secs()).into());
    keys.verify_at(&token(&ours, &header, &within)?, now)?;

    // Bytes changed after signing; not three parts; parts that are not JSON objects.
    let good = token(&ours, &header, &claims)?;
    let (signed, signature) = good.rsplit_once('.').ok_or("parts")?;
    let other = b64(&with(&claims, "sub", "n".into()));
    let (head, _) = signed.split_once('.').ok_or("parts")?;
    let swapped = format!("{head}.{other}.{signature}");
    assert!(keys.verify_at(&swapped, now).is_err(), "claims swapped");
    assert!(keys.verify_at(signed, now).is_err(), "two parts");
    assert!(
        keys.verify_at(&format!("{good}.x"), now).is_err(),
        "four parts"
    );
    let array = format!("{}.{}.{signature}", b64(&json!([1])), b64(&claims));
    assert!(
        keys.verify_at(&array, now).is_err(),
        "a header that is not an object"
    );
    Ok(())
}

/// One load's answer: the published keys (`kid`, SEC1) or why the load failed.
type Rows = Result<Vec<(String, Vec<u8>)>, String>;

/// What a test loader answers: the rows of the next load, how many loads ran, and what the loader logged.
#[derive(Clone)]
struct Loads {
    rows: Arc<Mutex<Rows>>,
    count: Arc<AtomicUsize>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Default for Loads {
    fn default() -> Self {
        Self {
            rows: Arc::new(Mutex::new(Ok(Vec::new()))),
            count: Arc::default(),
            log: Arc::default(),
        }
    }
}

impl Loads {
    fn set(&self, rows: Rows) {
        *self.rows.lock().unwrap_or_else(PoisonError::into_inner) = rows;
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Runs `keys`' loader over these loads: `every` an hour, so only an ask reloads; `at_most` the unknown-`kid` bound.
    fn spawn(
        &self,
        keys: &PlatformKeys,
        at_most: Duration,
    ) -> tokio::task::JoinHandle<std::convert::Infallible> {
        let (load, log) = (self.clone(), self.log.clone());
        tokio::spawn(keys.clone().run_with(
            move || {
                let load = load.clone();
                async move {
                    load.count.fetch_add(1, Ordering::SeqCst);
                    load.rows
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                }
            },
            HOUR,
            at_most,
            move |line: &str| {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line.to_owned());
            },
        ))
    }

    /// Waits (at most 5 s) until `n` loads ran.
    async fn reach(&self, n: usize) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.count() < n {
            if Instant::now() > deadline {
                return Err(format!("{} loads, not {n}", self.count()).into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
}

const HOUR: Duration = Duration::from_secs(60 * 60);

/// The owner's ask after it publishes a key loads at once, even right after a load and with the unknown-`kid` bound
/// an hour long: the member's first token is admitted without waiting out the bound (review of d61394433, F1).
#[tokio::test]
async fn the_owners_ask_loads_at_once_and_an_unknown_kid_waits_out_the_bound() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (signer, _) = Signer::load_or_create(&dir.0, now)?;
    let minted =
        signer.compute_internal_token(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), now)?;
    let keys = PlatformKeys::new();
    let loads = Loads::default();
    let loader = loads.spawn(&keys, HOUR);
    loads.reach(1).await?;

    // An unknown `kid` right after a load asks, but nothing loads before the bound.
    let refused = keys.verify_at(&minted, now).err().ok_or("refused")?;
    assert!(refused.contains("no `platform` key"), "{refused}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(loads.count(), 1, "an unknown kid reloads within the bound");

    // The key is published; the owner's ask loads it at once.
    loads.set(Ok(vec![(signer.kid().to_owned(), signer.public_key())]));
    keys.reload_soon();
    loads.reach(2).await?;
    keys.verify_at(&minted, now)?;

    // And again right after that load: the owner's ask is never bound.
    keys.reload_soon();
    loads.reach(3).await?;
    loader.abort();
    Ok(())
}

/// A failed load keeps the set it had and is logged.
#[tokio::test]
async fn a_failed_load_keeps_the_set_it_had() -> TestResult {
    let key = key()?;
    let minted = token(
        &key,
        &json!({"alg": "ES256", "kid": "k1"}),
        &json!({"iss": "platform", "sub": "m", "iat": unix(SystemTime::now())?,
                "exp": unix(SystemTime::now())? + 600}),
    )?;
    let keys = PlatformKeys::new();
    let loads = Loads::default();
    loads.set(Ok(vec![("k1".to_owned(), sec1(&key))]));
    let loader = loads.spawn(&keys, HOUR);
    loads.reach(1).await?;
    keys.verify_at(&minted, SystemTime::now())?;

    loads.set(Err("the database is gone".to_owned()));
    keys.reload_soon();
    loads.reach(2).await?;
    keys.verify_at(&minted, SystemTime::now())?;
    let log = loads
        .log
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(
        log,
        ["the platform keys were not reloaded: the database is gone"]
    );
    loader.abort();
    Ok(())
}

/// An unknown `kid`'s ask does reload once the bound is over (here 300 ms), and only then.
#[tokio::test]
async fn an_unknown_kid_reloads_once_the_bound_is_over() -> TestResult {
    let key = key()?;
    let minted = token(
        &key,
        &json!({"alg": "ES256", "kid": "k1"}),
        &json!({"iss": "platform", "sub": "m", "iat": unix(SystemTime::now())?,
                "exp": unix(SystemTime::now())? + 600}),
    )?;
    let keys = PlatformKeys::new();
    let loads = Loads::default();
    // Taken before the first load, so the reload's distance from it is never less than from the
    // first load: a busy runner that delays the ask cannot shrink it below the bound.
    let started = Instant::now();
    let loader = loads.spawn(&keys, Duration::from_millis(300));
    loads.reach(1).await?;
    loads.set(Ok(vec![("k1".to_owned(), sec1(&key))]));
    assert!(keys.verify_at(&minted, SystemTime::now()).is_err());
    loads.reach(2).await?;
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "reloaded {:?} after the loader started, inside the bound",
        started.elapsed()
    );
    keys.verify_at(&minted, SystemTime::now())?;
    loader.abort();
    Ok(())
}
