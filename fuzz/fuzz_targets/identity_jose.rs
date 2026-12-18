// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A provider's key set and ID token, as `jose` reads them: the input is `key set NUL token`.
#![no_main]

use krishiv_platform_identity::jose::{Expected, parse_jwks, verify_id_token};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut parts = data.splitn(2, |b| *b == 0);
    let keys = parse_jwks(parts.next().unwrap_or_default()).unwrap_or_default();
    let token = String::from_utf8_lossy(parts.next().unwrap_or_default());
    let expected = Expected {
        issuer: "https://issuer.example",
        client_id: "client",
        now: jiff::Timestamp::UNIX_EPOCH,
    };
    let _ = verify_id_token(&token, &keys, &expected);
});
