// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The start check of `catalog.md` : the database's keys were made with this build's fold
//! ([`crate::FOLD_VERSION`]), or the catalog does not start. A build with another fold would write keys of its own
//! beside the stored ones, and lookups would miss rows.

use sqlx::PgConnection;

use crate::names::{FOLD_VERSION, FOLD_VERSION_SETTING};

/// Why the catalog cannot start on this database.
#[derive(Debug, thiserror::Error)]
pub enum FoldVersionError {
    /// The database holds no fold version: its catalog migration has not run.
    #[error("the database holds no `{FOLD_VERSION_SETTING}`: run the migrations first")]
    Missing,
    /// The database's keys were made with another fold version.
    #[error(
        "the database's name keys are of fold version `{stored}` and this build's are of version {built}: a \
         build of the same fold version, or the migration that recomputes every `name_key`, is needed"
    )]
    Differs {
        /// The stored value.
        stored: String,
        /// This build's [`FOLD_VERSION`].
        built: u32,
    },
    /// The setting could not be read.
    #[error("reading `{FOLD_VERSION_SETTING}`: {0}")]
    Store(#[from] sqlx::Error),
}

/// Reads `catalog.fold_version` from `install_settings` and refuses any value but this build's.
///
/// # Errors
/// [`FoldVersionError`] when the value is missing or another, or the read fails.
pub async fn check_fold_version(conn: &mut PgConnection) -> Result<(), FoldVersionError> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1")
            .bind(FOLD_VERSION_SETTING)
            .fetch_optional(conn)
            .await?;
    match stored {
        None => Err(FoldVersionError::Missing),
        Some(stored) if stored == FOLD_VERSION.to_string() => Ok(()),
        Some(stored) => Err(FoldVersionError::Differs {
            stored,
            built: FOLD_VERSION,
        }),
    }
}
