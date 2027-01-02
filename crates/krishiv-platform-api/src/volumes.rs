// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! May a principal read a volume? A job that starts when a file arrives asks when its trigger is saved and again
//! each time it fires. `platformd` answers from the catalog and the access decision, so the module that asks
//! depends on neither.

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::{ApiError, ErrorCode};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::Caller;

/// The future of a [`VolumeReader`] question.
pub type VolumeFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// A folder of a volume that its asker may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedVolume {
    /// The volume.
    pub volume_id: Uuid,
    /// The folder inside it, without a trailing `/`; empty for the volume's root.
    pub prefix: String,
}

/// Answers what a principal may read of the workspace's volumes.
pub trait VolumeReader: Send + Sync + 'static {
    /// The volume and folder that `path` (`/Volumes/<catalog>/<schema>/<volume>[/<folder>]` or `vol://…`) names,
    /// if `caller` may read it. `None` both when there is no such volume and when the caller may not read it, so an
    /// answer does not say which.
    ///
    /// # Errors
    /// The question could not be answered.
    fn resolve<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, Option<WatchedVolume>>;

    /// Whether `caller` is active and may read the volume now; `false` when the volume is gone.
    ///
    /// # Errors
    /// The question could not be answered.
    fn may_read<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
    ) -> VolumeFuture<'a, bool>;
}

/// Answers what a file of a volume holds, by its SHA-256.
pub trait FileHashes: Send + Sync + 'static {
    /// The SHA-256 of the file that `path` (`/Volumes/<catalog>/<schema>/<volume>/<file>` or `vol://…`) names, read as
    /// `caller`, as 64 lower-case hexadecimal digits.
    ///
    /// # Errors
    /// `invalid_request` with the reason for a file that is not there, that the caller may not read or that is too
    /// large to run; else the question could not be answered.
    fn sha256<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, String>;
}

/// The SHA-256 of `bytes` as [`FileHashes`] writes it.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Reads nothing: the answer of a composition that has no volumes, so nothing is watched without a real decision.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoVolumes;

impl VolumeReader for NoVolumes {
    fn resolve<'a>(
        &'a self,
        _: &'a Caller,
        _: Uuid,
        _: &'a str,
    ) -> VolumeFuture<'a, Option<WatchedVolume>> {
        Box::pin(async { Ok(None) })
    }

    fn may_read<'a>(&'a self, _: &'a Caller, _: Uuid, _: Uuid) -> VolumeFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl FileHashes for NoVolumes {
    fn sha256<'a>(&'a self, _: &'a Caller, _: Uuid, _: &'a str) -> VolumeFuture<'a, String> {
        Box::pin(async {
            Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "This install has no store for volumes, where a python task's file lies.",
            ))
        })
    }
}
