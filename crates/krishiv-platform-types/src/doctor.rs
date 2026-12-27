// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `platformd doctor` asks of an installation: one small trait a crate implements for each thing it can check
//! on its own host. A check only reads. Its texts hold no secret, address, path or name of a person, so they are
//! fixed sentences and never an error's own words.

use std::future::Future;
use std::pin::Pin;

/// How one check ended, the worst last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckStatus {
    /// Nothing to do.
    Ok,
    /// The installation works; something should be looked at.
    Warning,
    /// Something does not work, or could not be read.
    Failure,
}

impl CheckStatus {
    /// The word in the output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Failure => "failure",
        }
    }
}

/// A check's answer: its status, the reason, and the fix when there is something to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The status.
    pub status: CheckStatus,
    /// What was found.
    pub reason: &'static str,
    /// What to do, `None` for [`CheckStatus::Ok`].
    pub fix: Option<&'static str>,
}

impl Finding {
    /// Nothing to do.
    #[must_use]
    pub const fn ok(reason: &'static str) -> Self {
        Self {
            status: CheckStatus::Ok,
            reason,
            fix: None,
        }
    }

    /// Something to look at.
    #[must_use]
    pub const fn warning(reason: &'static str, fix: &'static str) -> Self {
        Self {
            status: CheckStatus::Warning,
            reason,
            fix: Some(fix),
        }
    }

    /// Something that does not work.
    #[must_use]
    pub const fn failure(reason: &'static str, fix: &'static str) -> Self {
        Self {
            status: CheckStatus::Failure,
            reason,
            fix: Some(fix),
        }
    }
}

/// A check's future.
pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = Finding> + Send + 'a>>;

/// One check of an installation.
pub trait Check: Send + Sync {
    /// A stable name, lowercase ASCII words joined by `-`.
    fn name(&self) -> &'static str;

    /// Runs the check. It changes nothing. The caller bounds its time.
    fn run(&self) -> CheckFuture<'_>;
}
