// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One table update of an Iceberg commit request.
#![no_main]

use krishiv_platform_catalog::iceberg::commit::updates::Update;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(value) = serde_json::from_slice(data) {
        let _ = Update::from_value(value);
    }
});
