// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The hash of xtask's own sources (`Cargo.toml`, `build.rs`, every `*.rs` file under `src/`), shared by `build.rs`
//! (which bakes the hash of the sources it compiled into the binary) and `main` (which hashes the checkout it runs
//! in). FNV-1a 64 over each file's path relative to `xtask/` and its bytes, in sorted path order: std only, so the
//! build script needs no dependency. It detects a binary built from another checkout's sources, not tampering.
//! Only `*.rs` files under `src/` count, so an editor's swap file does not force a rebuild. The workspace
//! `Cargo.toml` and `Cargo.lock` are not hashed on purpose: a binary built with another branch's versions of
//! `serde`, `serde_json` or `toml` runs the same rules (the rules are xtask's code), and hashing the lock file would
//! rebuild xtask on every dependency bump anywhere in the workspace.

use std::path::{Path, PathBuf};

/// The hash of the sources under `xtask_dir`, or the error that stopped reading them.
pub(crate) fn source_hash(xtask_dir: &Path) -> std::io::Result<u64> {
    let mut files = vec![xtask_dir.join("Cargo.toml"), xtask_dir.join("build.rs")];
    collect(&xtask_dir.join("src"), &mut files)?;
    files.sort();
    let mut hash = Fnv::new();
    for file in &files {
        let rel = file.strip_prefix(xtask_dir).unwrap_or(file);
        hash.write(rel.to_string_lossy().as_bytes());
        hash.write(&[0]);
        let bytes = std::fs::read(file)?;
        hash.write(&(bytes.len() as u64).to_le_bytes());
        hash.write(&bytes);
    }
    Ok(hash.0)
}

/// Every `*.rs` file under `dir`, recursively (the build script also uses it for `rerun-if-changed`).
pub(crate) fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

struct Fnv(u64);

impl Fnv {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}
