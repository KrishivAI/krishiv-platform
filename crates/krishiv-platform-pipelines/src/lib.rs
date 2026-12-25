// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines: their records, files, versions and rights.
//!
//! A pipeline is a set of SQL, Python and YAML files that the engine turns into tables. This crate keeps the files and
//! says who may see and change them. It never runs Python and never reads the engine's state.

pub mod api;
mod checks;
pub mod pipelines;
pub mod project;
mod record;
mod routes;
pub mod seams;
pub mod storage;

use krishiv_platform_store::owned::OwnedKind;

pub use checks::NOT_FOUND;
pub use pipelines::Pipelines;
pub use routes::{entries, mount};

/// The rows whose owner this crate keeps.
pub const OWNED_KINDS: &[OwnedKind] = &[OwnedKind {
    table: "pipelines",
    kind: "'pipeline'",
    owner: "owner_principal",
    touch: "version = version + 1, updated_at = now()",
    live: "deleted_at IS NULL",
}];
