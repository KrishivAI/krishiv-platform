// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backup's dump into an empty database: `pg_restore` as the owner role, never as a superuser, so that what a dump
//! holds can do no more than the owner may.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use krishiv_platform_backup::{BackupError, Facts, Kit, Manifest, RowCounts, Vault, open};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, PgConnection};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::runtime::Handle;

use super::dump::{pg_env, row_counts};
use super::worker::database;
use crate::log_text::log_error;
use crate::serve::ServeError;

/// The `pg_restore` to run; without it the one on the path. It must be of the server's major version.
pub const PG_RESTORE: &str = "KRISHIV_PG_RESTORE";
/// How much of the dump is handed on at once.
const CHUNK: usize = 1 << 16;
/// How many of the lines in which `pg_restore` names an error are kept, the last ones.
const ERRORS: usize = 8;
/// How much of the start of such a line is kept, in bytes.
const ERROR_LINE: usize = 512;

/// Whether the database of `conn` has a table of its own.
///
/// # Errors
/// The database's.
pub(super) async fn has_tables(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r"SELECT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE c.relkind IN ('r', 'p') AND n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\_%')",
    )
    .fetch_one(conn)
    .await
}

/// Loads the backup `manifest` describes into the empty database `name` of `owner`'s server, in one transaction.
/// Each part's sum is checked as it is read, so the database is to be thrown away when this fails.
///
/// # Errors
/// [`ServeError::Config`] with the backup's fault or the errors that `pg_restore` named.
pub(super) async fn load<V: Vault + Send + 'static>(
    owner: &PgConnectOptions,
    name: &str,
    program: PathBuf,
    vault: V,
    kit: Arc<Kit>,
    manifest: Manifest,
) -> Result<Facts, ServeError> {
    let env = pg_env(owner).ok_or_else(|| {
        ServeError::Config("the owner's URL cannot be handed to pg_restore".to_owned())
    })?;
    let failed = |source: std::io::Error| {
        ServeError::Config(format!("cannot run {}: {source}", program.display()))
    };
    let mut child = Command::new(&program)
        .args([
            "--format=custom",
            "--no-password",
            "--no-owner",
            "--exit-on-error",
            "--single-transaction",
        ])
        .arg(format!("--dbname={}", conninfo(name)))
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let missing = || failed(std::io::Error::other("it has no input"));
    let stdin = child.stdin.take().ok_or_else(missing)?;
    let mut stderr = child.stderr.take().ok_or_else(missing)?;
    let mut into = std::fs::File::from(stdin.into_owned_fd().map_err(failed)?);
    let runtime = Handle::current();
    let feeding = tokio::task::spawn_blocking(move || {
        let fed = feed(&vault, runtime, &kit, &manifest, &mut into);
        // Handed back open: `pg_restore` must not take the end of a broken stream for the end of the dump.
        (fed, into)
    });
    // What it says is read all the while: a full pipe would stop it.
    let said = tokio::spawn(async move {
        let mut said = Said::default();
        let mut chunk = [0_u8; 1024];
        // A read error ends it as the end does: these words only help the reader.
        while let Ok(n @ 1..) = stderr.read(&mut chunk).await {
            said.hears(chunk.get(..n).unwrap_or_default());
        }
        said.errors()
    });
    let (fed, into) = feeding
        .await
        .map_err(|e| ServeError::Config(format!("reading the backup: {e}")))?;
    let facts = match fed {
        Ok(facts) => facts,
        Err(e) => {
            // What went wrong with the backup is what the reader needs, also when the child could not be ended.
            if let Err(error) = child.kill().await {
                log_error("restore.not_ended", None, &error);
            }
            return Err(ServeError::Config(e.to_string()));
        }
    };
    drop(into);
    let status = child.wait().await.map_err(failed)?;
    let said = said.await.unwrap_or_default();
    if status.success() {
        Ok(facts)
    } else {
        Err(ServeError::Config(format!(
            "pg_restore ended with {status}: {said}"
        )))
    }
}

/// The connection string that names the database `name` and nothing else: `pg_restore` reads a bare name with a `=`
/// or a URL in it as a connection string of its own.
fn conninfo(name: &str) -> String {
    let quoted = name.replace('\\', r"\\").replace('\'', r"\'");
    format!("dbname='{quoted}'")
}

/// The errors in what `pg_restore` says, without the lines that quote the failed statement or a row: those can hold
/// anything the database holds, and this text ends up in a terminal or a log. They are picked while it is read, as
/// the statement comes after its error and can be of any length.
#[derive(Default)]
struct Said {
    /// The start of the line being read.
    line: Vec<u8>,
    kept: VecDeque<String>,
}

impl Said {
    fn hears(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' {
                self.line_ends();
            } else if self.line.len() < ERROR_LINE {
                self.line.push(*byte);
            }
        }
    }

    fn line_ends(&mut self) {
        if self.line.starts_with(b"pg_restore:") {
            if self.kept.len() == ERRORS {
                self.kept.pop_front();
            }
            self.kept
                .push_back(String::from_utf8_lossy(&self.line).trim_end().to_owned());
        }
        self.line.clear();
    }

    fn errors(mut self) -> String {
        self.line_ends();
        if self.kept.is_empty() {
            "it named no error of its own".to_owned()
        } else {
            Vec::from(self.kept).join("\n")
        }
    }
}

/// Writes the dump to `into` and gives the backup's facts. A `pg_restore` that stops reading is no error here: how it
/// ended says more. The rest is read all the same, as reading is what checks it.
fn feed<V: Vault>(
    vault: &V,
    runtime: Handle,
    kit: &Kit,
    manifest: &Manifest,
    into: &mut std::fs::File,
) -> Result<Facts, BackupError> {
    let mut opened = open(vault, runtime, kit, manifest)?;
    let mut chunk = vec![0_u8; CHUNK];
    let mut listens = true;
    loop {
        let read = match opened.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(BackupError::from_stream("the dump", e)),
        };
        listens = listens
            && into
                .write_all(chunk.get(..read).unwrap_or_default())
                .is_ok();
    }
    Ok(opened.facts)
}

/// Compares the rows of the database of `conn` with those the backup counted, table by table.
///
/// # Errors
/// [`ServeError::Config`] naming the tables that differ.
pub(super) async fn compare(
    conn: &mut PgConnection,
    counted: &RowCounts,
) -> Result<(), ServeError> {
    // The policies hold the owner as well, who then sees no row. Lifted for this transaction, which is rolled back.
    let mut tx = conn.begin().await.map_err(database)?;
    sqlx::raw_sql(
        "SET LOCAL statement_timeout = 0; \
         DO $$ DECLARE t regclass; BEGIN \
         FOR t IN SELECT oid FROM pg_class WHERE relkind = 'r' AND relforcerowsecurity LOOP \
             EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', t); \
         END LOOP; END $$",
    )
    .execute(&mut *tx)
    .await
    .map_err(database)?;
    let found = row_counts(&mut tx).await.map_err(database)?;
    tx.rollback().await.map_err(database)?;
    let differ = differences(counted, &found);
    if differ.is_empty() {
        return Ok(());
    }
    Err(ServeError::Config(format!(
        "the restored database does not have the rows of the backup: {}",
        differ.join(", ")
    )))
}

/// `table: counted, found` of every table whose counts differ, or that one side does not have.
fn differences(counted: &RowCounts, found: &RowCounts) -> Vec<String> {
    let says = |rows: Option<&u64>| rows.map_or_else(|| "no table".to_owned(), u64::to_string);
    let mut tables: Vec<&String> = counted.keys().chain(found.keys()).collect();
    tables.sort_unstable();
    tables.dedup();
    tables
        .into_iter()
        .filter(|table| counted.get(*table) != found.get(*table))
        .map(|table| {
            format!(
                "{table} (backup {}, restored {})",
                says(counted.get(table)),
                says(found.get(table))
            )
        })
        .collect()
}

/// Connects to the database `name` of the server of `options`.
///
/// # Errors
/// [`ServeError::Store`].
pub(super) async fn connect(
    options: &PgConnectOptions,
    name: &str,
) -> Result<PgConnection, ServeError> {
    options
        .clone()
        .database(name)
        .connect()
        .await
        .map_err(database)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors_in(said: &str) -> String {
        let mut heard = Said::default();
        // In pieces, as a pipe gives them.
        for piece in said.as_bytes().chunks(7) {
            heard.hears(piece);
        }
        heard.errors()
    }

    #[test]
    fn a_failed_restore_quotes_no_row_and_no_statement() {
        let said = "pg_restore: error: COPY failed for table \"tokens\": ERROR:  duplicate key value\n\
                    DETAIL:  Key (hash)=(secret-1) already exists.\n\
                    CONTEXT:  COPY tokens, line 1\n\
                    Command was: INSERT INTO tokens\nVALUES ('secret-2');";
        assert_eq!(
            errors_in(said),
            "pg_restore: error: COPY failed for table \"tokens\": ERROR:  duplicate key value"
        );
        assert_eq!(
            errors_in("VALUES ('secret-3');"),
            "it named no error of its own"
        );
    }

    #[test]
    fn a_long_statement_does_not_push_its_error_out() {
        let error = "pg_restore: error: could not execute query: ERROR:  no such type";
        let said = format!("{error}\nCommand was: {}\n", "SELECT 1;\n".repeat(2000));
        assert_eq!(errors_in(&said), error);
        let many: Vec<String> = (0..20)
            .map(|n| format!("pg_restore: warning: {n}"))
            .collect();
        let last: Vec<String> = many.iter().skip(20 - ERRORS).cloned().collect();
        assert_eq!(errors_in(&many.join("\n")), last.join("\n"));
        let long = format!("pg_restore: {}", "x".repeat(ERROR_LINE * 2));
        assert_eq!(errors_in(&long).len(), ERROR_LINE);
    }

    #[test]
    fn a_database_name_is_never_read_as_a_connection_string() {
        assert_eq!(conninfo("krishiv_restore_1"), "dbname='krishiv_restore_1'");
        assert_eq!(conninfo("host=other"), "dbname='host=other'");
        assert_eq!(conninfo(r"a' host=\b"), r"dbname='a\' host=\\b'");
    }

    #[test]
    fn a_table_that_differs_or_is_on_one_side_only_is_named() {
        let counts = |rows: &[(&str, u64)]| -> RowCounts {
            rows.iter().map(|(t, n)| ((*t).to_owned(), *n)).collect()
        };
        let backup = counts(&[("public.a", 2), ("public.b", 1), ("public.c", 0)]);
        assert!(differences(&backup, &backup).is_empty());
        let found = counts(&[("public.a", 2), ("public.b", 3), ("public.d", 0)]);
        assert_eq!(
            differences(&backup, &found),
            [
                "public.b (backup 1, restored 3)",
                "public.c (backup 0, restored no table)",
                "public.d (backup no table, restored 0)"
            ]
        );
    }
}
