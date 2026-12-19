// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The text forms a request or a setting brings: a token and a secret reference.
#![no_main]

use krishiv_platform_identity::{secret_ref, token};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let _ = token::parse(text);
    let _ = secret_ref::parse(text);
});
