// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store's checks for `platformd doctor`: each pool's database role, and the schema against a release. They
//! only read, and they answer in fixed sentences: a database's own error may hold a host or a user name.

use krishiv_platform_types::doctor::{Check, CheckFuture, Finding};

use crate::migrate::{self, Release, SchemaCompat};
use crate::{Store, StoreError};

/// The server's limits on the schema read, so a locked table gives an answer.
const READ_TIMEOUT: &str =
    "SET LOCAL lock_timeout = '1500ms'; SET LOCAL statement_timeout = '1500ms'";

/// Each pool connects, as its own role, and the role cannot skip row security ([`Store::verify`]).
#[derive(Debug)]
pub struct DatabaseRoles<'a>(pub &'a Store);

impl Check for DatabaseRoles<'_> {
    fn name(&self) -> &'static str {
        "database-roles"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            match self.0.verify().await {
                Ok(()) => Finding::ok("every database pool connects as its own role"),
                Err(StoreError::Schema(_)) => Finding::failure(
                    "a database pool is not connected as its own role, or the role may skip row security",
                    "give each database URL file the role made for it; `platformd serve` names the pool",
                ),
                Err(_) => Finding::failure(
                    "the database cannot be reached, or refuses a pool's login",
                    "check that the database runs and that the database URL files are current",
                ),
            }
        })
    }
}

/// The schema is one a binary of this release may serve on.
#[derive(Debug)]
pub struct DatabaseSchema<'a> {
    /// The store.
    pub store: &'a Store,
    /// The release of the binary that asks.
    pub release: Release,
}

impl DatabaseSchema<'_> {
    async fn read(&self) -> Result<Option<SchemaCompat>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        sqlx::raw_sql(READ_TIMEOUT).execute(&mut *tx).await?;
        let compat = migrate::schema_compat(&mut tx).await?;
        tx.rollback().await?;
        Ok(compat)
    }
}

impl Check for DatabaseSchema<'_> {
    fn name(&self) -> &'static str {
        "database-schema"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(async move {
            match self.read().await {
                Ok(Some(compat)) if compat.admits(self.release) => {
                    Finding::ok("the database schema fits this release")
                }
                Ok(Some(_)) => Finding::failure(
                    "the database schema does not fit this release",
                    "run the release the schema was made for, or migrate with `platformd migrate`",
                ),
                Ok(None) => Finding::failure(
                    "the database holds no schema",
                    "run `platformd migrate`, then `platformd init`",
                ),
                Err(_) => Finding::failure(
                    "the database schema cannot be read",
                    "check that the database runs and that the database URL files are current",
                ),
            }
        })
    }
}
