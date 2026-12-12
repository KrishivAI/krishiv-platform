// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Bakes the hash of the xtask sources this build compiles into the binary (`XTASK_SOURCE_HASH`), so `main` can tell
//! when the binary in a shared `CARGO_TARGET_DIR` (two local checkouts; CI runners each have their own) was built from
//! another checkout (`source_hash.rs`).

#[path = "src/source_hash.rs"]
mod source_hash;

use std::path::Path;

fn main() {
    // Read at run time, never `env!`: the build-script binary itself can be another checkout's build in a shared
    // target folder, and cargo sets the variable to this checkout's package on every run.
    let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        println!("cargo::error=CARGO_MANIFEST_DIR is not set");
        return;
    };
    let dir = Path::new(&dir);
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src");
    let mut files = Vec::new();
    if source_hash::collect(&dir.join("src"), &mut files).is_ok() {
        for f in &files {
            println!("cargo::rerun-if-changed={}", f.display());
        }
    }
    match source_hash::source_hash(dir) {
        Ok(hash) => println!("cargo::rustc-env=XTASK_SOURCE_HASH={hash:016x}"),
        Err(e) => println!("cargo::error=xtask sources unreadable: {e}"),
    }
}
