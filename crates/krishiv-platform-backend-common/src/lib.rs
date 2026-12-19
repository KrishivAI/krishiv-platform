// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the backends that run programs on this machine share: the `local` compute backend and the `local-process`
//! sandbox backend.
//!
//! - [`cgroup`]: one delegated cgroup per object and one for its log writer.
//! - [`files`]: whole-file replacement, private directories, and the fields of a small JSON record.
//! - [`procfs`]: which process a recorded pid is, and whether it still runs.
//! - [`tree`]: removal of a tree that customer code may have made unremovable.
//!
//! It knows neither backend interface: [`Error`] says which of three kinds a failure is, and each backend turns
//! that into its own error.

pub mod cgroup;
pub mod files;
pub mod procfs;
pub mod tree;

/// Why a step failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The configuration cannot work on this machine; a retry does not help.
    #[error("{0}")]
    Unusable(String),
    /// A file holds something that this program did not write.
    #[error("{0}")]
    Foreign(String),
    /// The machine did not answer now; a retry may.
    #[error("{0}")]
    Unavailable(String),
}

fn unusable(reason: impl Into<String>) -> Error {
    Error::Unusable(reason.into())
}

fn foreign(reason: impl Into<String>) -> Error {
    Error::Foreign(reason.into())
}

fn unavailable(what: &str, e: &std::io::Error) -> Error {
    Error::Unavailable(format!("{what}: {e}"))
}
