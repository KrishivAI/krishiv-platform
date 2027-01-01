// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The table loads' runner: the catalog's `POST /table-loads` over the computes' statements.
//!
//! The catalog and the compute modules do not know each other; this one turns the catalog's checked load into the
//! engine client's plan and the statement's end into the load's. No text of a request becomes SQL on the way: the
//! plan is typed ([`krishiv_platform_engine_client::load`]).
//!
//! An engine reads a file from this machine's disk, so the routes are there only for computes of the `local`
//! backend and an install with a storage root ([`leave_out`] takes them out of the table otherwise).

use std::time::Duration;

use axum::extract::FromRef;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiRouter, Caller, HttpError, RouteEntry, store_cause};
use krishiv_platform_catalog::table_loads::request::{
    Column, ColumnType, FileFormat, LoadEncoding, LoadMisfit,
};
use krishiv_platform_catalog::table_loads::route::{self, TableLoads};
use krishiv_platform_catalog::table_loads::runner::{
    Answer, Between, Bound, EngineEnd, EngineLoad, EngineSource, EngineStep, LoadRunner, LoadSeat,
};
use krishiv_platform_computes::statement_api::{
    LOAD_START_MAX, LoadEnd, LoadPlace, StatementApi, TableLoad, load_entries, load_place,
    load_submitted, mount_load_preview, run_load,
};
use krishiv_platform_engine_client::load::{self, LoadPlan};
use krishiv_platform_store::Store;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::serve::{START_STEP_TIMEOUT, ServeError, log};

/// Takes the table loads' routes out of `entries`: an install whose engines cannot read the volumes' files.
pub fn leave_out(entries: &mut Vec<&'static RouteEntry>) {
    let mut loads = route::entries();
    loads.extend(load_entries());
    entries.retain(|entry| !loads.iter().any(|load| std::ptr::eq(*load, *entry)));
}

/// Ends the loads a stopped `platformd` left open, then mounts the routes: recovery must not see a load of this run.
///
/// # Errors
/// [`ServeError`] when the recovery fails or takes too long, or a route is refused.
pub(crate) async fn mount<S>(
    router: ApiRouter<S>,
    loads: &TableLoads,
) -> Result<ApiRouter<S>, ServeError>
where
    S: Clone + Send + Sync + 'static,
    StatementApi: FromRef<S>,
{
    let ended = tokio::time::timeout(START_STEP_TIMEOUT, loads.recover())
        .await
        .map_err(|_| ServeError::Timeout("the table loads' recovery"))??;
    if ended > 0 {
        log("table_loads", &format!("ended {ended} stopped load(s)"));
    }
    let router = route::mount_table_loads(router, loads)?;
    Ok(mount_load_preview(router)?)
}

/// The [`LoadRunner`] over the statement routes' state.
#[derive(Debug, Clone)]
pub struct StatementLoads {
    api: StatementApi,
    store: Store,
}

impl StatementLoads {
    /// Over `api`, the one the statement routes answer from: its sessions hold a preview's rows.
    #[must_use]
    pub const fn new(api: StatementApi, store: Store) -> Self {
        Self { api, store }
    }
}

impl LoadRunner for StatementLoads {
    fn admit<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute: &'a str,
    ) -> Answer<'a, Result<Box<dyn LoadSeat>, HttpError>> {
        Box::pin(async move {
            let place = load_place(&self.api, caller, recorder, workspace_id, compute).await?;
            let api = self.api.clone();
            Ok(Box::new(Seat { api, place }) as Box<dyn LoadSeat>)
        })
    }

    fn was_submitted(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        operation_id: Uuid,
    ) -> Answer<'_, Result<bool, ApiError>> {
        Box::pin(async move {
            load_submitted(&self.store, (org_id, workspace_id), operation_id)
                .await
                .map_err(|e| {
                    ApiError::new(
                        ErrorCode::Internal,
                        "The load's statement could not be read.",
                    )
                    .with_cause(Cause::new("the load's statement: ").cause(&store_cause(&e)))
                })
        })
    }
}

/// A caller's place on a compute, for the catalog's loads.
pub(crate) struct Seat {
    pub(crate) api: StatementApi,
    pub(crate) place: LoadPlace,
}

impl LoadSeat for Seat {
    fn may_write(&self) -> bool {
        self.place.may_write
    }

    fn run(self: Box<Self>, load: EngineLoad) -> Answer<'static, EngineEnd> {
        Box::pin(async move {
            let Some(plan) = plan(&load) else {
                return EngineEnd::NotRun(ApiError::new(
                    ErrorCode::InvalidRequest,
                    "The load has no columns, or a decimal outside 1 to 38 digits.",
                ));
            };
            let Self { api, place } = *self;
            let file = match load.source {
                EngineSource::File { path, .. } => path,
                EngineSource::Table { .. } => String::new(),
            };
            let load = TableLoad {
                owner: place.owner,
                compute_id: place.compute_id,
                id: load.operation_id,
                outside: place.outside,
                plan,
                request_hash: load.request_hash,
                start_time: Duration::min(load.start_time, LOAD_START_MAX),
                time: load.time,
            };
            end(run_load(&api, load).await, &file)
        })
    }
}

/// The end as the catalog takes it. The caller reads the engine's message, so it does not name the copy `file`,
/// which is empty for a table.
fn end(end: LoadEnd, file: &str) -> EngineEnd {
    match end {
        LoadEnd::Succeeded { rows } => EngineEnd::Succeeded { rows },
        LoadEnd::NotRun(refusal) => EngineEnd::NotRun(refusal),
        LoadEnd::Failed(failure) => EngineEnd::Failed {
            class: Some(failure.class).filter(|class| !class.is_empty()),
            message: without_path(&failure.message, file),
        },
        LoadEnd::Unknown { over, cause } => EngineEnd::Unknown { over, cause },
    }
}

/// `message` with "the file" for the path of this machine's copy, which is not the caller's to know.
fn without_path(message: &str, file: &str) -> String {
    if file.is_empty() {
        return message.to_owned();
    }
    ["file://", "file:", ""]
        .iter()
        .fold(message.to_owned(), |message, scheme| {
            message.replace(&format!("{scheme}{file}"), "the file")
        })
}

/// The engine's plan of `load`; `None` for columns no engine takes, which the request's check refuses first, and for
/// the highest value of a file.
fn plan(load: &EngineLoad) -> Option<LoadPlan> {
    let source = source(&load.source);
    match &load.step {
        EngineStep::Preview { rows } => Some(load::preview(&source, *rows)),
        EngineStep::Highest { column, micros } => match &source {
            load::Source::Table { name, .. } => Some(load::highest(name, column, *micros)),
            load::Source::File { .. } => None,
        },
        EngineStep::Append { table, columns } => {
            let (table, columns) = target(table, columns)?;
            load::append(&source, &columns, &table, &load.operation_id.to_string())
        }
        EngineStep::Write {
            table,
            columns,
            key,
            replace,
        } => {
            let (table, columns) = target(table, columns)?;
            if *replace {
                load::replace(&source, &columns, &table, key)
            } else {
                load::append(&source, &columns, &table, key)
            }
        }
    }
}

fn source(source: &EngineSource) -> load::Source {
    match source {
        EngineSource::File { path, format: of } => load::Source::File {
            path: path.clone(),
            format: format(of),
        },
        EngineSource::Table { names, rows } => load::Source::Table {
            name: table_name(names),
            rows: rows
                .as_ref()
                .map(|Between { column, from, to }| load::Between {
                    column: column.clone(),
                    from: from.map(bound),
                    to: bound(*to),
                }),
        },
    }
}

const fn bound(bound: Bound) -> load::Bound {
    match bound {
        Bound::Number(number) => load::Bound::Number(number),
        Bound::Time(micros) => load::Bound::Time(micros),
        Bound::LocalTime(micros) => load::Bound::LocalTime(micros),
    }
}

fn table_name([catalog, schema, table]: &[String; 3]) -> load::TableName {
    load::TableName {
        catalog: catalog.clone(),
        schema: schema.clone(),
        table: table.clone(),
    }
}

fn target(
    names: &[String; 3],
    columns: &[Column],
) -> Option<(load::TableName, Vec<load::LoadColumn>)> {
    let columns = columns.iter().map(column).collect::<Option<Vec<_>>>()?;
    Some((table_name(names), columns))
}

const fn format(format: &FileFormat) -> load::Format {
    match *format {
        FileFormat::Csv {
            header,
            separator,
            encoding,
            multi_line,
        } => load::Format::Csv {
            header,
            separator,
            encoding: match encoding {
                LoadEncoding::Utf8 => load::Encoding::Utf8,
                LoadEncoding::Latin1 => load::Encoding::Latin1,
                LoadEncoding::Utf16 => load::Encoding::Utf16,
            },
            multi_line,
        },
        FileFormat::Json { multi_line } => load::Format::Json { multi_line },
        FileFormat::Parquet => load::Format::Parquet,
    }
}

fn column(column: &Column) -> Option<load::LoadColumn> {
    let column_type = match column.column_type {
        ColumnType::String => load::ColumnType::String,
        ColumnType::BigInt => load::ColumnType::BigInt,
        ColumnType::Int => load::ColumnType::Int,
        ColumnType::Double => load::ColumnType::Double,
        ColumnType::Boolean => load::ColumnType::Boolean,
        ColumnType::Date => load::ColumnType::Date,
        ColumnType::Timestamp => load::ColumnType::Timestamp,
        ColumnType::TimestampNtz => load::ColumnType::TimestampNtz,
        ColumnType::Decimal { precision, scale } => load::ColumnType::decimal(precision, scale)?,
    };
    Some(load::LoadColumn {
        name: column.name.clone(),
        column_type,
        misfit: match column.misfit {
            LoadMisfit::Fail => load::Misfit::Fail,
            LoadMisfit::Empty => load::Misfit::Empty,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(step: EngineStep) -> EngineLoad {
        EngineLoad {
            operation_id: Uuid::from_u128(7),
            source: EngineSource::File {
                path: "/files/.load/a".to_owned(),
                format: FileFormat::Parquet,
            },
            step,
            request_hash: [0; 32],
            start_time: Duration::from_secs(1),
            time: Duration::from_secs(1),
        }
    }

    fn append(column_type: ColumnType) -> EngineLoad {
        of(EngineStep::Append {
            table: ["c", "s", "t"].map(str::to_owned),
            columns: vec![Column {
                name: "a".to_owned(),
                column_type,
                misfit: LoadMisfit::Empty,
            }],
        })
    }

    #[test]
    fn each_step_and_each_type_has_its_plan() {
        let preview = plan(&of(EngineStep::Preview { rows: 5 })).map(|p| p.step());
        assert_eq!(preview, Some(load::LoadStep::Preview));
        for column_type in [
            ColumnType::String,
            ColumnType::BigInt,
            ColumnType::Int,
            ColumnType::Double,
            ColumnType::Boolean,
            ColumnType::Date,
            ColumnType::Timestamp,
            ColumnType::TimestampNtz,
            ColumnType::Decimal {
                precision: 10,
                scale: 2,
            },
        ] {
            let step = plan(&append(column_type)).map(|p| p.step());
            assert_eq!(step, Some(load::LoadStep::Append), "{column_type:?}");
        }
        let wide = ColumnType::Decimal {
            precision: 39,
            scale: 0,
        };
        assert!(plan(&append(wide)).is_none());
        for replace in [true, false] {
            let write = of(EngineStep::Write {
                table: ["c", "s", "t"].map(str::to_owned),
                columns: vec![Column {
                    name: "a".to_owned(),
                    column_type: ColumnType::Int,
                    misfit: LoadMisfit::Fail,
                }],
                key: "ingest:1".to_owned(),
                replace,
            });
            let step = plan(&write).map(|p| p.step());
            assert_eq!(step, Some(load::LoadStep::Append), "{replace}");
        }
    }

    #[test]
    fn a_highest_value_is_read_from_a_table_and_not_from_a_file() {
        let highest = || EngineStep::Highest {
            column: "id".to_owned(),
            micros: false,
        };
        assert!(plan(&of(highest())).is_none());
        let names = ["shop", "public", "orders"].map(str::to_owned);
        let table = EngineLoad {
            source: EngineSource::Table { names, rows: None },
            ..of(highest())
        };
        let step = plan(&table).map(|p| p.step());
        assert_eq!(step, Some(load::LoadStep::Preview));
    }

    #[test]
    fn a_table_is_read_by_its_names_and_its_range() {
        let rows = Between {
            column: "at".to_owned(),
            from: Some(Bound::Time(1)),
            to: Bound::Time(2),
        };
        let names = ["shop", "public", "orders"].map(str::to_owned);
        let expected = load::Source::Table {
            name: table_name(&names),
            rows: Some(load::Between {
                column: "at".to_owned(),
                from: Some(load::Bound::Time(1)),
                to: load::Bound::Time(2),
            }),
        };
        let table = EngineSource::Table {
            names,
            rows: Some(rows),
        };
        assert_eq!(source(&table), expected);
    }

    #[test]
    fn an_engine_message_does_not_name_the_copy() {
        for (message, shown) in [
            (
                "bad row in file:///files/.load/a, line 2",
                "bad row in the file, line 2",
            ),
            ("cannot read file:/files/.load/a", "cannot read the file"),
            (
                "'/files/.load/a' is not Parquet",
                "'the file' is not Parquet",
            ),
            ("division by zero", "division by zero"),
        ] {
            assert_eq!(without_path(message, "/files/.load/a"), shown);
        }
        assert_eq!(without_path("division by zero", ""), "division by zero");
    }

    #[test]
    fn a_format_keeps_every_setting() {
        for (encoding, expected) in [
            (LoadEncoding::Utf8, load::Encoding::Utf8),
            (LoadEncoding::Latin1, load::Encoding::Latin1),
            (LoadEncoding::Utf16, load::Encoding::Utf16),
        ] {
            let csv = FileFormat::Csv {
                header: true,
                separator: ';',
                encoding,
                multi_line: false,
            };
            let expected = load::Format::Csv {
                header: true,
                separator: ';',
                encoding: expected,
                multi_line: false,
            };
            assert_eq!(format(&csv), expected);
        }
        let json = FileFormat::Json { multi_line: true };
        assert_eq!(format(&json), load::Format::Json { multi_line: true });
    }

    #[test]
    fn the_routes_can_be_left_out() {
        let mut entries = route::entries();
        entries.extend(load_entries());
        entries.extend(krishiv_platform_computes::statement_api::entries());
        leave_out(&mut entries);
        assert_eq!(
            entries.len(),
            krishiv_platform_computes::statement_api::entries().len()
        );
    }
}
