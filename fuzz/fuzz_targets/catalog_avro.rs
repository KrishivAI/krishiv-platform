// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Avro files of an Iceberg commit: a client writes them, the commit check reads them.
#![no_main]

use krishiv_platform_catalog::iceberg::commit::manifest::{ManifestError, manifest, manifest_list};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = manifest_list(data);
    let _ = manifest::<ManifestError>(data, |_| Ok(()));
});
