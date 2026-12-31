// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The migrations and the schema's compatibility row.
//!
//! A binary of release N runs on the schema of N and of N+1. It may serve when its release is at least the
//! schema's `oldest_release` and the schema is at most one release ahead of it; readiness reads that from the
//! database, never from a list in the binary. [`migrate`] refuses a schema older than the release before this one
//! (no release may be skipped) and a schema newer than this binary.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use sqlx::migrate::{Migrate, Migrator};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use crate::StoreError;
use crate::plugin::{PluginSchema, refuse};
use crate::roles::{Role, role_faults};

/// A minor release, `<major>.<minor>` (a patch never carries a removing or rewriting migration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Release {
    /// The major number.
    pub major: u32,
    /// The minor number.
    pub minor: u32,
}

impl Release {
    /// A release.
    #[must_use]
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Whether `other` is this release or the one after it (the next minor, or the next major's `.0`).
    #[must_use]
    pub fn admits_schema(self, schema: Release) -> bool {
        schema <= self
            || schema == Release::new(self.major, self.minor.saturating_add(1))
            || schema == Release::new(self.major.saturating_add(1), 0)
    }
}

impl PartialOrd for Release {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Release {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor).cmp(&(other.major, other.minor))
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for Release {
    type Err = StoreError;

    fn from_str(text: &str) -> Result<Self, StoreError> {
        let bad = || StoreError::Release(text.to_owned());
        let (major, minor) = text.split_once('.').ok_or_else(bad)?;
        let number = |part: &str| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            part.parse::<u32>().map_err(|_| bad())
        };
        Ok(Self::new(number(major)?, number(minor)?))
    }
}

/// The schema's compatibility row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaCompat {
    /// The release whose migration set made this schema.
    pub schema_release: Release,
    /// The oldest release that may run on this schema.
    pub oldest_release: Release,
}

impl SchemaCompat {
    /// Whether a binary of `release` may serve on this schema.
    #[must_use]
    pub fn admits(&self, release: Release) -> bool {
        release >= self.oldest_release && release.admits_schema(self.schema_release)
    }
}

/// A fingerprint of the embedded migration set (versions and checksums), for the test harness's template
/// databases: a changed or added migration gives a new one.
#[must_use]
pub fn fingerprint() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let migrator: Migrator = sqlx::migrate!();
    let mut hasher = DefaultHasher::new();
    for migration in migrator.iter() {
        migration.version.hash(&mut hasher);
        migration.checksum.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// Reads the schema's compatibility row, or `None` on a database with no migration applied.
///
/// # Errors
/// The database refused the read, or the row's text is not a release.
pub async fn schema_compat(conn: &mut PgConnection) -> Result<Option<SchemaCompat>, StoreError> {
    let exists = sqlx::query_scalar!(
        r#"SELECT to_regclass('public.schema_compat') IS NOT NULL AS "exists!""#
    )
    .fetch_one(&mut *conn)
    .await?;
    if !exists {
        return Ok(None);
    }
    let row = sqlx::query!("SELECT schema_release, oldest_release FROM public.schema_compat")
        .fetch_one(&mut *conn)
        .await?;
    Ok(Some(SchemaCompat {
        schema_release: row.schema_release.parse()?,
        oldest_release: row.oldest_release.parse()?,
    }))
}

/// The names of `roles` that are not roles of the cluster, in the order given.
///
/// # Errors
/// The database refused the read.
pub async fn missing_roles(
    conn: &mut PgConnection,
    roles: &[&str],
) -> Result<Vec<String>, StoreError> {
    let names: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
    Ok(sqlx::query_scalar(
        "SELECT r.name FROM unnest($1::text[]) WITH ORDINALITY AS r(name, n) \
         WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r.name) ORDER BY r.n",
    )
    .bind(names)
    .fetch_all(conn)
    .await?)
}

/// The oldest server accepted, as `server_version_num`.
pub const MIN_SERVER_VERSION_NUM: i32 = 160_000;

/// Whether a server of this `server_version_num` is one krishiv-platform runs on.
#[must_use]
pub const fn server_admitted(version_num: i32) -> bool {
    version_num >= MIN_SERVER_VERSION_NUM
}

/// Applies the embedded migrations as the migration owner, on a direct connection (never through a pooler: the
/// migrator's session advisory lock needs a session).
///
/// `release` is this binary's; `previous` the one release it upgrades from. Refuses a schema older than
/// `previous` (install `previous` first) and one newer than `release` (this binary must not migrate it). Applied
/// migrations this binary does not know are accepted, so a binary runs on the schema of the release after it.
///
/// Refuses, before any write, a connection that is not the migration owner's, a server older than Postgres 16, a
/// cluster without the five roles, and a role of the five that is a superuser, bypasses row security, may create
/// roles or databases, replicates or is a member of another role ([`role_faults`]). A cluster without the backup
/// role is accepted (backups are then not set up); one whose backup role has other rights than its own is refused.
///
/// # Errors
/// The role or the schema is refused, the database refused a statement, or a migration failed.
pub async fn migrate(
    owner: &PgConnectOptions,
    release: Release,
    previous: Release,
) -> Result<(), StoreError> {
    migrate_with(owner, release, previous, &[]).await
}

/// [`migrate`], then the migrations of each of `plugins` in turn, under the same lock. A plug-in's tables are then held
/// against the ones it declares.
///
/// # Errors
/// As [`migrate`], and [`StoreError::Schema`] naming the plug-in whose declaration is wrong (before any write) or whose
/// tables are not the declared ones. The migrations before that one stay applied; the next run goes on after them.
pub async fn migrate_with(
    owner: &PgConnectOptions,
    release: Release,
    previous: Release,
    plugins: &[PluginSchema],
) -> Result<(), StoreError> {
    for plugin in plugins {
        refuse(plugin.name, &plugin.faults())?;
    }
    let mut conn = PgConnection::connect_with(owner).await?;
    // Before sqlx makes `_sqlx_migrations`: a run as another role would leave that table owned by it (and a later
    // migration's tables and definer functions too), so the refusal comes before any statement that writes. The
    // first migration's `DO` block repeats both checks as a second wall.
    let user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&mut conn)
        .await?;
    if user != Role::Owner.name() {
        conn.close().await?;
        return Err(StoreError::Schema(format!(
            "migrations run as {}, not as {user}",
            Role::Owner.name()
        )));
    }
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
        .fetch_one(&mut conn)
        .await?;
    if !server_admitted(version) {
        conn.close().await?;
        return Err(StoreError::Schema(format!(
            "Postgres {} is older than {}, the oldest server krishiv-platform runs on",
            version / 10_000,
            MIN_SERVER_VERSION_NUM / 10_000
        )));
    }
    let missing = missing_roles(&mut conn, &Role::ALL.map(Role::name)).await?;
    if !missing.is_empty() {
        conn.close().await?;
        return Err(StoreError::Schema(format!(
            "the database roles {missing:?} are missing; run the role bootstrap first"
        )));
    }
    // The bootstrap changes nothing on a role that exists: a role made earlier with `SUPERUSER`, `BYPASSRLS` or a
    // membership would skip every policy without a sound, so its attributes are read, not assumed.
    let faults = role_faults(&mut conn).await?;
    if !faults.is_empty() {
        conn.close().await?;
        return Err(StoreError::Schema(format!(
            "the database roles are not as the bootstrap makes them: {}",
            faults.join("; ")
        )));
    }
    // The migrator's own advisory lock, held from the compatibility read to the end of the run: otherwise a
    // newer binary's run between the two would leave this one migrating (and accepting) a schema newer than its
    // release. A lock is not a write, so it comes after the role checks; an early return closes the session,
    // which releases it (as does the close before each refusal).
    conn.lock().await?;
    if let Some(found) = schema_compat(&mut conn).await? {
        if found.schema_release < previous {
            conn.close().await?;
            return Err(StoreError::Schema(format!(
                "the schema is of release {}; install release {previous} first (no release may be skipped)",
                found.schema_release
            )));
        }
        if found.schema_release > release {
            conn.close().await?;
            return Err(StoreError::Schema(format!(
                "the schema is of release {}, newer than this binary's {release}; it is not migrated",
                found.schema_release
            )));
        }
    }
    // The embedded migration set of `crates/krishiv-platform-store/migrations/`.
    let mut migrator: Migrator = sqlx::migrate!();
    migrator.set_ignore_missing(true);
    migrator.set_locking(false);
    // A finite lock wait from the session's start: a `-- no-transaction` file (`CREATE INDEX CONCURRENTLY`) holds
    // one statement and cannot set its own, and Postgres's default waits for ever. A file that sets
    // `lock_timeout` as its first statement lowers it for the rest of the run, still finite.
    sqlx::query("SET lock_timeout = '60s'")
        .execute(&mut conn)
        .await?;
    migrator.run(&mut conn).await?;
    for plugin in plugins {
        plugin.apply(&mut conn).await?;
    }
    conn.unlock().await?;
    conn.close().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Release, SchemaCompat, server_admitted};

    #[test]
    fn the_server_floor_is_postgres_16() {
        assert!(!server_admitted(150_013));
        assert!(!server_admitted(159_999));
        assert!(server_admitted(160_000));
        assert!(server_admitted(160_016));
        assert!(server_admitted(180_001));
    }

    fn r(text: &str) -> Release {
        text.parse().unwrap_or(Release::new(u32::MAX, u32::MAX))
    }

    #[test]
    fn release_text() {
        assert_eq!(r("0.1"), Release::new(0, 1));
        assert_eq!(r("12.30").to_string(), "12.30");
        for bad in [
            "",
            "1",
            "1.",
            ".1",
            "1.2.3",
            "a.1",
            "+1.2",
            "1.-2",
            "99999999999.1",
        ] {
            assert!(bad.parse::<Release>().is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn a_binary_serves_on_its_schema_and_the_next_and_on_no_other() {
        let compat = |schema: &str, oldest: &str| SchemaCompat {
            schema_release: r(schema),
            oldest_release: r(oldest),
        };
        // N on N, N on N+1, N+1 on N+1.
        assert!(compat("0.1", "0.1").admits(r("0.1")));
        assert!(compat("0.2", "0.1").admits(r("0.1")));
        assert!(compat("0.2", "0.1").admits(r("0.2")));
        // N on N+2 is refused, and so is N once N+2 raised the oldest release past it.
        assert!(!compat("0.3", "0.1").admits(r("0.1")));
        assert!(!compat("0.3", "0.2").admits(r("0.1")));
        // A major's first release follows the last minor of the major before.
        assert!(compat("1.0", "0.9").admits(r("0.9")));
        assert!(!compat("1.1", "0.9").admits(r("0.9")));
        // A newer binary on an older schema it still admits.
        assert!(compat("0.1", "0.1").admits(r("0.2")));
    }
}
