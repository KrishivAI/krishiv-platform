// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform extension-point suites (test-only, open or closed, passes).
//!
//! - [`suite`]: the `StorageBackend` suite (listing, delete, copy; the caller binding of isolation test 11).
//! - [`minio`]: a fresh bucket per test on a real MinIO, and requests signed with a vended key, for the isolation
//!   tests of `storage.md` (tests 2, 3, 7, 11). **A missing MinIO is a failure, never a skip:** without
//!   `KRISHIV_PLATFORM_TEST_S3_ENDPOINT` every MinIO test fails with a message that says so.
//! - [`http`]: a plain-HTTP/1.1 [`S3Transport`](krishiv_platform_ext::storage::S3Transport) for those tests (the
//!   product's client is `krishiv-platform-outbound`'s).
//! - The event sink suite: [`event_sink_suite`].
//! - The root key suite: [`root_key_suite`] and [`expect_root_error`].

mod event_sink;
pub mod http;
pub mod minio;
mod root_key;
pub mod suite;

pub use event_sink::event_sink_suite;
pub use root_key::{SuiteFailure, Want, expect_root_error, root_key_suite};

/// A suite failure: what was checked and what was found.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// `Err(message)` unless `condition` holds.
///
/// # Errors
/// `message` when `condition` is false.
pub fn ensure(condition: bool, message: impl Into<String>) -> Result<(), Error> {
    if condition {
        Ok(())
    } else {
        Err(message.into().into())
    }
}
