// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The parts of a load, for the `ingest` task of a job, which has its own records and its own order of steps.
//!
//! The person's `POST /table-loads` writes a table once, under its operation's id. An ingest task writes the same table
//! again and again, under keys it chose, and asks the table which of them it has. Everything here runs as the job's
//! `run_as`, whose rights are checked at every call.
//!
//! The caller has checked `READ VOLUME` for a file, and that the compute may be used. A table of a catalog is opened by
//! the engine as `run_as`, and its rights are checked there.

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::iceberg::cap::Cap;
use crate::iceberg::commit::route::read_for_work;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::IcebergState;
use crate::names::{Name, NameLevel, name_key};
use crate::table_loads::request::{
    Column, ColumnType, Destination, FileFormat, LoadMisfit, MAX_COLUMNS,
};
use crate::table_loads::run::{
    FAILED_CLASS, PREVIEW_TIME, START_TIME, UNKNOWN_CLASS, WRITE_TIME, copy_error, judged, unknown,
};
use crate::table_loads::runner::{
    EngineEnd, EngineLoad, EngineSource, EngineStep, LoadSeat, SourceFiles,
};
use crate::table_loads::table::{self, KEY, Look, READ_TIME, WORK, api_error, internal};
use crate::volumes::FilePath;
use crate::volumes::load_copy::{LoadAt, LoadSource};
use crate::volumes::versions::{self, VersionName};

/// The source has a column that the table lacks.
pub const SCHEMA_CHANGED: &str = "KRISHIV_INGEST_SCHEMA_CHANGED";

/// A column's type is not one a load can write.
pub const TYPE_NOT_LOADED: &str = "KRISHIV_INGEST_TYPE_NOT_LOADED";

/// The rows a preview reads: only its columns are of use here.
const PREVIEW_ROWS: u16 = 1;

/// The catalog and the volumes' files, for an ingest task.
#[derive(Clone)]
pub struct Ingest {
    state: IcebergState,
    files: Option<Arc<dyn SourceFiles>>,
}

impl fmt::Debug for Ingest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ingest").finish_non_exhaustive()
    }
}

/// For whom a step is done.
#[derive(Debug, Clone)]
pub struct Who {
    /// The job's `run_as`.
    pub caller: Caller,
    /// The job's workspace.
    pub workspace_id: Uuid,
    /// The id the log names, the run's.
    pub support_id: String,
}

/// Where a stream writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The catalog.
    pub catalog: String,
    /// The schema.
    pub schema: String,
    /// The table.
    pub table: String,
}

/// A column of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetColumn {
    /// Its name.
    pub name: String,
    /// Its type; `None` for one a load does not write.
    pub column_type: Option<ColumnType>,
    /// The type as the table's schema names it.
    pub shown: String,
}

/// A snapshot of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSnapshot {
    /// Its id.
    pub id: i64,
    /// The snapshot it was made on.
    pub parent: Option<i64>,
    /// The key of the load that made it.
    pub key: Option<String>,
}

/// A table as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Its id.
    pub id: Uuid,
    /// The names of its catalog, its schema and itself, as stored.
    pub names: [String; 3],
    /// Its columns.
    pub columns: Vec<TargetColumn>,
    /// The current snapshot; `None` for a table that never got a row.
    pub current: Option<i64>,
    /// Every snapshot its metadata has.
    pub snapshots: Vec<TargetSnapshot>,
    /// The rows of the current snapshot, when its summary says.
    pub rows: Option<u64>,
    /// The last sequence number.
    sequence: Option<i64>,
}

impl Target {
    /// Whether the table surely holds no row.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.current.is_none() || matches!(self.rows, Some(0))
    }
}

/// The newest version of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The file's id.
    pub file: Uuid,
    /// The version's name.
    pub version: String,
}

/// A file of a volume at a version.
#[derive(Debug, Clone, Copy)]
pub struct File<'a> {
    /// The volume.
    pub volume: Uuid,
    /// The path in it.
    pub path: &'a str,
    /// The version.
    pub version: &'a str,
    /// How it is read.
    pub format: &'a FileFormat,
}

/// One write into a table.
#[derive(Debug, Clone, Copy)]
pub struct Write<'a> {
    /// The id of its statement and of its copy of the file; a new one for each try.
    pub id: Uuid,
    /// What is read: a copy as [`Ingest::bring`] gave it, or a table.
    pub source: &'a EngineSource,
    /// The table.
    pub target: &'a Target,
    /// The columns, as [`onto`] gives them.
    pub columns: &'a [Column],
    /// The key the table takes once.
    pub key: &'a str,
    /// Whether the source's rows take the place of all rows.
    pub replace: bool,
}

impl Ingest {
    /// The parts over an install's catalog and its volumes' files; without `files`, only tables are loaded.
    #[must_use]
    pub fn new(state: IcebergState, files: Option<Arc<dyn SourceFiles>>) -> Self {
        Self { state, files }
    }

    /// The table at `place`, once the caller may write to it; `None` when there is none and the caller may create it.
    ///
    /// # Errors
    /// The catalog's refusal, or what failed.
    pub async fn target(&self, who: &Who, place: &Place) -> Result<Option<Target>, ApiError> {
        let to = destination(place, Vec::new())?;
        let (state, cap) = (&self.state, Cap::default());
        let (caller, ws, support) = (who.caller, who.workspace_id, &who.support_id);
        let table = match table::may_append(state, caller, &cap, ws, &to, support).await {
            Ok(table) => table,
            Err(IcebergError::NoSuchTable(_)) => {
                table::may_create(state, caller, &cap, ws, &to, support)
                    .await
                    .map_err(api_error)?;
                return Ok(None);
            }
            Err(e) => return Err(api_error(e)),
        };
        let of = (caller.org_id, ws);
        let read = read_for_work(state, of, WORK, table.id, None, READ_TIME)
            .await
            .map_err(api_error)?;
        // A table that went away since is a table to look at again.
        let Some((_, metadata)) = read else {
            return Err(unread("the table is gone"));
        };
        let metadata = metadata.map_err(|_| unread("its metadata does not read"))?;
        described(table.id, table.names, metadata.as_map())
            .map(Some)
            .ok_or_else(|| unread("its metadata has no current schema"))
    }

    /// Makes the empty table at `place`.
    ///
    /// # Errors
    /// The catalog's refusal, or what failed.
    pub async fn create(
        &self,
        who: &Who,
        place: &Place,
        columns: Vec<Column>,
    ) -> Result<(), ApiError> {
        let to = destination(place, columns)?;
        table::create(
            &self.state,
            who.caller,
            &Cap::default(),
            (who.workspace_id, None),
            &to,
            &who.support_id,
        )
        .await
        .map(|_| ())
    }

    /// The newest version of the file at `path`; `None` when there is no such file.
    ///
    /// # Errors
    /// The store's failure.
    pub async fn head(
        &self,
        who: &Who,
        volume: Uuid,
        path: &str,
    ) -> Result<Option<Head>, ApiError> {
        let failed = |e| internal(store_cause(&e));
        let mut tx = self
            .state
            .store
            .workspace(who.caller.org_id, who.workspace_id)
            .await
            .map_err(failed)?;
        let file: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM volume_files \
             WHERE volume_id = $1 AND path = $2 AND head_object IS NOT NULL AND deleted_at IS NULL",
        )
        .bind(volume)
        .bind(path)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| failed(e.into()))?;
        let Some(file) = file else {
            return Ok(None);
        };
        let found = versions::list(&mut tx, file, None, 1)
            .await
            .map_err(|e| failed(e.into()))?;
        tx.rollback().await.map_err(|e| failed(e.into()))?;
        Ok(found.versions.into_iter().find(|v| v.head).map(|v| Head {
            file,
            version: v.name,
        }))
    }

    /// Copies the file to where an engine of this machine reads it, for the write `id`; [`Ingest::remove`] takes it
    /// away. Any version but the newest is refused with `KRISHIV_FILE_CHANGED`.
    ///
    /// # Errors
    /// Why there is no copy.
    pub async fn bring(&self, who: &Who, id: Uuid, file: &File<'_>) -> Result<String, ApiError> {
        let Some(files) = &self.files else {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "The computes of this install do not read the files of volumes.",
            ));
        };
        let path = FilePath::new(file.path).map_err(|_| {
            ApiError::new(ErrorCode::InvalidRequest, "The file's path is not a path.")
        })?;
        let version = VersionName::parse(file.version)
            .ok_or_else(|| internal(Cause::new("a file version that is no name")))?;
        let source = LoadSource {
            volume_id: file.volume,
            path: &path,
            version: &version,
        };
        files
            .bring(&self.state.store, at(who, id), source)
            .await
            .map_err(copy_error)
    }

    /// Removes the copy of the write `id`.
    ///
    /// # Errors
    /// What kept it; the hourly sweep tries again.
    pub async fn remove(&self, who: &Who, id: Uuid) -> Result<(), Cause> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        files
            .remove(at(who, id))
            .await
            .map_err(|e| Cause::new("the copy of a file was not removed: ").plain(&e.to_string()))
    }

    /// Writes the source into the table and answers the rows, when the engine says. It must be awaited to the end: an
    /// engine goes on with what it was sent.
    ///
    /// # Errors
    /// Why nothing was written, or that nobody can tell (class `KRISHIV_LOAD_OUTCOME_UNKNOWN`).
    pub async fn write(
        &self,
        who: &Who,
        seat: Box<dyn LoadSeat>,
        write: &Write<'_>,
    ) -> Result<Option<u64>, ApiError> {
        let step = EngineStep::Write {
            table: write.target.names.clone(),
            columns: write.columns.to_vec(),
            key: write.key.to_owned(),
            replace: write.replace,
        };
        let end = seat
            .run(EngineLoad {
                operation_id: write.id,
                source: write.source.clone(),
                step,
                request_hash: Sha256::digest(write.key).into(),
                start_time: START_TIME,
                time: WRITE_TIME,
            })
            .await;
        let of = (who.caller.org_id, who.workspace_id);
        let after = write.target.sequence;
        let look = table::look(&self.state, of, write.target.id, write.key, after);
        outcome(look, end).await.map_err(reworded)
    }
}

/// How a write ended, by the engine's word and the table's.
async fn outcome(
    look: impl Future<Output = Look>,
    end: EngineEnd,
) -> Result<Option<u64>, ApiError> {
    match end {
        // A write of no rows may commit nothing.
        EngineEnd::Succeeded { rows: Some(0) } => Ok(Some(0)),
        EngineEnd::Succeeded { rows } => match look.await {
            Look::Absent => Err(unknown(Cause::new(
                "the engine says the load is done, and the table does not have it",
            ))),
            Look::Here | Look::Unsure => Ok(rows),
        },
        EngineEnd::NotRun(error) => Err(error),
        end => judged(look.await, end).map(|()| None),
    }
}

/// Has the compute read the first row of `source`; the columns are those of the statement `id`.
///
/// # Errors
/// The compute's refusal of the source.
pub async fn preview(
    seat: Box<dyn LoadSeat>,
    id: Uuid,
    source: EngineSource,
) -> Result<(), ApiError> {
    let step = EngineStep::Preview { rows: PREVIEW_ROWS };
    read(seat, id, source, step, PREVIEW_TIME).await
}

/// Has the compute read the highest value of `column` in the table `names`, as [`EngineStep::Highest`] says; the value
/// is the one of the statement `id`. It may read the whole table, so it has the time of a load.
///
/// # Errors
/// The compute's refusal of the table.
pub async fn highest(
    seat: Box<dyn LoadSeat>,
    id: Uuid,
    names: [String; 3],
    column: &str,
    micros: bool,
) -> Result<(), ApiError> {
    let source = EngineSource::Table { names, rows: None };
    let step = EngineStep::Highest {
        column: column.to_owned(),
        micros,
    };
    read(seat, id, source, step, WRITE_TIME).await
}

async fn read(
    seat: Box<dyn LoadSeat>,
    id: Uuid,
    source: EngineSource,
    step: EngineStep,
    time: Duration,
) -> Result<(), ApiError> {
    let end = seat
        .run(EngineLoad {
            operation_id: id,
            source,
            step,
            request_hash: Sha256::digest(id.as_bytes()).into(),
            start_time: START_TIME,
            time,
        })
        .await;
    match end {
        EngineEnd::Succeeded { .. } => Ok(()),
        EngineEnd::NotRun(error) => Err(error),
        EngineEnd::Failed { class, message } => {
            Err(ApiError::new(ErrorCode::InvalidRequest, message)
                .with_class(class.unwrap_or_else(|| FAILED_CLASS.to_owned()), None))
        }
        EngineEnd::Unknown { cause, .. } => Err(ApiError::new(
            ErrorCode::Unavailable,
            "The compute did not finish reading the source. Nothing was written.",
        )
        .with_class(FAILED_CLASS, None)
        .with_cause(cause)),
    }
}

/// The columns of a new table for a source with `columns`, each a name and Spark's word for its type. Every value of
/// the source fits.
///
/// # Errors
/// A type that no load writes, or no or too many columns.
pub fn fresh(columns: &[(String, String)]) -> Result<Vec<Column>, ApiError> {
    if columns.is_empty() || columns.len() > MAX_COLUMNS {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            format!(
                "The source has {} columns; a load takes 1 to {MAX_COLUMNS}.",
                columns.len()
            ),
        ));
    }
    columns
        .iter()
        .map(|(name, shown)| match widened(shown) {
            Some(column_type) => Ok(column(name, column_type)),
            None => Err(not_loaded(name, shown, "source")),
        })
        .collect()
}

/// The columns of `target` that the source's `columns` fill, with the table's types.
///
/// # Errors
/// [`SCHEMA_CHANGED`] for a column that the table lacks, [`TYPE_NOT_LOADED`] for a column of the table that a load
/// does not write.
pub fn onto(target: &Target, columns: &[(String, String)]) -> Result<Vec<Column>, ApiError> {
    let mut there: HashSet<String> = HashSet::new();
    for (name, _) in columns {
        let key = name_key(name);
        if !target.columns.iter().any(|c| name_key(&c.name) == key) {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                format!("The source has the column `{name}`, which the table does not have."),
            )
            .with_class(SCHEMA_CHANGED, None)
            .with_hint("Add the column to the table, or remove it from the source."));
        }
        there.insert(key);
    }
    target
        .columns
        .iter()
        .filter(|c| there.contains(&name_key(&c.name)))
        .map(|c| match c.column_type {
            Some(column_type) => Ok(column(&c.name, column_type)),
            None => Err(not_loaded(&c.name, &c.shown, "table")),
        })
        .collect()
}

fn column(name: &str, column_type: ColumnType) -> Column {
    Column {
        name: name.to_owned(),
        column_type,
        misfit: LoadMisfit::Fail,
    }
}

fn not_loaded(name: &str, shown: &str, of: &str) -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        format!("The {of}'s column `{name}` has the type {shown}, which a load does not write."),
    )
    .with_class(TYPE_NOT_LOADED, None)
}

/// The type of a new table's column for a source's: itself, or the next one that holds each of its values.
fn widened(shown: &str) -> Option<ColumnType> {
    match shown.trim().to_ascii_lowercase().as_str() {
        "tinyint" | "smallint" => Some(ColumnType::Int),
        "float" => Some(ColumnType::Double),
        _ => ColumnType::parse(shown),
    }
}

const fn at(who: &Who, id: Uuid) -> LoadAt {
    LoadAt {
        org_id: who.caller.org_id,
        workspace_id: who.workspace_id,
        operation_id: id,
    }
}

fn destination(place: &Place, columns: Vec<Column>) -> Result<Destination, ApiError> {
    let refused = || {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "The table's name is not allowed.",
        )
    };
    Ok(Destination {
        catalog: Name::lookup(&place.catalog).ok_or_else(refused)?,
        schema: Name::lookup(&place.schema).ok_or_else(refused)?,
        table: Name::new(NameLevel::Object, &place.table).map_err(|_| refused())?,
        columns,
    })
}

fn unread(why: &'static str) -> ApiError {
    ApiError::new(ErrorCode::Unavailable, "The table could not be read.")
        .with_cause(Cause::new("an ingest's table: ").words(why))
}

/// The words of a person's load, for one that a job repeats.
fn reworded(error: ApiError) -> ApiError {
    let words = match (error.class(), error.code()) {
        (Some(UNKNOWN_CLASS), _) => {
            "It is not known whether the source's rows are in the table. The next run looks, and loads them only if they \
             are not."
        }
        (Some(FAILED_CLASS), ErrorCode::Unavailable) => {
            "The compute did not finish the load. Nothing was written; the next run loads the source."
        }
        _ => return error,
    };
    let new = ApiError::new(error.code(), words)
        .with_class(error.class().unwrap_or(FAILED_CLASS).to_owned(), None);
    match error.cause() {
        Some(cause) => new.with_cause(cause.clone()),
        None => new,
    }
}

/// A table by its metadata; `None` when that has no current schema.
fn described(id: Uuid, names: [String; 3], metadata: &Map<String, Value>) -> Option<Target> {
    let list = |name: &str| {
        metadata
            .get(name)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
    };
    let current_schema = metadata.get("current-schema-id")?;
    let schema = list("schemas")
        .iter()
        .find(|s| s.get("schema-id") == Some(current_schema))?;
    let columns = schema
        .get("fields")?
        .as_array()?
        .iter()
        .map(|field| {
            let shown = field.get("type")?;
            let named = shown.as_str();
            Some(TargetColumn {
                name: field.get("name")?.as_str()?.to_owned(),
                column_type: named.and_then(ColumnType::of_iceberg),
                shown: named
                    .or_else(|| shown.get("type").and_then(Value::as_str))
                    .unwrap_or("unknown")
                    .to_owned(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    // Older writers say -1 for "none".
    let current = metadata
        .get("current-snapshot-id")
        .and_then(Value::as_i64)
        .filter(|id| *id != -1);
    let snapshots = list("snapshots");
    let summary = |snapshot: &Value, name: &str| -> Option<String> {
        Some(snapshot.get("summary")?.get(name)?.as_str()?.to_owned())
    };
    let rows = snapshots
        .iter()
        .find(|s| current.is_some() && s.get("snapshot-id").and_then(Value::as_i64) == current)
        .and_then(|s| summary(s, "total-records")?.parse().ok());
    Some(Target {
        id,
        names,
        columns,
        current,
        snapshots: snapshots
            .iter()
            .filter_map(|s| {
                Some(TargetSnapshot {
                    id: s.get("snapshot-id")?.as_i64()?,
                    parent: s.get("parent-snapshot-id").and_then(Value::as_i64),
                    key: summary(s, KEY),
                })
            })
            .collect(),
        rows,
        sequence: metadata.get("last-sequence-number").and_then(Value::as_i64),
    })
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use std::future::ready;

    use serde_json::json;

    use super::*;

    fn table(metadata: &Value) -> Target {
        let names = ["main", "raw", "orders"].map(str::to_owned);
        described(Uuid::nil(), names, metadata.as_object().unwrap()).unwrap()
    }

    fn orders() -> Target {
        table(&json!({
            "last-sequence-number": 2,
            "current-schema-id": 1,
            "schemas": [
                {"schema-id": 0, "fields": [{"id": 1, "name": "old", "type": "int", "required": false}]},
                {"schema-id": 1, "fields": [
                    {"id": 1, "name": "Id", "type": "long", "required": true},
                    {"id": 2, "name": "price", "type": "decimal(10, 2)", "required": false},
                    {"id": 3, "name": "tags", "type": {"type": "list", "element": "string"}, "required": false},
                    {"id": 4, "name": "seen", "type": "timestamp", "required": false},
                ]},
            ],
            "current-snapshot-id": 8,
            "snapshots": [
                {"snapshot-id": 7, "sequence-number": 1, "summary": {"total-records": "1"}},
                {"snapshot-id": 8, "parent-snapshot-id": 7, "sequence-number": 2,
                 "summary": {"total-records": "3", "krishiv.idempotency-key": "ingest/v1/x/1"}},
            ],
        }))
    }

    fn named(columns: &[(&str, &str)]) -> Vec<(String, String)> {
        columns
            .iter()
            .map(|(name, shown)| ((*name).to_owned(), (*shown).to_owned()))
            .collect()
    }

    #[test]
    fn a_table_is_described_by_its_current_schema_and_snapshot() {
        let target = orders();
        let types: Vec<_> = target.columns.iter().map(|c| c.column_type).collect();
        let decimal = ColumnType::Decimal {
            precision: 10,
            scale: 2,
        };
        let seen = Some(ColumnType::TimestampNtz);
        assert_eq!(types, [Some(ColumnType::BigInt), Some(decimal), None, seen]);
        assert_eq!(target.columns.get(2).unwrap().shown, "list");
        assert_eq!((target.current, target.rows), (Some(8), Some(3)));
        assert!(!target.is_empty());
        let last = target.snapshots.last().unwrap();
        assert_eq!(last.parent, Some(7));
        assert_eq!(last.key.as_deref(), Some("ingest/v1/x/1"));
    }

    #[test]
    fn a_table_with_no_snapshot_is_empty_and_one_that_does_not_say_is_not() {
        let mut metadata = json!({
            "current-schema-id": 0,
            "schemas": [{"schema-id": 0, "fields": []}],
            "current-snapshot-id": -1,
        });
        assert!(table(&metadata).is_empty());
        metadata["current-snapshot-id"] = json!(5);
        metadata["snapshots"] = json!([{"snapshot-id": 5, "summary": {}}]);
        assert!(!table(&metadata).is_empty());
    }

    #[test]
    fn a_file_fills_the_columns_it_has_with_the_tables_types() {
        let columns = onto(&orders(), &named(&[("price", "string"), ("ID", "string")])).unwrap();
        let columns: Vec<_> = columns.iter().map(|c| (&*c.name, c.column_type)).collect();
        let decimal = ColumnType::Decimal {
            precision: 10,
            scale: 2,
        };
        assert_eq!(columns, [("Id", ColumnType::BigInt), ("price", decimal)]);
    }

    #[test]
    fn a_new_column_and_a_type_no_load_writes_are_refused_by_name() {
        let new = onto(&orders(), &named(&[("id", "string"), ("city", "string")])).unwrap_err();
        assert_eq!(new.class(), Some(SCHEMA_CHANGED));
        assert!(new.message().contains("`city`"), "{}", new.message());
        let nested = onto(&orders(), &named(&[("tags", "string")])).unwrap_err();
        assert_eq!(nested.class(), Some(TYPE_NOT_LOADED));
        assert!(nested.message().contains("`tags`"), "{}", nested.message());
    }

    #[test]
    fn a_new_table_has_types_that_hold_every_value() {
        let columns = named(&[("a", "smallint"), ("b", "float"), ("c", "decimal(4,1)")]);
        let types: Vec<_> = fresh(&columns)
            .unwrap()
            .iter()
            .map(|c| c.column_type)
            .collect();
        let decimal = ColumnType::Decimal {
            precision: 4,
            scale: 1,
        };
        assert_eq!(types, [ColumnType::Int, ColumnType::Double, decimal]);
        let nested = fresh(&named(&[("a", "array<int>")])).unwrap_err();
        assert_eq!(nested.class(), Some(TYPE_NOT_LOADED));
        assert!(fresh(&[]).is_err());
    }

    #[tokio::test]
    async fn the_tables_history_decides_what_the_engine_left_open() {
        let lost = || EngineEnd::Unknown {
            over: true,
            cause: Cause::new("lost"),
        };
        assert_eq!(outcome(ready(Look::Here), lost()).await.unwrap(), None);
        let absent = outcome(ready(Look::Absent), lost()).await.unwrap_err();
        assert_eq!(absent.class(), Some(FAILED_CLASS));
        assert!(reworded(absent).message().contains("the next run"));
        let unsure = outcome(ready(Look::Unsure), lost()).await.unwrap_err();
        assert_eq!(unsure.class(), Some(UNKNOWN_CLASS));
        assert!(reworded(unsure).message().contains("The next run looks"));
        let done = |rows| EngineEnd::Succeeded { rows };
        let none = outcome(ready(Look::Absent), done(Some(0))).await;
        assert_eq!(none.unwrap(), Some(0));
        let three = outcome(ready(Look::Here), done(Some(3))).await;
        assert_eq!(three.unwrap(), Some(3));
        let false_claim = outcome(ready(Look::Absent), done(Some(3))).await;
        assert_eq!(false_claim.unwrap_err().class(), Some(UNKNOWN_CLASS));
    }
}
