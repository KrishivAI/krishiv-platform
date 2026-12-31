// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd migrate`: applies the store's migrations as the migration owner, under the migrator's advisory lock
//! (I8). The compose file's one-off `migrate` service and the binary form run it before `serve` on every start; a
//! second run changes nothing.
//!
//! The owner's URL is read from [`OWNER_URL_FILE`], which only this command reads: `serve` never holds the role
//! that owns every table (Fable 7b6b4e3 finding 1). The release is this binary's `<major>.<minor>`; it upgrades
//! from the minor before it ([`previous`]) and refuses any other schema
//! ([`krishiv_platform_store::migrate::migrate_with`]).

use krishiv_platform_store::migrate::{Release, migrate_with};
use sqlx::ConnectOptions;
use sqlx::postgres::PgConnectOptions;

use crate::ext::Extensions;
use crate::serve::{ServeError, database_url};

/// The file holding the migration owner's database URL (a mounted secret; only `migrate` reads it).
pub const OWNER_URL_FILE: &str = "KRISHIV_DATABASE_OWNER_URL_FILE";

/// This binary's release, from the package version's major and minor.
///
/// # Errors
/// [`ServeError::Config`] when the version's numbers do not parse (a build fault).
pub fn release() -> Result<Release, ServeError> {
    let number = |text: &str| {
        text.parse::<u32>().map_err(|_| {
            ServeError::Config(format!(
                "the package version {} is not <major>.<minor>.<patch>",
                env!("CARGO_PKG_VERSION")
            ))
        })
    };
    Ok(Release::new(
        number(env!("CARGO_PKG_VERSION_MAJOR"))?,
        number(env!("CARGO_PKG_VERSION_MINOR"))?,
    ))
}

/// The one release `release` upgrades from: the minor before it. A `<major>.0` cannot name its predecessor from
/// its own number (the last minor of the major before), so it has none until that release sets it here.
#[must_use]
pub fn previous(release: Release) -> Option<Release> {
    release
        .minor
        .checked_sub(1)
        .map(|minor| Release::new(release.major, minor))
}

/// Applies the migrations over `owner` as this binary's release.
///
/// # Errors
/// [`ServeError::Config`] when the release has no predecessor; [`ServeError::Store`] when the store refused the
/// role or the schema, or a migration failed.
pub async fn run(owner: &PgConnectOptions) -> Result<(), ServeError> {
    run_with(owner, &Extensions::open()).await
}

/// [`run`], then the migrations of the plug-ins of `ext`.
///
/// # Errors
/// As [`run`], and [`ServeError::Config`] when the plug-ins cannot be linked together ([`Extensions::check`]).
pub async fn run_with(owner: &PgConnectOptions, ext: &Extensions) -> Result<(), ServeError> {
    match apply(owner, ext).await {
        Err(ServeError::Store(e)) => Err(match running_backup(owner).await {
            // A dump holds a read lock on every table, so a migration that waits for one gives up.
            Some(id) => ServeError::Config(format!(
                "the backup {id} is running, and a migration cannot change tables it reads: wait for its end or \
                 stop the backup worker, then run it again ({e})"
            )),
            None => e.into(),
        }),
        other => other,
    }
}

/// As [`run_with`], for a database no backup worker reads: one that is being restored holds the backup it came from as
/// running.
///
/// # Errors
/// As [`run_with`].
pub(crate) async fn apply(owner: &PgConnectOptions, ext: &Extensions) -> Result<(), ServeError> {
    ext.check()?;
    let release = release()?;
    let previous = previous(release).ok_or_else(|| {
        ServeError::Config(format!(
            "release {release} names no release it upgrades from"
        ))
    })?;
    Ok(migrate_with(owner, release, previous, &ext.schemas()).await?)
}

/// The backup that runs now. `None` as well when the database cannot tell: the migration's own error is shown then.
async fn running_backup(owner: &PgConnectOptions) -> Option<uuid::Uuid> {
    let mut conn = owner.connect().await.ok()?;
    sqlx::query_scalar("SELECT id FROM backups WHERE state = 'running'")
        .fetch_optional(&mut conn)
        .await
        .ok()?
}

/// `platformd migrate`: the owner's URL from [`OWNER_URL_FILE`], then [`run_with`].
///
/// # Errors
/// As [`run_with`], and [`ServeError::Config`] naming the variable (never the URL) when its file is missing or wrong.
pub async fn from_vars(
    var: impl Fn(&str) -> Option<String>,
    ext: &Extensions,
) -> Result<(), ServeError> {
    run_with(&database_url(var, OWNER_URL_FILE)?, ext).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_is_the_package_minor_and_it_upgrades_from_the_one_before() {
        let release = release().unwrap_or(Release::new(u32::MAX, u32::MAX));
        assert_eq!(
            release.to_string(),
            format!(
                "{}.{}",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR")
            )
        );
        assert_eq!(previous(Release::new(0, 1)), Some(Release::new(0, 0)));
        assert_eq!(previous(Release::new(1, 4)), Some(Release::new(1, 3)));
        assert_eq!(previous(Release::new(1, 0)), None);
    }
}
