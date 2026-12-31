// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a restored database's rows become, and the hold that follows a restore.
//!
//! The rows of a backup describe the past: sessions that have ended, runs whose engine is gone, events a reader has
//! seen. [`begin`] gives each table the end its rule names ([`RULES`]) and writes the `restore_epoch` row, in one
//! transaction, before any service starts. The install is then **held** ([`held`]) until [`release`]: no work that
//! deletes files or runs on a schedule starts. Every table has a rule; a test fails for one that does not.
//!
//! Both run as the owner role. The policies are forced on the owner too, so each transaction lifts the force from
//! the tables it changes and puts it back before it commits: no other session sees a table without it.

pub mod files;
mod rules;

use jiff::Timestamp;
use sqlx::{Connection, PgConnection};

pub use rules::{RULES, Rule, TableRule};

use crate::StoreError;

/// A restore to apply.
#[derive(Debug, Clone, Copy)]
pub struct Restored {
    /// When the backup's snapshot was taken: the point the rows are from.
    pub taken_at: Timestamp,
    /// Now.
    pub restored_at: Timestamp,
    /// Whether API tokens, agent credentials and MCP consents made before the restore go on working.
    pub keep_tokens: bool,
}

/// How many rows of a table a restore or a release changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Changed {
    /// The table.
    pub table: &'static str,
    /// Its changed or deleted rows.
    pub rows: u64,
}

/// Applies every table's rule to a freshly restored database and holds the install. `conn` is the owner's.
///
/// # Errors
/// The database refused a statement; nothing was changed.
pub async fn begin(
    conn: &mut PgConnection,
    restored: Restored,
) -> Result<Vec<Changed>, StoreError> {
    begin_with(conn, restored, &[]).await
}

/// [`begin`], with the rules of the plug-ins' tables after the platform's.
///
/// # Errors
/// As [`begin`].
pub async fn begin_with(
    conn: &mut PgConnection,
    restored: Restored,
    plugins: &[TableRule],
) -> Result<Vec<Changed>, StoreError> {
    let at = restored.restored_at.as_microsecond();
    let mut tx = conn.begin().await?;
    // A backup taken during a hold brings that hold back; this one takes its place.
    sqlx::query(
        "UPDATE restore_epoch SET released_at = to_timestamp($1::bigint / 1000000.0) WHERE released_at IS NULL",
    )
    .bind(at)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO restore_epoch (restored_at, restored_to, kind, tokens_kept) \
         VALUES (to_timestamp($1::bigint / 1000000.0), to_timestamp($2::bigint / 1000000.0), 'restored', $3)",
    )
    .bind(at)
    .bind(restored.taken_at.as_microsecond())
    .bind(restored.keep_tokens)
    .execute(&mut *tx)
    .await?;
    let changed = apply(&mut tx, plugins, |rule| {
        if rule.rule == Rule::Suspend && restored.keep_tokens {
            &[]
        } else {
            rule.on_restore
        }
    })
    .await?;
    tx.commit().await?;
    Ok(changed)
}

/// Ends the hold: dropped objects get a new full holding period from `now`, and work starts again. `None` when the
/// install is not held. `conn` is the owner's.
///
/// # Errors
/// The database refused a statement, or a row stayed locked for ten seconds; the install is still held, and the release
/// can be run again.
pub async fn release(
    conn: &mut PgConnection,
    now: Timestamp,
) -> Result<Option<Vec<Changed>>, StoreError> {
    release_with(conn, now, &[]).await
}

/// [`release`], with the rules of the plug-ins' tables after the platform's.
///
/// # Errors
/// As [`release`].
pub async fn release_with(
    conn: &mut PgConnection,
    now: Timestamp,
    plugins: &[TableRule],
) -> Result<Option<Vec<Changed>>, StoreError> {
    let mut tx = conn.begin().await?;
    // The install serves while it is held: a release that waits long for a row must not keep others waiting behind it.
    sqlx::query("SET LOCAL lock_timeout = '10s'")
        .execute(&mut *tx)
        .await?;
    // The rules' statements read the held row, so it is released last. Its lock keeps a second release out.
    let held: Option<bool> = sqlx::query_scalar(
        "SELECT to_timestamp($1::bigint / 1000000.0) >= restored_at FROM restore_epoch \
         WHERE released_at IS NULL FOR UPDATE",
    )
    .bind(now.as_microsecond())
    .fetch_optional(&mut *tx)
    .await?;
    match held {
        None => return Ok(None),
        Some(false) => {
            return Err(StoreError::Refused(
                "the clock is behind the time of the restore; set it and release again".to_owned(),
            ));
        }
        Some(true) => {}
    }
    let checked: bool = sqlx::query_scalar(
        "SELECT checked_at IS NOT NULL FROM restore_epoch WHERE released_at IS NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !checked {
        return Err(StoreError::Refused(
            "the files were not checked against the restored rows; run `restore check-files` first"
                .to_owned(),
        ));
    }
    let waiting = files::waiting(&mut tx).await?;
    if !waiting.is_empty() {
        let names: Vec<String> = waiting
            .iter()
            .map(|table| format!("{} ({})", table.name, table.id))
            .collect();
        return Err(StoreError::Refused(format!(
            "tables changed after the backup wait for `restore accept`: {}",
            names.join(", ")
        )));
    }
    sqlx::query("SELECT set_config('krishiv.release_at', $1, true)")
        .bind(now.to_string())
        .execute(&mut *tx)
        .await?;
    let changed = apply(&mut tx, plugins, |rule| rule.on_release).await?;
    sqlx::query(
        "UPDATE restore_epoch SET released_at = to_timestamp($1::bigint / 1000000.0) WHERE released_at IS NULL",
    )
    .bind(now.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(changed))
}

/// Whether the install is held after a restore. Work that deletes files, or runs on a schedule, asks this in the
/// transaction it works in.
///
/// # Errors
/// The database could not be read; the caller must then not go on.
pub async fn held(conn: &mut PgConnection) -> Result<bool, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM restore_epoch WHERE released_at IS NULL)")
            .fetch_one(conn)
            .await?,
    )
}

/// When the last hold ended; a schedule does not make up for times at or before it.
///
/// # Errors
/// The database could not be read.
pub async fn last_release(conn: &mut PgConnection) -> Result<Option<Timestamp>, StoreError> {
    let at: Option<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM max(released_at)) * 1000000)::bigint FROM restore_epoch",
    )
    .fetch_one(conn)
    .await?;
    at.map(|at| {
        Timestamp::from_microsecond(at)
            .map_err(|e| StoreError::Refused(format!("restore_epoch.released_at: {e}")))
    })
    .transpose()
}

async fn apply(
    tx: &mut PgConnection,
    plugins: &[TableRule],
    statements: impl Fn(&TableRule) -> &'static [&'static str],
) -> Result<Vec<Changed>, StoreError> {
    let work: Vec<(&'static str, &'static [&'static str])> = RULES
        .iter()
        .chain(plugins)
        .map(|rule| (rule.table, statements(rule)))
        .filter(|(_, statements)| !statements.is_empty())
        .collect();
    let tables: Vec<&str> = work.iter().map(|(table, _)| *table).collect();
    let tables = tables.join(",");
    lift(tx, &tables).await?;
    let mut changed = Vec::with_capacity(work.len());
    for (table, statements) in work {
        let mut rows = 0;
        for statement in statements {
            rows += sqlx::query(*statement)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        changed.push(Changed { table, rows });
    }
    force(tx, &tables).await?;
    Ok(changed)
}

/// Lets the owner past the policies of `tables` (a comma list) until [`force`], in the caller's transaction. It locks
/// those tables until the transaction ends.
async fn lift(tx: &mut PgConnection, tables: &str) -> Result<(), StoreError> {
    name_tables(tx, tables).await?;
    sqlx::query(LIFT_FORCE).execute(tx).await?;
    Ok(())
}

async fn force(tx: &mut PgConnection, tables: &str) -> Result<(), StoreError> {
    name_tables(tx, tables).await?;
    sqlx::query(FORCE_AGAIN).execute(tx).await?;
    Ok(())
}

async fn name_tables(tx: &mut PgConnection, tables: &str) -> Result<(), StoreError> {
    sqlx::query("SELECT set_config('krishiv.restore_tables', $1, true)")
        .bind(tables)
        .execute(tx)
        .await?;
    Ok(())
}

/// Every table with policies has them forced (the catalog check holds that), so "enabled and not forced" names
/// exactly the tables this lifted.
const LIFT_FORCE: &str = "DO $$ DECLARE t regclass; BEGIN \
    FOR t IN SELECT c.oid FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace AND c.relforcerowsecurity \
        AND c.relname = ANY (string_to_array(current_setting('krishiv.restore_tables'), ',')) LOOP \
        EXECUTE format('ALTER TABLE %s NO FORCE ROW LEVEL SECURITY', t); \
    END LOOP; END $$";
const FORCE_AGAIN: &str = "DO $$ DECLARE t regclass; BEGIN \
    FOR t IN SELECT c.oid FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace \
        AND c.relrowsecurity AND NOT c.relforcerowsecurity \
        AND c.relname = ANY (string_to_array(current_setting('krishiv.restore_tables'), ',')) LOOP \
        EXECUTE format('ALTER TABLE %s FORCE ROW LEVEL SECURITY', t); \
    END LOOP; END $$";
