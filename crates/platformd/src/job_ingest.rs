// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `ingest` tasks load with ([`JobIngest`]): the catalog's tables, the volumes' files and the statements of the
//! run's compute, each asked as the principal the job runs as.
//!
//! An engine reads the file from this machine's disk, so there is one only where the table loads' routes are
//! ([`crate::table_loads`]); elsewhere each attempt fails with the reason ([`NoIngest`]).

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::volumes::VolumeReader as _;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_catalog::table_loads::ingest::{
    self, File, Ingest, Place, Target, Who, Write, fresh, onto,
};
use krishiv_platform_catalog::table_loads::request::{FileFormat, LoadEncoding};
use krishiv_platform_catalog::table_loads::runner::LoadSeat;
use krishiv_platform_computes::statement_api::{
    LoadPlace, StatementApi, load_page, load_place_by_id,
};
use krishiv_platform_jobs::ingest_loads::FileVersion;
use krishiv_platform_jobs::ingest_task::{
    FILE_CHANGED, Order, Seen, SeenTable, StreamWork, VolumeLoads,
};
use krishiv_platform_jobs::loops::RunnerFuture;
use krishiv_platform_loads::definition::{Encoding, FileFormat as StreamFormat, Stream};
use krishiv_platform_loads::load::SourceKey;
use krishiv_platform_loads::next::{Snapshot, Table};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, RunId};
use uuid::Uuid;

use crate::job_volumes::JobVolumes;
use crate::table_loads::Seat;

/// The [`VolumeLoads`] of an install whose engines read the volumes' files.
#[derive(Debug, Clone)]
pub(crate) struct JobIngest {
    /// The catalog and the files.
    pub ingest: Ingest,
    /// The statements of the computes.
    pub statements: StatementApi,
    /// Which volumes a principal may read.
    pub volumes: JobVolumes,
}

impl JobIngest {
    async fn volume(&self, work: &StreamWork) -> Result<Uuid, ApiError> {
        let path = format!("/Volumes/{}", work.volume.replace('.', "/"));
        let found = self
            .volumes
            .resolve(&caller(work), work.holder.workspace_id, &path)
            .await?;
        found.map(|volume| volume.volume_id).ok_or_else(|| {
            ApiError::new(
                ErrorCode::NotFound,
                format!(
                    "There is no volume `{}`, or the principal the job runs as may not read it.",
                    work.volume
                ),
            )
        })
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

    /// The names and types of the columns of a file's `copy`.
    async fn columns(
        &self,
        work: &StreamWork,
        copy: &str,
        format: &FileFormat,
    ) -> Result<Vec<(String, String)>, ApiError> {
        let place = self.seat(work).await?;
        let owner = place.owner.clone();
        let id = Uuid::now_v7();
        ingest::preview(self.boxed(place), id, copy, format).await?;
        let page = load_page(&self.statements, &owner, id, None)
            .await
            .map_err(|HttpError(e)| e)?;
        Ok(page
            .columns
            .into_iter()
            .map(|column| (column.name, column.type_name))
            .collect())
    }

    async fn make_table(&self, work: &StreamWork, file: &FileVersion) -> Result<(), ApiError> {
        let (who, format) = (who(work), format(&work.stream)?);
        let source = File {
            volume: self.volume(work).await?,
            path: work.stream.path.as_deref().unwrap_or_default(),
            version: &file.version,
            format: &format,
        };
        let id = Uuid::now_v7();
        let columns = match self.ingest.bring(&who, id, &source).await {
            Ok(copy) => self.columns(work, &copy, &format).await,
            Err(e) => Err(e),
        };
        self.remove(&who, id).await;
        let place = place(work)?;
        self.ingest.create(&who, &place, fresh(&columns?)?).await
    }

    async fn load(&self, work: &StreamWork, order: &Order) -> Result<Option<u64>, ApiError> {
        let (who, format) = (who(work), format(&work.stream)?);
        // The load has its number for that table; another of the same name starts over.
        let Some(target) = self.target(work).await?.filter(|t| t.id == order.table) else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The table changed while the file was loaded.",
            )
            .with_class(FILE_CHANGED, None));
        };
        let source = File {
            volume: self.volume(work).await?,
            path: work.stream.path.as_deref().unwrap_or_default(),
            version: &order.file.version,
            format: &format,
        };
        let ended = match self.ingest.bring(&who, order.query_id, &source).await {
            Ok(copy) => self.write(work, order, &target, &copy, &format).await,
            Err(e) => Err(e),
        };
        self.remove(&who, order.query_id).await;
        ended
    }

    async fn write(
        &self,
        work: &StreamWork,
        order: &Order,
        target: &Target,
        copy: &str,
        format: &FileFormat,
    ) -> Result<Option<u64>, ApiError> {
        let columns = onto(target, &self.columns(work, copy, format).await?)?;
        let seat = self.boxed(self.seat(work).await?);
        let write = Write {
            id: order.query_id,
            copy,
            format,
            target,
            columns: &columns,
            key: &order.key,
            replace: order.replace,
        };
        self.ingest.write(&who(work), seat, &write).await
    }

    async fn remove(&self, who: &Who, id: Uuid) {
        if let Err(cause) = self.ingest.remove(who, id).await {
            // The hourly sweep removes it.
            tracing::warn!(cause = %cause, "an ingest's copy of a file was left");
        }
    }
}

impl VolumeLoads for JobIngest {
    fn look<'a>(&'a self, work: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>> {
        Box::pin(async move {
            let volume = self.volume(work).await?;
            let path = work.stream.path.clone().unwrap_or_default();
            let head = self.ingest.head(&who(work), volume, &path).await?;
            let Some(head) = head else {
                return Err(ApiError::new(
                    ErrorCode::NotFound,
                    format!("There is no file `{path}` in the volume `{}`.", work.volume),
                ));
            };
            let table = self.target(work).await?.map(seen);
            Ok(Seen {
                source: SourceKey {
                    connection: volume,
                    remote: path,
                },
                file: FileVersion {
                    id: head.file,
                    version: head.version,
                },
                table,
            })
        })
    }

    fn make<'a>(
        &'a self,
        work: &'a StreamWork,
        file: &'a FileVersion,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        let (loads, work, file) = (self.clone(), work.clone(), file.clone());
        to_the_end(async move { loads.make_table(&work, &file).await })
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
            "This install runs no ingest tasks: its computes do not read the volumes' files.",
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
        _: &'a FileVersion,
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
    use serde_json::{Value, json};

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
            volume: "main.raw.drop".to_owned(),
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
