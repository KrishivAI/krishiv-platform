// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dump of a backup: `pg_dump` as the backup role, with the row counts read in the same snapshot, so that a
//! restore can compare them.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};

use krishiv_platform_backup::RowCounts;
use krishiv_platform_store::migrate::schema_compat;
use krishiv_platform_store::roles::{Role, role_faults};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, Command};

use crate::serve::{ServeError, database_url};

/// The backup role's URL file, given to the worker alone.
pub const BACKUP_URL_FILE: &str = "KRISHIV_DATABASE_BACKUP_URL_FILE";
/// The `pg_dump` to run; without it the one on the path. It must be at least as new as the server.
pub const PG_DUMP: &str = "KRISHIV_PG_DUMP";
/// How much of the end of what `pg_dump` says is kept for the log.
const SAID: usize = 4096;

/// What a dump needs. Its `Debug` shows no password.
pub struct Source {
    options: PgConnectOptions,
    program: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

/// A failed dump. The text may hold the database's words: for the log only.
#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    /// The database refused or did not answer.
    #[error("the database: {0}")]
    Database(#[from] sqlx::Error),
    /// The database's schema version could not be read.
    #[error("the schema: {0}")]
    Schema(#[from] krishiv_platform_store::StoreError),
    /// The database is not one this worker can back up.
    #[error("{0}")]
    Refused(String),
    /// `pg_dump` could not be run.
    #[error("cannot run {program}: {source}")]
    Program {
        /// The program.
        program: String,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// `pg_dump` failed.
    #[error("pg_dump ended with {status}: {said}")]
    Failed {
        /// How it ended.
        status: ExitStatus,
        /// The end of what it said.
        said: String,
    },
}

impl Source {
    /// From the environment `var` reads.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable, never the URL.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let options = database_url(&var, BACKUP_URL_FILE)?;
        let program = var(PG_DUMP).unwrap_or_else(|| "pg_dump".to_owned()).into();
        Self::new(options, program)
    }

    /// Dumps the database of `options` with `program`.
    ///
    /// # Errors
    /// [`ServeError::Config`] when the password cannot be handed to `pg_dump`.
    pub fn new(options: PgConnectOptions, program: PathBuf) -> Result<Self, ServeError> {
        let env = pg_env(&options).ok_or_else(|| {
            ServeError::Config(format!(
                "{BACKUP_URL_FILE}: its URL cannot be handed to pg_dump"
            ))
        })?;
        Ok(Self {
            options: options.application_name("krishiv-backup"),
            program,
            env,
        })
    }

    /// Opens the snapshot a backup is made of: checks the role, counts the rows and reads the versions.
    ///
    /// # Errors
    /// [`DumpError`].
    pub async fn snapshot(&self) -> Result<Snapshot, DumpError> {
        let mut conn = self.options.connect().await?;
        let user: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(&mut conn)
            .await?;
        if user != Role::Backup.name() {
            return Err(DumpError::Refused(format!(
                "the dump runs as {}, and the URL is of another role",
                Role::Backup.name()
            )));
        }
        let mine = format!("{}: ", Role::Backup.name());
        let faults: Vec<String> = role_faults(&mut conn)
            .await?
            .into_iter()
            .filter(|fault| fault.starts_with(&mine))
            .collect();
        if !faults.is_empty() {
            return Err(DumpError::Refused(faults.join("; ")));
        }
        // The transaction only lends its snapshot and then waits for pg_dump, which may take hours.
        sqlx::raw_sql(
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; \
             SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL statement_timeout = 0; \
             SET LOCAL row_security = off",
        )
        .execute(&mut conn)
        .await?;
        let name: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut conn)
            .await?;
        let schema_release = schema_compat(&mut conn)
            .await?
            .ok_or_else(|| DumpError::Refused("the database has no schema yet".to_owned()))?
            .schema_release
            .to_string();
        let newest_migration: i64 =
            sqlx::query_scalar("SELECT coalesce(max(version), 0) FROM _sqlx_migrations")
                .fetch_one(&mut conn)
                .await?;
        let postgres_version: String =
            sqlx::query_scalar("SELECT current_setting('server_version')")
                .fetch_one(&mut conn)
                .await?;
        let rows = row_counts(&mut conn).await?;
        Ok(Snapshot {
            conn: Some(conn),
            name,
            rows,
            schema_release,
            newest_migration,
            postgres_version,
        })
    }

    /// Starts `pg_dump` on `snapshot`. The password is in the child's environment and never in its arguments,
    /// which every process of the machine can read.
    ///
    /// # Errors
    /// [`DumpError::Program`].
    pub fn start(&self, snapshot: &Snapshot) -> Result<Dump, DumpError> {
        let failed = |source| DumpError::Program {
            program: self.program.display().to_string(),
            source,
        };
        let mut child = Command::new(&self.program)
            .args(["--format=custom", "--no-password"])
            .arg(format!("--snapshot={}", snapshot.name))
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (*name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        let missing = || failed(std::io::Error::other("it has no output"));
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;
        let output = std::fs::File::from(stdout.into_owned_fd().map_err(failed)?);
        Ok(Dump {
            child,
            stderr,
            output: Some(output),
        })
    }
}

/// The state of the database a backup holds, open for as long as this lives.
#[derive(Debug)]
pub struct Snapshot {
    conn: Option<PgConnection>,
    name: String,
    /// Rows per table.
    pub rows: RowCounts,
    /// The release of the schema.
    pub schema_release: String,
    /// The newest migration applied.
    pub newest_migration: i64,
    /// The server's version.
    pub postgres_version: String,
}

impl Snapshot {
    /// Ends its transaction; what was read stays. `pg_dump` has ended by then, so an error changes nothing.
    pub async fn release(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.close().await;
        }
    }
}

/// A running `pg_dump`, killed when dropped.
#[derive(Debug)]
pub struct Dump {
    child: Child,
    stderr: ChildStderr,
    output: Option<std::fs::File>,
}

impl Dump {
    /// The dump itself, once. Its end says nothing: a `pg_dump` that fails ends it too, so ask
    /// [`Dump::ended`] before the bytes are taken for a dump.
    pub fn output(&mut self) -> Option<std::fs::File> {
        self.output.take()
    }

    /// Waits until `pg_dump` has ended.
    ///
    /// # Errors
    /// [`DumpError::Failed`] with the end of what it said.
    pub async fn ended(mut self) -> Result<(), DumpError> {
        let said = last_words(&mut self.stderr).await;
        let status = self
            .child
            .wait()
            .await
            .map_err(|source| DumpError::Program {
                program: "pg_dump".to_owned(),
                source,
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(DumpError::Failed { status, said })
        }
    }
}

/// Reads to the end and keeps the last [`SAID`] bytes.
async fn last_words(from: &mut ChildStderr) -> String {
    let mut kept = VecDeque::with_capacity(SAID * 2);
    let mut chunk = [0_u8; 1024];
    // A read error ends it as the end does: these words only help the log.
    while let Ok(n @ 1..) = from.read(&mut chunk).await {
        kept.extend(chunk.iter().take(n));
        let surplus = kept.len().saturating_sub(SAID);
        kept.drain(..surplus);
    }
    String::from_utf8_lossy(kept.make_contiguous())
        .trim()
        .to_owned()
}

/// `count(*)` of every ordinary table that is not the server's own.
pub(super) async fn row_counts(conn: &mut PgConnection) -> Result<RowCounts, sqlx::Error> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        r"SELECT n.nspname || '.' || c.relname, format('%I.%I', n.nspname, c.relname)
          FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE c.relkind = 'r' AND c.relpersistence <> 't' AND n.nspname <> 'information_schema'
            AND n.nspname NOT LIKE 'pg\_%' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut rows = RowCounts::new();
    for (table, quoted) in tables {
        // `quoted` is the server's own quoting of a name it holds.
        let count: i64 =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM ONLY {quoted}")))
                .fetch_one(&mut *conn)
                .await?;
        rows.insert(table, u64::try_from(count).unwrap_or(0));
    }
    Ok(rows)
}

/// The variables libpq reads for the server of `options`; `None` when the URL's password is not text.
pub(super) fn pg_env(options: &PgConnectOptions) -> Option<Vec<(&'static str, String)>> {
    let host = options.get_socket().map_or_else(
        || options.get_host().to_owned(),
        |socket| socket.display().to_string(),
    );
    let ssl_mode = match options.get_ssl_mode() {
        PgSslMode::Disable => "disable",
        PgSslMode::Allow => "allow",
        PgSslMode::Prefer => "prefer",
        PgSslMode::Require => "require",
        PgSslMode::VerifyCa => "verify-ca",
        PgSslMode::VerifyFull => "verify-full",
    };
    let mut env = vec![
        ("PGHOST", host),
        ("PGPORT", options.get_port().to_string()),
        ("PGUSER", options.get_username().to_owned()),
        ("PGSSLMODE", ssl_mode.to_owned()),
        ("PGAPPNAME", "krishiv-backup".to_owned()),
    ];
    if let Some(database) = options.get_database() {
        env.push(("PGDATABASE", database.to_owned()));
    }
    let url = options.to_url_lossy();
    if let Some(password) = url.password() {
        env.push(("PGPASSWORD", decoded(password)?));
    }
    for (name, value) in url.query_pairs() {
        let variable = match &*name {
            "sslrootcert" => "PGSSLROOTCERT",
            "sslcert" => "PGSSLCERT",
            "sslkey" => "PGSSLKEY",
            // libpq would take the address before the socket.
            "hostaddr" if options.get_socket().is_none() => "PGHOSTADDR",
            _ => continue,
        };
        // sqlx writes a certificate's path as `file: <path>`. A certificate given as text has no file for libpq: it
        // is left out, and a server that needs it refuses `pg_dump`.
        let value = match variable {
            "PGHOSTADDR" => &*value,
            _ => match value.strip_prefix("file: ") {
                Some(path) => path,
                None => continue,
            },
        };
        env.push((variable, value.to_owned()));
    }
    Some(env)
}

/// The text behind `%XX`; a `%` without two hex digits stands for itself.
fn decoded(text: &str) -> Option<String> {
    let hex = |byte: Option<&u8>| char::from(*byte?).to_digit(16);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| Some(hex(bytes.get(at + 1))? * 16 + hex(bytes.get(at + 2))?))
            .flatten()
            .and_then(|value| u8::try_from(value).ok());
        out.push(escaped.unwrap_or(byte));
        at += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn a_password_reaches_pg_dump_as_it_is_and_debug_shows_none() {
        let options = PgConnectOptions::from_str(
            "postgres://krishiv_platform_backup:p%40ss%2F%25+%26w@db:5433/platform?sslmode=require",
        )
        .unwrap_or_default();
        let env = pg_env(&options).unwrap_or_default();
        let value = |name: &str| {
            env.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(value("PGPASSWORD"), Some("p@ss/%+&w"));
        assert_eq!(value("PGHOST"), Some("db"));
        assert_eq!(value("PGPORT"), Some("5433"));
        assert_eq!(value("PGUSER"), Some("krishiv_platform_backup"));
        assert_eq!(value("PGDATABASE"), Some("platform"));
        assert_eq!(value("PGSSLMODE"), Some("require"));
        let shown = Source::new(options, PathBuf::from("pg_dump")).map(|s| format!("{s:?}"));
        assert!(shown.is_ok_and(|text| !text.contains("p@ss") && !text.contains("p%40ss")));
    }

    #[test]
    fn the_address_and_the_certificates_of_the_url_reach_pg_dump() {
        let of = |query: &str| {
            let url = format!("postgres://krishiv_platform_backup@db/platform?{query}");
            let options = PgConnectOptions::from_str(&url).unwrap_or_default();
            pg_env(&options).unwrap_or_default()
        };
        let env =
            of("hostaddr=10.0.0.7&sslrootcert=/c/ca.pem&sslcert=/c/own.pem&sslkey=/c/own.key");
        for (name, value) in [
            ("PGHOST", "db"),
            ("PGHOSTADDR", "10.0.0.7"),
            ("PGSSLROOTCERT", "/c/ca.pem"),
            ("PGSSLCERT", "/c/own.pem"),
            ("PGSSLKEY", "/c/own.key"),
        ] {
            assert!(env.contains(&(name, value.to_owned())), "{name}: {env:?}");
        }
        // A URL only names files; a key as text comes from the variables sqlx reads.
        let as_text = PgConnectOptions::new_without_pgpass()
            .ssl_client_key_from_pem("-----BEGIN KEY-----x-----END KEY-----");
        assert!(
            pg_env(&as_text)
                .unwrap_or_default()
                .iter()
                .all(|(name, _)| *name != "PGSSLKEY"),
            "a key given as text is no path"
        );
        assert!(
            of("hostaddr=10.0.0.7&host=/run/postgresql")
                .iter()
                .all(|(name, _)| *name != "PGHOSTADDR")
        );
    }

    #[test]
    fn a_percent_sign_without_digits_is_itself() {
        assert_eq!(decoded("100%").as_deref(), Some("100%"));
        assert_eq!(decoded("%zz%41").as_deref(), Some("%zzA"));
        assert_eq!(decoded("%ff"), None);
    }
}
