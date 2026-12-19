// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What every journey step shares.

use std::error::Error;

/// The result of a journey test.
pub(crate) type Step = Result<(), Box<dyn Error>>;

/// A step whose body is not written: it fails, naming the PR that brings what it needs. Every caller is `#[ignore]`d with
/// the same PR, so the run lists the skeleton and the gate does not fail on it.
pub(crate) fn pending(pr: &str, what: &str) -> Step {
    Err(format!("not built yet ({pr}): {what}").into())
}
