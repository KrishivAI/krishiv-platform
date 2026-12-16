// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's tokens on the request path, run under CodSpeed in CI: signing a compute-internal token
//! (ES256) and checking one with [`PlatformKeys::verify_at`], the check every compute-internal call pays. Password
//! hashing (argon2id) is left out: it is slow on purpose. The signer's key lives in a scratch directory made here
//! and removed after; nothing reaches a database or the network.

#![expect(
    missing_docs,
    reason = "criterion_group! generates an undocumented function"
)]
#![expect(
    clippy::expect_used,
    reason = "bench fixtures: a fixture that does not build is a broken bench, found at once"
)]

use std::fs;
use std::hint::black_box;
use std::os::unix::fs::PermissionsExt as _;
use std::time::{Duration, SystemTime};

use criterion::{Criterion, criterion_group, criterion_main};
use krishiv_platform_identity::signer::Signer;
use krishiv_platform_identity::verifier::PlatformKeys;
use uuid::Uuid;

fn tokens(c: &mut Criterion) {
    let dir = tempfile::Builder::new()
        .prefix("krishiv-bench-signer-")
        .tempdir()
        .expect("scratch directory");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("0700");
    // A fixed clock: the token stays live for the whole run, whatever its length.
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_900_800);
    let (signer, _) = Signer::load_or_create(dir.path(), now).expect("signer");
    let keys = PlatformKeys::new();
    assert!(
        keys.replace([(signer.kid().to_owned(), signer.public_key())])
            .is_empty(),
        "the signer's key loads"
    );
    let (org, workspace, member) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let token = signer
        .compute_internal_token(org, workspace, member, now)
        .expect("token");
    assert!(keys.verify_at(&token, now).is_ok(), "the token verifies");
    // One character inside the signature changed (not its last, whose spare bits a strict decoder refuses before
    // any check): the ECDSA check itself refuses it.
    let at = token.len() - 20;
    let swap = if token.as_bytes()[at] == b'A' {
        "B"
    } else {
        "A"
    };
    let forged = format!("{}{swap}{}", &token[..at], &token[at + 1..]);
    assert!(
        keys.verify_at(&forged, now).is_err(),
        "the forged token fails"
    );

    let mut group = c.benchmark_group("platform_token");
    group.bench_function("sign_compute_internal", |b| {
        b.iter(|| signer.compute_internal_token(org, workspace, member, black_box(now)));
    });
    group.bench_function("verify", |b| {
        b.iter(|| keys.verify_at(black_box(&token), now));
    });
    group.bench_function("verify_bad_signature", |b| {
        b.iter(|| keys.verify_at(black_box(&forged), now));
    });
    group.finish();
}

criterion_group!(benches, tokens);
criterion_main!(benches);
