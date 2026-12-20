// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The secrets module : envelope encryption of secret values under three
//! key levels (root, organization key, data key), all AES-256-GCM with fresh random nonces.
//!
//! **Shapes (CR1-S):** the types other topics build on. The envelope, the file root, the organization keys, the read
//! and write paths, `seal`/`open` and the rewrap come with CR1-T.
//!
//! - [`value`]: [`SecretValue`], the plain value (never printed), and the 64 KiB cap.
//! - [`seal`]: [`Sealed`] bytes kept in callers' tables, and the closed list of their purposes.
//! - [`webhook`]: a webhook's generated signing secret.
//! - [`error`]: the store's failures.

pub mod error;
pub mod seal;
pub mod value;
pub mod webhook;

pub use error::SecretError;
pub use seal::{Purpose, Sealed};
pub use value::{MAX_VALUE_LEN, SecretValue};
