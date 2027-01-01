// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `ingest` tasks load with ([`JobIngest`]): the catalog's tables, the volumes' files, the registered databases
//! and the statements of the run's compute, each asked as the principal the job runs as.
//!
//! An engine reads a file from this machine's disk, so files are loaded only where the table loads' routes are
//! ([`crate::table_loads`]). A database's table is opened by the engine itself, on every install; whether the principal
//! may read it is decided then.

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::volumes::VolumeReader as _;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_catalog::table_loads::ingest::{
    self, File, Ingest, Place, Target, Who, Write, fresh, onto,
};
use krishiv_platform_catalog::table_loads::request::{ColumnType, FileFormat, LoadEncoding};
use krishiv_platform_catalog::table_loads::runner::{Between, Bound, EngineSource, LoadSeat};
use krishiv_platform_computes::statement_api::{
    LoadPlace, StatementApi, load_page, load_place_by_id,
};
use krishiv_platform_jobs::ingest_loads::FileVersion;
use krishiv_platform_jobs::ingest_task::{
    Cursor, CursorKind, FILE_CHANGED, Order, Origin, Seen, SeenTable, StreamWork, VolumeLoads,
};
use krishiv_platform_jobs::loops::RunnerFuture;
use krishiv_platform_loads::definition::{Encoding, FileFormat as StreamFormat, Mode, Stream};
use krishiv_platform_loads::load::{Position, Range, SourceKey};
use krishiv_platform_loads::next::{Snapshot, Table};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, RunId};
use serde_json::Value;
use uuid::Uuid;

use crate::job_volumes::JobVolumes;
use crate::table_loads::Seat;

/// The [`VolumeLoads`] of an install.
#[derive(Debug, Clone)]
pub(crate) struct JobIngest {
    /// The catalog and the files.
    pub ingest: Ingest,
    /// The statements of the computes.
    pub statements: StatementApi,
    /// Which volumes a principal may read, and which databases it may use.
    pub volumes: JobVolumes,
}

impl JobIngest {
    async fn volume(&self, work: &StreamWork, name: &str) -> Result<Uuid, ApiError> {
        let path = format!("/Volumes/{}", name.replace('.', "/"));
        let found = self
            .volumes
            .resolve(&caller(work), work.holder.workspace_id, &path)
            .await?;
        found.map(|volume| volume.volume_id).ok_or_else(|| {
            ApiError::new(
                ErrorCode::NotFound,
                format!(
                    "There is no volume `{name}`, or the principal the job runs as may not read it."
                ),
            )
        })
    }

    /// The id and the stored name of the registered database `name`.
    async fn database(&self, work: &StreamWork, name: &str) -> Result<(Uuid, String), ApiError> {
        self.volumes
            .database(&caller(work), work.holder.workspace_id, name)
            .await?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::NotFound,
                    format!(
                        "There is no registered database `{name}`, or the principal the job runs as may not use it."
                    ),
                )
            })
    }

    /// The cursor of an `append` stream in the table `names`; `None` for a stream that copies everything.
    async fn cursor(
        &self,
        work: &StreamWork,
        names: [String; 3],
    ) -> Result<Option<Cursor>, ApiError> {
        let Some(column) = work
            .stream
            .cursor
            .as_deref()
            .filter(|_| work.stream.mode != Mode::Full)
        else {
            return Ok(None);
        };
        let source = EngineSource::Table {
            names: names.clone(),
            rows: None,
        };
        let kind = cursor_kind(&self.columns(work, &source).await?, column)?;
        let place = self.seat(work).await?;
        let (owner, id) = (place.owner.clone(), Uuid::now_v7());
        let micros = kind == CursorKind::Time;
        ingest::highest(self.boxed(place), id, names, column, micros).await?;
        let page = load_page(&self.statements, &owner, id, None)
            .await
            .map_err(|HttpError(e)| e)?;
        let value = page.rows.first().and_then(|row| row.first());
        let highest = match value {
            None | Some(Value::Null) => None,
            Some(value) => Some(position(kind, value).ok_or_else(|| {
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    format!("The highest value of the cursor column `{column}` is out of range."),
                )
            })?),
        };
        Ok(Some(Cursor { kind, highest }))
    }

    /// What an engine reads for the stream: the copy of its file, or the rows of its table. [`Self::close`] follows.
    async fn open(
        &self,
        work: &StreamWork,
        id: Uuid,
        file: Option<&FileVersion>,
        rows: Option<Between>,
    ) -> Result<EngineSource, ApiError> {
        match &work.from {
            Origin::Volume(name) => {
                let format = format(&work.stream)?;
                let version = file.ok_or_else(|| {
                    ApiError::new(
                        ErrorCode::Internal,
                        "The load names no version of its file.",
                    )
                })?;
                let file = File {
                    volume: self.volume(work, name).await?,
                    path: work.stream.path.as_deref().unwrap_or_default(),
                    version: &version.version,
                    format: &format,
                };
                let path = self.ingest.bring(&who(work), id, &file).await?;
                Ok(EngineSource::File { path, format })
            }
            Origin::Catalog(name) => {
                let (_, name) = self.database(work, name).await?;
                let names = table_names(name, &work.stream)?;
                Ok(EngineSource::Table { names, rows })
            }
        }
    }

    async fn close(&self, work: &StreamWork, id: Uuid) {
        if matches!(work.from, Origin::Catalog(_)) {
            return;
        }
        if let Err(cause) = self.ingest.remove(&who(work), id).await {
            // The hourly sweep removes it.
            tracing::warn!(cause = %cause, "an ingest's copy of a file was left");
        }
    }

    async fn target(&self, work: &StreamWork) -> Result<Option<Target>, ApiError> {
        self.ingest.target(&who(work), &place(work)?).await
    }

    /// The principal's place on the run's compute, for a statement that writes.
    async fn seat(&self, work: &StreamWork) -> Result<LoadPlace, ApiError> {
        let place = load_place_by_id(
            &self.statements,
            &caller(work),
            &Recorder::default(),
            work.holder.workspace_id,
            work.compute,
        )
        .await
        .map_err(|HttpError(e)| e)?;
        if place.may_write {
            Ok(place)
        } else {
            Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "This compute runs only statements that read.",
            ))
        }
    }

    fn boxed(&self, place: LoadPlace) -> Box<dyn LoadSeat> {
        let api = self.statements.clone();
        Box::new(Seat { api, place })
    }

    /// The names and types of the columns of `source`.
    async fn columns(
        &self,
        work: &StreamWork,
        source: &EngineSource,
    ) -> Result<Vec<(String, String)>, ApiError> {
        let place = self.seat(work).await?;
        let owner = place.owner.clone();
        let id = Uuid::now_v7();
        // The columns do not depend on the rows, and a row of the whole table is found sooner.
        let source = match source.clone() {
            EngineSource::Table { names, .. } => EngineSource::Table { names, rows: None },
            file @ EngineSource::File { .. } => file,
        };
        ingest::preview(self.boxed(place), id, source).await?;
        let page = load_page(&self.statements, &owner, id, None)
            .await
            .map_err(|HttpError(e)| e)?;
        Ok(page
            .columns
            .into_iter()
            .map(|column| (column.name, column.type_name))
            .collect())
    }

    async fn make_table(
        &self,
        work: &StreamWork,
        file: Option<&FileVersion>,
    ) -> Result<(), ApiError> {
        let id = Uuid::now_v7();
        let columns = match self.open(work, id, file, None).await {
            Ok(source) => self.columns(work, &source).await,
            Err(e) => Err(e),
        };
        self.close(work, id).await;
        let columns = fresh(&columns?)?;
        self.ingest.create(&who(work), &place(work)?, columns).await
    }

    async fn load(&self, work: &StreamWork, order: &Order) -> Result<Option<u64>, ApiError> {
        let rows = between(work, order)?;
        // The load has its number for that table; another of the same name starts over.
        let Some(target) = self.target(work).await?.filter(|t| t.id == order.table) else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The table changed while the source was loaded.",
            )
            .with_class(FILE_CHANGED, None));
        };
        let id = order.query_id;
        let ended = match self.open(work, id, order.file.as_ref(), rows).await {
            Ok(source) => self.write(work, order, &target, &source).await,
            Err(e) => Err(e),
        };
        self.close(work, id).await;
        ended
    }

    async fn write(
        &self,
        work: &StreamWork,
        order: &Order,
        target: &Target,
        source: &EngineSource,
    ) -> Result<Option<u64>, ApiError> {
        let columns = onto(target, &self.columns(work, source).await?)?;
        let seat = self.boxed(self.seat(work).await?);
        let write = Write {
            id: order.query_id,
            source,
            target,
            columns: &columns,
            key: &order.key,
            replace: order.range.replace,
        };
        self.ingest.write(&who(work), seat, &write).await
    }

    async fn look_at_file(&self, work: &StreamWork, name: &str) -> Result<Seen, ApiError> {
        let volume = self.volume(work, name).await?;
        let path = work.stream.path.clone().unwrap_or_default();
        let head = self.ingest.head(&who(work), volume, &path).await?;
        let Some(head) = head else {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                format!("There is no file `{path}` in the volume `{name}`."),
            ));
        };
        Ok(Seen {
            source: SourceKey {
                connection: volume,
                remote: path,
            },
            file: Some(FileVersion {
                id: head.file,
                version: head.version,
            }),
            cursor: None,
            table: self.target(work).await?.map(seen),
        })
    }

    async fn look_at_table(&self, work: &StreamWork, name: &str) -> Result<Seen, ApiError> {
        let (id, name) = self.database(work, name).await?;
        // The table first: it costs the database nothing, and it may refuse the principal.
        let table = self.target(work).await?.map(seen);
        let names = table_names(name, &work.stream)?;
        Ok(Seen {
            source: SourceKey {
                connection: id,
                remote: work.stream.table.clone(),
            },
            file: None,
            cursor: self.cursor(work, names).await?,
            table,
        })
    }
}

impl VolumeLoads for JobIngest {
    fn look<'a>(&'a self, work: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>> {
        Box::pin(async move {
            match &work.from {
                Origin::Volume(name) => self.look_at_file(work, name).await,
                Origin::Catalog(name) => self.look_at_table(work, name).await,
            }
        })
    }

    fn make<'a>(
        &'a self,
        work: &'a StreamWork,
        file: Option<&'a FileVersion>,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        let (loads, work, file) = (self.clone(), work.clone(), file.cloned());
        to_the_end(async move { loads.make_table(&work, file.as_ref()).await })
    }

    fn send<'a>(
        &'a self,
        work: &'a StreamWork,
        order: &'a Order,
    ) -> RunnerFuture<'a, Result<Option<u64>, ApiError>> {
        let (loads, work, order) = (self.clone(), work.clone(), order.clone());
        to_the_end(async move { loads.load(&work, &order).await })
    }
}

/// Runs `work` in a task of its own: what was sent to an engine is followed, and its copy removed, though nobody waits.
fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = Result<T, ApiError>> + Send + 'static,
) -> RunnerFuture<'static, Result<T, ApiError>> {
    let work = tokio::spawn(work);
    Box::pin(async move {
        work.await.unwrap_or_else(|_| {
            Err(
                ApiError::new(ErrorCode::Internal, "The load stopped without an answer.")
                    .with_cause(Cause::new("the load's own task ended without an answer")),
            )
        })
    })
}

/// The loads of an install without them: each is refused with the reason.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoIngest;

impl NoIngest {
    fn refusal<'a, T: Send + 'a>() -> RunnerFuture<'a, Result<T, ApiError>> {
        Box::pin(std::future::ready(Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "This install runs no ingest tasks.",
        ))))
    }
}

impl VolumeLoads for NoIngest {
    fn look<'a>(&'a self, _: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>> {
        Self::refusal()
    }

    fn make<'a>(
        &'a self,
        _: &'a StreamWork,
        _: Option<&'a FileVersion>,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        Self::refusal()
    }

    fn send<'a>(
        &'a self,
        _: &'a StreamWork,
        _: &'a Order,
    ) -> RunnerFuture<'a, Result<Option<u64>, ApiError>> {
        Self::refusal()
    }
}

const fn caller(work: &StreamWork) -> Caller {
    Caller {
        org_id: work.holder.org_id,
        principal_id: work.run_as,
    }
}

fn who(work: &StreamWork) -> Who {
    Who {
        caller: caller(work),
        workspace_id: work.holder.workspace_id,
        support_id: RunId::from_uuid(work.run).to_string(),
    }
}

fn place(work: &StreamWork) -> Result<Place, ApiError> {
    let (catalog, schema) = work.into.split_once('.').ok_or_else(|| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "The task's `into` names no schema.",
        )
    })?;
    Ok(Place {
        catalog: catalog.to_owned(),
        schema: schema.to_owned(),
        table: work.stream.target().to_owned(),
    })
}

/// The three names of the table that `stream` reads in the database `catalog`.
fn table_names(catalog: String, stream: &Stream) -> Result<[String; 3], ApiError> {
    let (schema, table) = stream.table.split_once('.').ok_or_else(|| {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "The stream's `table` names no schema of the database.",
        )
    })?;
    Ok([catalog, schema.to_owned(), table.to_owned()])
}

/// What the values of the cursor `column` are, by the engine's word for its type.
fn cursor_kind(columns: &[(String, String)], column: &str) -> Result<CursorKind, ApiError> {
    let refused = |message| ApiError::new(ErrorCode::InvalidRequest, message);
    let wanted = column.to_lowercase();
    let Some((_, shown)) = columns
        .iter()
        .find(|(name, _)| name.to_lowercase() == wanted)
    else {
        return Err(refused(format!(
            "The table has no column `{column}`, which the stream's `cursor` names."
        )));
    };
    match shown.trim().to_ascii_lowercase().as_str() {
        "tinyint" | "smallint" | "int" | "bigint" => Ok(CursorKind::Number),
        "timestamp" => Ok(CursorKind::Time),
        "timestamp_ntz" => Ok(CursorKind::LocalTime),
        other => match ColumnType::parse(other) {
            Some(ColumnType::Decimal { scale: 0, .. }) => Ok(CursorKind::Number),
            _ => Err(refused(format!(
                "The cursor column `{column}` has the type {shown}. A cursor is a whole number or a timestamp."
            ))),
        },
    }
}

/// The highest value of a cursor as a result page shows it: microseconds for a point in time.
fn position(kind: CursorKind, value: &Value) -> Option<Position> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    match kind {
        CursorKind::Number => text.parse().ok().map(Position::Number),
        CursorKind::Time => text.parse().ok().map(Position::Time),
        CursorKind::LocalTime => {
            let clock: DateTime = text.parse().ok()?;
            let at = clock.to_zoned(TimeZone::UTC).ok()?.timestamp();
            Some(Position::Time(at.as_microsecond()))
        }
    }
}

/// The rows of the stream's table that `order` covers; `None` for all of them, and for a file.
fn between(work: &StreamWork, order: &Order) -> Result<Option<Between>, ApiError> {
    if order.range.replace || matches!(work.from, Origin::Volume(_)) {
        return Ok(None);
    }
    let wrong = || {
        ApiError::new(
            ErrorCode::Internal,
            "The load's range does not fit the stream's cursor.",
        )
    };
    let bound = |position| match (order.cursor, position) {
        (Some(CursorKind::Number), Position::Number(number)) => Ok(Bound::Number(number)),
        (Some(CursorKind::Time), Position::Time(micros)) => Ok(Bound::Time(micros)),
        (Some(CursorKind::LocalTime), Position::Time(micros)) => Ok(Bound::LocalTime(micros)),
        _ => Err(wrong()),
    };
    let Range { from, to, .. } = order.range;
    Ok(Some(Between {
        column: work.stream.cursor.clone().ok_or_else(wrong)?,
        from: from.map(bound).transpose()?,
        to: bound(to.ok_or_else(wrong)?)?,
    }))
}

fn seen(target: Target) -> SeenTable {
    SeenTable {
        id: target.id,
        empty: target.is_empty(),
        history: Table {
            current: target.current,
            snapshots: target
                .snapshots
                .into_iter()
                .map(|snapshot| Snapshot {
                    id: snapshot.id,
                    parent: snapshot.parent,
                    write_key: snapshot.key,
                })
                .collect(),
        },
    }
}

/// How a stream's file is read; its options without a value have Spark's defaults, and a header.
fn format(stream: &Stream) -> Result<FileFormat, ApiError> {
    let multi_line = stream.multi_line.unwrap_or(false);
    match stream.format {
        Some(StreamFormat::Csv) => Ok(FileFormat::Csv {
            header: stream.header.unwrap_or(true),
            separator: stream
                .separator
                .as_ref()
                .and_then(|text| text.chars().next())
                .unwrap_or(','),
            encoding: match stream.encoding {
                Some(Encoding::Latin1) => LoadEncoding::Latin1,
                Some(Encoding::Utf16) => LoadEncoding::Utf16,
                Some(Encoding::Utf8) | None => LoadEncoding::Utf8,
            },
            multi_line,
        }),
        Some(StreamFormat::Json) => Ok(FileFormat::Json { multi_line }),
        Some(StreamFormat::Parquet) => Ok(FileFormat::Parquet),
        None => Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "The stream does not say its file's format.",
        )),
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use krishiv_platform_jobs::scheduler::Holder;
    use serde_json::json;

    use super::*;

    fn work(stream: Value) -> StreamWork {
        StreamWork {
            holder: Holder {
                org_id: Uuid::from_u128(1),
                workspace_id: Uuid::from_u128(2),
            },
            run: Uuid::from_u128(3),
            run_as: Uuid::from_u128(4),
            compute: Uuid::from_u128(5),
            from: Origin::Volume("main.raw.drop".to_owned()),
            into: "main.raw".to_owned(),
            stream: serde_json::from_value(stream).unwrap(),
        }
    }

    #[test]
    fn a_stream_writes_the_table_of_its_name_as_the_runs_principal() {
        let work =
            work(json!({"table": "orders", "path": "a.csv", "format": "csv", "mode": "full"}));
        let place = place(&work).unwrap();
        assert_eq!(
            [&*place.catalog, &*place.schema, &*place.table],
            ["main", "raw", "orders"]
        );
        assert_eq!(who(&work).caller.principal_id, work.run_as);
        assert_eq!(
            format(&work.stream).unwrap(),
            FileFormat::Csv {
                header: true,
                separator: ',',
                encoding: LoadEncoding::Utf8,
                multi_line: false,
            }
        );
    }

    #[test]
    fn a_streams_options_say_how_its_file_is_read() {
        let csv = work(json!({
            "table": "t", "path": "a", "format": "csv", "mode": "full", "header": false, "separator": "\t",
            "encoding": "latin1", "multi_line": true,
        }));
        assert_eq!(
            format(&csv.stream).unwrap(),
            FileFormat::Csv {
                header: false,
                separator: '\t',
                encoding: LoadEncoding::Latin1,
                multi_line: true,
            }
        );
        let parquet = work(json!({"table": "t", "path": "a", "format": "parquet", "mode": "full"}));
        assert_eq!(format(&parquet.stream).unwrap(), FileFormat::Parquet);
    }

    fn copy() -> StreamWork {
        StreamWork {
            from: Origin::Catalog("shop".to_owned()),
            ..work(json!({"table": "public.orders", "mode": "append", "cursor": "id"}))
        }
    }

    fn order(cursor: Option<CursorKind>, range: Range) -> Order {
        Order {
            query_id: Uuid::from_u128(6),
            table: Uuid::from_u128(7),
            file: None,
            cursor,
            key: "k".to_owned(),
            range,
        }
    }

    #[test]
    fn a_databases_table_has_its_schema_and_writes_the_table_of_its_last_name() {
        let work = copy();
        let names = table_names("Shop".to_owned(), &work.stream).unwrap();
        assert_eq!(names, ["Shop", "public", "orders"]);
        assert_eq!(place(&work).unwrap().table, "orders");
    }

    #[test]
    fn a_cursor_is_a_whole_number_or_a_timestamp() {
        let columns: Vec<_> = [
            ("Id", "bigint"),
            ("n", "decimal(20,0)"),
            ("at", "timestamp"),
            ("local", "timestamp_ntz"),
            ("price", "decimal(10,2)"),
            ("day", "date"),
            ("name", "string"),
        ]
        .map(|(name, shown)| (name.to_owned(), shown.to_owned()))
        .into();
        for (name, kind) in [
            ("id", CursorKind::Number),
            ("n", CursorKind::Number),
            ("at", CursorKind::Time),
            ("local", CursorKind::LocalTime),
        ] {
            assert_eq!(cursor_kind(&columns, name).unwrap(), kind, "{name}");
        }
        for name in ["price", "day", "name", "gone"] {
            let refused = cursor_kind(&columns, name).unwrap_err();
            assert!(refused.message().contains(&format!("`{name}`")), "{name}");
        }
    }

    #[test]
    fn a_highest_value_is_read_as_the_result_shows_it() {
        let wide = "99999999999999999999";
        for (kind, value, expected) in [
            (CursorKind::Number, json!(7), Some(Position::Number(7))),
            (
                CursorKind::Number,
                json!(wide),
                Some(Position::Number(99_999_999_999_999_999_999)),
            ),
            (CursorKind::Time, json!("-5"), Some(Position::Time(-5))),
            (
                CursorKind::LocalTime,
                json!("1970-01-02 00:00:00.000001"),
                Some(Position::Time(86_400_000_001)),
            ),
            (CursorKind::LocalTime, json!("soon"), None),
            (CursorKind::Number, json!("1.5"), None),
            (CursorKind::Number, json!(true), None),
        ] {
            assert_eq!(position(kind, &value), expected, "{value}");
        }
    }

    #[test]
    fn a_load_reads_the_rows_of_its_range_and_only_with_the_cursors_type() {
        let numbers = Range {
            from: Some(Position::Number(3)),
            to: Some(Position::Number(9)),
            replace: false,
        };
        let rows = between(&copy(), &order(Some(CursorKind::Number), numbers)).unwrap();
        let expected = Between {
            column: "id".to_owned(),
            from: Some(Bound::Number(3)),
            to: Bound::Number(9),
        };
        assert_eq!(rows, Some(expected));
        let local = Range {
            from: None,
            to: Some(Position::Time(9)),
            replace: false,
        };
        let rows = between(&copy(), &order(Some(CursorKind::LocalTime), local)).unwrap();
        assert_eq!(rows.unwrap().to, Bound::LocalTime(9));
        assert!(between(&copy(), &order(Some(CursorKind::Time), numbers)).is_err());
        assert!(between(&copy(), &order(None, numbers)).is_err());
        // Without an end it would add every row again.
        let open = Range {
            to: None,
            ..numbers
        };
        assert!(between(&copy(), &order(Some(CursorKind::Number), open)).is_err());
        let all = Range {
            from: None,
            to: None,
            replace: true,
        };
        assert_eq!(between(&copy(), &order(None, all)).unwrap(), None);
    }

    #[tokio::test]
    async fn an_install_without_the_loads_says_so() {
        let work = work(json!({"table": "t", "path": "a", "format": "json", "mode": "full"}));
        let refused = NoIngest.look(&work).await.unwrap_err();
        assert!(refused.status() < 500);
        assert!(refused.message().contains("runs no ingest tasks"));
    }

    #[tokio::test]
    async fn a_load_goes_on_when_nobody_waits_for_it() {
        let (done, seen) = tokio::sync::oneshot::channel();
        let load = to_the_end(async move {
            tokio::task::yield_now().await;
            let _ = done.send(());
            Ok(())
        });
        drop(load);
        seen.await.unwrap();
    }
}
