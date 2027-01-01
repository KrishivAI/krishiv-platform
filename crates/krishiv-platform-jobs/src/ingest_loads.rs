// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The rows of the loads an ingest stream has issued, written under the claim that runs the task.

use krishiv_platform_loads::definition::Mode;
use krishiv_platform_loads::load::{Load, Position, Range, Settings, SourceKey};
use krishiv_platform_store::StoreError;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::Executor;

/// One version of one file of a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersion {
    /// The file's id.
    pub id: Uuid,
    /// The version's name.
    pub version: String,
}

/// A load that was issued, with the file version it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The load.
    pub load: Load,
    /// What it reads; `None` for a load from a connection.
    pub file: Option<FileVersion>,
}

/// Every issued load of the stream, oldest first.
pub async fn issued(
    executor: &Executor<'_>,
    claim: &Claim,
    table: Uuid,
    source: &SourceKey,
) -> Result<Vec<Issued>, StoreError> {
    let mut tx = executor.begin(claim).await?;
    let rows = sqlx::query(
        "SELECT number, mode, cursor_column, from_position, to_position, replaces, run_id, base_snapshot, \
         file_id, file_version FROM ingest_loads WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 AND connection_id = $4 \
         AND remote = $5 ORDER BY number",
    )
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .bind(table)
    .bind(source.connection)
    .bind(&source.remote)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.iter().map(issued_load).collect()
}

/// Writes the row of a new load. False, and nothing written, if the claim no longer holds its attempt or the stream
/// already has a load with this number.
pub async fn issue(
    executor: &Executor<'_>,
    claim: &Claim,
    table: Uuid,
    source: &SourceKey,
    new: &Load,
    file: Option<&FileVersion>,
) -> Result<bool, StoreError> {
    let number = i64::try_from(new.number).map_err(decode)?;
    let mut tx = executor.begin(claim).await?;
    if executor.fence(&mut tx, claim).await?.is_none() {
        return Ok(false);
    }
    let written = sqlx::query(
        "INSERT INTO ingest_loads (org_id, workspace_id, table_id, connection_id, remote, number, mode, \
         cursor_column, from_position, to_position, replaces, run_id, base_snapshot, file_id, file_version) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) ON CONFLICT DO NOTHING",
    )
    .bind(claim.holder.org_id)
    .bind(claim.holder.workspace_id)
    .bind(table)
    .bind(source.connection)
    .bind(&source.remote)
    .bind(number)
    .bind(mode_name(new.settings.mode))
    .bind(&new.settings.cursor)
    .bind(new.range.from.map(encode))
    .bind(new.range.to.map(encode))
    .bind(new.range.replace)
    .bind(new.run)
    .bind(new.base)
    .bind(file.map(|f| f.id))
    .bind(file.map(|f| f.version.as_str()))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(written == 1)
}

fn issued_load(row: &PgRow) -> Result<Issued, StoreError> {
    let id: Option<Uuid> = row.try_get("file_id")?;
    let version: Option<String> = row.try_get("file_version")?;
    Ok(Issued {
        load: load(row)?,
        file: id
            .zip(version)
            .map(|(id, version)| FileVersion { id, version }),
    })
}

fn load(row: &PgRow) -> Result<Load, StoreError> {
    let number: i64 = row.try_get("number")?;
    let mode: String = row.try_get("mode")?;
    let from: Option<String> = row.try_get("from_position")?;
    let to: Option<String> = row.try_get("to_position")?;
    Ok(Load {
        number: u64::try_from(number).map_err(decode)?,
        settings: Settings {
            mode: parse_mode(&mode)?,
            cursor: row.try_get("cursor_column")?,
        },
        range: Range {
            from: from.as_deref().map(position).transpose()?,
            to: to.as_deref().map(position).transpose()?,
            replace: row.try_get("replaces")?,
        },
        run: row.try_get("run_id")?,
        base: row.try_get("base_snapshot")?,
    })
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Full => "full",
        Mode::Append => "append",
        Mode::Merge => "merge",
    }
}

fn parse_mode(name: &str) -> Result<Mode, StoreError> {
    match name {
        "full" => Ok(Mode::Full),
        "append" => Ok(Mode::Append),
        "merge" => Ok(Mode::Merge),
        _ => Err(unknown("load mode", name)),
    }
}

fn encode(position: Position) -> String {
    match position {
        Position::Number(n) => format!("number:{n}"),
        Position::Time(t) => format!("time:{t}"),
    }
}

fn position(text: &str) -> Result<Position, StoreError> {
    match text.split_once(':') {
        Some(("number", n)) => n.parse().map(Position::Number).map_err(decode),
        Some(("time", t)) => t.parse().map(Position::Time).map_err(decode),
        _ => Err(unknown("position", text)),
    }
}

/// A stored value this version does not know. The value is left out: a position is data from the source.
fn unknown(what: &str, value: &str) -> StoreError {
    let kind = value.split_once(':').map_or("", |(kind, _)| kind);
    decode(std::io::Error::other(format!("unknown {what} `{kind}`")))
}

fn decode(e: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::from(sqlx::Error::Decode(e.into()))
}
