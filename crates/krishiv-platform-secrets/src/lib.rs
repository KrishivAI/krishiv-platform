// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The secrets module: envelope encryption of secret values under three
//! key levels (root, organization key, data key), all AES-256-GCM with fresh random nonces.
//!
//! - [`value`]: [`SecretValue`], the plain value (never printed), and the 64 KiB cap.
//! - [`seal`]: [`Sealed`] bytes kept in callers' tables, and the closed list of their purposes.
//! - [`keys`]: [`Secrets`], the organization keys: first use, the wrap count, rotation, retirement; also the start
//!   check of the roots, `seal`/`open` and the housekeeping that moves keys after a rotation.
//! - [`store`]: writing, rotating and resolving a workspace's secrets.
//! - [`file_root`]: the root key in a file, for installs without a key service.
//! - [`housekeeping`]: one pass of the rotations.
//! - [`webhook`]: a webhook's generated signing secret.
//! - [`error`]: the store's failures.

mod aad;
mod checks;
mod envelope;
pub mod error;
pub mod file_root;
pub mod housekeeping;
pub mod keys;
mod rewrap;
pub mod seal;
mod sealing;
pub mod store;
pub mod value;
pub mod webhook;

pub use checks::{checked_roots, install_id};
pub use error::SecretError;
pub use keys::{ActiveKey, Secrets};
pub use rewrap::{Batch, RootMoves};
pub use seal::{Purpose, Sealed};
pub use store::{Binding, SecretId, insert_secret, insert_waiting_version, rotate_secret};
pub use value::{MAX_VALUE_LEN, SecretValue};
