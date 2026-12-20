// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend's error values: one constructor per [`BackendError`] class, a spawn failure sorted into
//! retried or not, a cgroup that does not empty, and two errors joined into one.

use std::io;
use std::path::Path;

use rustix::io::Errno;

use super::KILL_WAIT;
use crate::backend::{BackendError, MemberId};

pub(super) fn unavailable(what: &str, e: &io::Error) -> BackendError {
    BackendError::Unavailable {
        reason: format!("{what}: {e}"),
    }
}

pub(super) fn foreign(reason: impl Into<String>) -> BackendError {
    BackendError::ForeignRef {
        reason: reason.into(),
    }
}

pub(super) fn invalid(reason: impl Into<String>) -> BackendError {
    BackendError::Invalid {
        reason: reason.into(),
    }
}

/// The shared crate's error as this backend's: the same class and the same text.
pub(super) fn shared(e: krishiv_platform_backend_common::Error) -> BackendError {
    use krishiv_platform_backend_common::Error;
    match e {
        Error::Unusable(reason) => BackendError::Invalid { reason },
        Error::Foreign(reason) => BackendError::ForeignRef { reason },
        Error::Unavailable(reason) => BackendError::Unavailable { reason },
    }
}

pub(super) fn still_populated(m: MemberId) -> BackendError {
    BackendError::Unavailable {
        reason: format!(
            "member {m}: its cgroup still holds processes {KILL_WAIT:?} after cgroup.kill"
        ),
    }
}

/// `e` with `other`'s message added to its reason: the first error stays the answer and its class.
pub(super) fn also(e: BackendError, other: &BackendError) -> BackendError {
    match e {
        BackendError::Invalid { reason } => BackendError::Invalid {
            reason: format!("{reason}; then {other}"),
        },
        BackendError::Unavailable { reason } => BackendError::Unavailable {
            reason: format!("{reason}; then {other}"),
        },
        BackendError::ForeignRef { reason } => BackendError::ForeignRef {
            reason: format!("{reason}; then {other}"),
        },
        e => e,
    }
}

/// A spawn failure: the machine's state (`EAGAIN`, `ENOMEM`: retried) or the spec's (anything else: not).
pub(super) fn spawn_error(binary: &Path, e: &io::Error) -> BackendError {
    match Errno::from_io_error(e) {
        Some(Errno::AGAIN | Errno::NOMEM) => unavailable(&format!("spawn {}", binary.display()), e),
        _ => invalid(format!("{}: {e}", binary.display())),
    }
}
