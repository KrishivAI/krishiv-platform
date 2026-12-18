// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The names a caller writes: storage locations, volume paths, Iceberg warehouses, prefixes and page tokens.
#![no_main]

use krishiv_platform_catalog::iceberg::address::{PageToken, Prefix, Warehouse};
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::volumes::path::VolumePath;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let _ = Location::parse(text);
    let _ = VolumePath::parse(text);
    let _ = Warehouse::parse(text);
    let _ = Prefix::parse(text);
    let _ = PageToken::decode(text, uuid::Uuid::nil());
});
