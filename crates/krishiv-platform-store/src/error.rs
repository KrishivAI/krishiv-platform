// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The store's error.

/// What went wrong in the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database refused or could not be reached.
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    /// A migration could not be applied.
    #[error("migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// The schema is one this binary may not run on, or may not migrate from.
    #[error("schema: {0}")]
    Schema(String),
    /// An input the store refuses (a bad label, a value that may not change).
    #[error("{0}")]
    Refused(String),
    /// A release text is not `<major>.<minor>`.
    #[error("release `{0}` is not <major>.<minor>")]
    Release(String),
}
