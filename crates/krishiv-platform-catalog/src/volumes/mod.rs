// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Volumes and their files.

pub mod api;
pub mod commit_read;
pub mod copy_loop;
pub mod copy_mark;
pub mod copy_worker;
pub mod create;
pub mod credentials_route;
pub mod files;
pub mod git;
pub mod handles;
pub mod hidden;
pub mod keeper;
pub mod load_copy;
pub mod load_sweep;
pub mod move_route;
pub mod moves;
pub mod path;
pub mod put_back;
mod records;
pub mod restore;
pub mod restore_route;
pub mod route;
pub mod share_sweep;
pub mod staging;
pub mod staging_sweep;
mod sweep_lease;
pub mod upload_route;
pub mod upload_sweep;
pub mod uploads;
pub mod version_trim;
pub mod versions;
pub mod versions_route;

pub use path::{FilePath, VolumePath, VolumePathError};
