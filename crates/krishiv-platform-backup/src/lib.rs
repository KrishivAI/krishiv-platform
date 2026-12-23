// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backup of the platform's database as files in an object store (0.3 backup design, section 3).
//!
//! A backup is one stream (its [`Facts`], then `pg_dump`'s custom format), encrypted with [`age`], cut into parts of
//! at most [`PART_BYTES`] and followed by a signed [`Manifest`], which is written last: a backup without a manifest is
//! not a backup.
//!
//! Two key pairs, and no machine holds both private halves:
//!
//! - the worker's file ([`WorkerKeys`]) can encrypt and sign: it cannot read any backup;
//! - the [`Kit`], kept by the admin off the machine, can check and decrypt: it cannot sign one.
//!
//! This crate has no database and starts no process; the worker in `platformd` does both.

mod error;
mod keep;
mod keys;
mod kit;
mod manifest;
mod open;
mod place;
mod seal;
mod vault;

pub use error::BackupError;
pub use keep::{KeepRecord, Kept, Why, abandoned, expired};
pub use keys::{Fingerprint, WorkerKeys, new_keys};
pub use kit::Kit;
pub use manifest::{MANIFEST_FORMAT, Manifest, Part, fetch_manifest, own_manifest, put_manifest};
pub use open::{Opened, open};
pub use place::Place;
pub use seal::{Facts, PART_BYTES, RowCounts, Sealer, read_back};
pub use vault::{Vault, remove};
