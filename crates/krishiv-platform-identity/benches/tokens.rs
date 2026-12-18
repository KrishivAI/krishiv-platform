// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's tokens on the request path: signing a compute-internal token (ES256) and checking one with
//! [`PlatformKeys::verify_at`], the check every compute-internal call pays. Password hashing (argon2id) is left out:
//! it is slow on purpose. The signer's key lives in a scratch directory made here and removed after; nothing reaches
//! a database or the network. Run with `cargo bench -p krishiv-platform-identity`; CI measures them with CodSpeed.

#![expect(
    clippy::expect_used,
    reason = "benchmarks: a fixture that does not build is the benchmark failing"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, SystemTime};

use divan::{Bencher, black_box};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::verifier::PlatformKeys;
use uuid::Uuid;

fn main() {
    divan::main();
}

/// A fixed clock: the token stays live for the whole run, whatever its length.
fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_900_800)
}

struct Fixture {
    _dir: tempfile::TempDir,
    signer: Signer,
    keys: PlatformKeys,
    ids: (Uuid, Uuid, Uuid),
}

fn fixture() -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix("krishiv-bench-signer-")
        .tempdir()
        .expect("scratch directory");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("0700");
    let (signer, _) = Signer::load_or_create(dir.path(), now()).expect("signer");
    let keys = PlatformKeys::new();
    assert!(
        keys.replace([(signer.kid().to_owned(), signer.public_key())])
            .is_empty(),
        "the signer's key loads"
    );
    Fixture {
        _dir: dir,
        signer,
        keys,
        ids: (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)),
    }
}

/// Signing a compute-internal token.
#[divan::bench]
fn sign_compute_internal(bencher: Bencher<'_, '_>) {
    let f = fixture();
    let (org, workspace, member) = f.ids;
    bencher.bench(|| {
        f.signer
            .compute_internal_token(org, workspace, member, black_box(now()))
    });
}

/// Checking a good token.
#[divan::bench]
fn verify(bencher: Bencher<'_, '_>) {
    let f = fixture();
    let (org, workspace, member) = f.ids;
    let token = f
        .signer
        .compute_internal_token(org, workspace, member, now())
        .expect("token");
    assert!(
        f.keys.verify_at(&token, now()).is_ok(),
        "the token verifies"
    );
    bencher.bench(|| f.keys.verify_at(black_box(&token), now()));
}

/// Refusing a token whose signature differs by one character (not the last, whose spare bits a strict decoder
/// refuses before any check): the ECDSA check itself refuses it.
#[divan::bench]
fn verify_bad_signature(bencher: Bencher<'_, '_>) {
    let f = fixture();
    let (org, workspace, member) = f.ids;
    let token = f
        .signer
        .compute_internal_token(org, workspace, member, now())
        .expect("token");
    let at = token.len() - 20;
    let swap = if token.as_bytes()[at] == b'A' {
        "B"
    } else {
        "A"
    };
    let forged = format!("{}{swap}{}", &token[..at], &token[at + 1..]);
    assert!(
        f.keys.verify_at(&forged, now()).is_err(),
        "the forged token fails"
    );
    bencher.bench(|| f.keys.verify_at(black_box(&forged), now()));
}
