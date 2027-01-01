// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The work of an accepted load: the copy of the file, the empty table of a `create`, the engine's run, and the
//! judgement of its end. The engine's answer is not the proof of an append; the load's key in the table's history is.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::operation::{self, Outcome, ResourceRef, Scope};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, TableId};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::iceberg::cap::Cap;
use crate::iceberg::routes::{IcebergState, Notice};
use crate::table_loads::recover;
use crate::table_loads::request::{Destination, Load, Work};
use crate::table_loads::runner::{
    EngineEnd, EngineLoad, EngineSource, EngineStep, LoadSeat, SourceFiles,
};
use crate::table_loads::table::{self, Dropped, Look, Made, api_error, internal};
use crate::volumes::load_copy::{LoadAt, LoadCopyError, LoadSource};

/// The most rows of a preview.
pub(super) const PREVIEW_ROWS: u16 = 1_000;

/// How long the engine may take to begin: a stopped compute starts first.
pub(super) const START_TIME: Duration = Duration::from_secs(4 * 60);

/// How long a preview may run once begun.
pub(super) const PREVIEW_TIME: Duration = Duration::from_secs(10 * 60);

/// How long a write may run once begun.
pub(super) const WRITE_TIME: Duration = Duration::from_secs(60 * 60);

/// The waits before each try of a change that must not be lost to one failed query, in milliseconds.
const TRIES: [u64; 3] = [0, 250, 2_000];

/// A load whose rows may or may not be in the table.
pub(super) const UNKNOWN_CLASS: &str = "KRISHIV_LOAD_OUTCOME_UNKNOWN";

/// A load that a stop of the platform ended.
pub(super) const STOPPED_CLASS: &str = "KRISHIV_LOAD_INTERRUPTED";

/// A load that failed in the engine without a class of its own.
pub(super) const FAILED_CLASS: &str = "KRISHIV_LOAD_FAILED";

/// An accepted load.
pub(super) struct Job {
    pub(super) caller: Caller,
    pub(super) cap: Cap,
    pub(super) workspace_id: Uuid,
    pub(super) operation_id: Uuid,
    pub(super) load: Load,
    pub(super) request_hash: [u8; 32],
    pub(super) support_id: String,
}

/// What a load that succeeded did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Done {
    /// The table it wrote; `None` for a preview.
    pub(super) table: Option<Uuid>,
    /// The rows it wrote, when the engine said.
    pub(super) rows: Option<u64>,
}

/// What runs loads.
#[derive(Clone)]
pub(super) struct Loads {
    pub(super) state: IcebergState,
    pub(super) files: Arc<dyn SourceFiles>,
    pub(super) finished: Arc<watch::Sender<u64>>,
}

impl Loads {
    /// Runs `job` to its end and writes that end. A panic in the work is an end like any other: what it left is
    /// looked at as after a stop of the process.
    pub(super) async fn run(self, job: Job, seat: Box<dyn LoadSeat>) {
        let job = Arc::new(job);
        let (work, its) = (self.clone(), Arc::clone(&job));
        let ended = match tokio::spawn(async move { work.steps(&its, seat).await }).await {
            Ok(ended) => ended,
            Err(_) => {
                self.notice(
                    &job,
                    "table_load_panicked",
                    None,
                    Cause::new("the load's run panicked"),
                );
                let of = (job.caller.org_id, job.workspace_id);
                // Whether the engine has the load is not known here, so it is taken to have it.
                recover::judge(&self.state, of, job.operation_id, true, &job.support_id).await
            }
        };
        if let Err(error) = &ended {
            let cause = Cause::new("").plain(error.message());
            let cause = match error.cause() {
                Some(why) => cause.words(": ").cause(why),
                None => cause,
            };
            self.notice(&job, "table_load_failed", Some(FAILED_CLASS), cause);
        }
        let of = (job.caller.org_id, job.workspace_id);
        if let Err(e) = end(&self.state, of, job.operation_id, ended, &job.support_id).await {
            let cause = Cause::new("its end was not written: ").plain(e.message());
            self.notice(&job, "table_load_not_ended", None, cause);
        }
        self.finished.send_modify(|n| *n += 1);
    }

    fn notice(&self, job: &Job, event: &'static str, class: Option<&'static str>, cause: Cause) {
        (self.state.notices)(&Notice {
            event,
            workspace_id: Some(job.workspace_id),
            trace_id: Some(job.support_id.clone()),
            class,
            cause: Cause::new("operation ")
                .plain(&OperationId::from_uuid(job.operation_id).to_string())
                .words(": ")
                .cause(&cause),
        });
    }

    async fn steps(&self, job: &Job, seat: Box<dyn LoadSeat>) -> Result<Done, ApiError> {
        self.begin(job).await?;
        let at = LoadAt {
            org_id: job.caller.org_id,
            workspace_id: job.workspace_id,
            operation_id: job.operation_id,
        };
        let source = LoadSource {
            volume_id: job.load.volume,
            path: &job.load.path,
            version: &job.load.version,
        };
        let ended = match self.files.bring(&self.state.store, at, source).await {
            Ok(file) => self.load(job, seat, file).await,
            Err(e) => Err(copy_error(e)),
        };
        if let Err(e) = self.files.remove(at).await {
            // The hourly sweep removes it.
            let cause = Cause::new("its copy of the file was not removed: ").plain(&e.to_string());
            self.notice(job, "table_load_copy_left", None, cause);
        }
        ended
    }

    async fn begin(&self, job: &Job) -> Result<(), ApiError> {
        let scope = Scope::Workspace(job.workspace_id);
        let id = OperationId::from_uuid(job.operation_id);
        let mut tx = self
            .state
            .store
            .workspace(job.caller.org_id, job.workspace_id)
            .await
            .map_err(|e| api_error(e.into()))?;
        operation::start(&mut tx, scope, id).await?;
        operation::report(&mut tx, scope, id, Some(&json!({"step": "copy"}))).await?;
        tx.commit().await.map_err(|e| api_error(e.into()))
    }

    async fn load(
        &self,
        job: &Job,
        seat: Box<dyn LoadSeat>,
        file: String,
    ) -> Result<Done, ApiError> {
        let engine = |step, time| EngineLoad {
            operation_id: job.operation_id,
            source: EngineSource::File {
                path: file,
                format: job.load.format,
            },
            step,
            request_hash: job.request_hash,
            start_time: START_TIME,
            time,
        };
        match &job.load.work {
            Work::Preview => {
                let step = EngineStep::Preview { rows: PREVIEW_ROWS };
                match seat.run(engine(step, PREVIEW_TIME)).await {
                    // A preview's count is of the rows it shows, not of rows loaded.
                    EngineEnd::Succeeded { .. } => Ok(Done::default()),
                    end => Err(engine_error(end)),
                }
            }
            Work::Create(to) => {
                let ids = (job.workspace_id, Some(job.operation_id));
                let made =
                    table::create(&self.state, job.caller, &job.cap, ids, to, &job.support_id)
                        .await?;
                let step = EngineStep::Append {
                    table: made.table.names.clone(),
                    columns: to.columns.clone(),
                };
                let end = seat.run(engine(step, WRITE_TIME)).await;
                self.after_create(job, &made, end).await
            }
            Work::Append(to) => {
                let (table, after) = self.before_append(job, to).await?;
                let step = EngineStep::Append {
                    table: table.names.clone(),
                    columns: to.columns.clone(),
                };
                let end = seat.run(engine(step, WRITE_TIME)).await;
                self.after_append(job, table.id, after, end).await
            }
        }
    }

    /// The append's second check of the caller, and where the table's history stands before it.
    async fn before_append(
        &self,
        job: &Job,
        to: &Destination,
    ) -> Result<(table::Loaded, Option<i64>), ApiError> {
        let of = (job.caller.org_id, job.workspace_id);
        let (state, cap, support_id) = (&self.state, &job.cap, &job.support_id);
        let table = table::may_append(state, job.caller, cap, job.workspace_id, to, support_id)
            .await
            .map_err(api_error)?;
        let after = table::last_sequence(state, of, table.id)
            .await
            .map_err(api_error)?;
        let progress = json!({"step": "append", "table": table.wire_id(), "after_sequence": after});
        let mut tx = state
            .store
            .workspace(of.0, of.1)
            .await
            .map_err(|e| api_error(e.into()))?;
        let id = OperationId::from_uuid(job.operation_id);
        operation::report(&mut tx, Scope::Workspace(of.1), id, Some(&progress)).await?;
        tx.commit().await.map_err(|e| api_error(e.into()))?;
        Ok((table, after))
    }

    async fn after_create(&self, job: &Job, made: &Made, end: EngineEnd) -> Result<Done, ApiError> {
        let table = made.table.id;
        if let EngineEnd::Succeeded { rows } = end {
            return self.confirmed(job, table, Some(0), rows).await;
        }
        if matches!(end, EngineEnd::Unknown { over: false, .. }) {
            // The engine may still be at it, and it names the table: a table of the same name made after a drop
            // here would get the rows.
            return self.by_key(job, table, Some(0), end).await;
        }
        let of = (job.caller.org_id, job.workspace_id);
        match drop_made(&self.state, of, made, &job.support_id).await {
            Some(Dropped::Yes) => Err(engine_error(end)),
            Some(Dropped::Gone) => Err(match end {
                EngineEnd::Unknown { cause, .. } => unknown(cause),
                end => engine_error(end),
            }),
            Some(Dropped::Changed) | None => {
                let kept = "The table was created and has no rows from this file. ";
                self.by_key(job, table, Some(0), end).await.map_err(|e| {
                    if is_unknown(&e) {
                        e
                    } else {
                        prefixed(kept, &e)
                    }
                })
            }
        }
    }

    async fn after_append(
        &self,
        job: &Job,
        table: Uuid,
        after: Option<i64>,
        end: EngineEnd,
    ) -> Result<Done, ApiError> {
        match end {
            EngineEnd::Succeeded { rows } => self.confirmed(job, table, after, rows).await,
            EngineEnd::NotRun(error) => Err(error),
            end => self.by_key(job, table, after, end).await,
        }
    }

    /// The end of a load the engine says is done. It names the table, so a table of the same name made after a rename
    /// or a drop may have the rows: a history that surely lacks the load's key is no success. A load of no rows may
    /// commit nothing.
    async fn confirmed(
        &self,
        job: &Job,
        table: Uuid,
        after: Option<i64>,
        rows: Option<u64>,
    ) -> Result<Done, ApiError> {
        let of = (job.caller.org_id, job.workspace_id);
        let key = job.operation_id.to_string();
        if rows != Some(0) && table::look(&self.state, of, table, &key, after).await == Look::Absent
        {
            return Err(unknown(Cause::new(
                "the engine says the load is done, and the table does not have it",
            )));
        }
        Ok(Done {
            table: Some(table),
            rows,
        })
    }

    /// The end of a load the engine did not confirm, by the load's key in the table's history.
    async fn by_key(
        &self,
        job: &Job,
        table: Uuid,
        after: Option<i64>,
        end: EngineEnd,
    ) -> Result<Done, ApiError> {
        let of = (job.caller.org_id, job.workspace_id);
        let key = job.operation_id.to_string();
        let look = table::look(&self.state, of, table, &key, after).await;
        judged(look, end).map(|()| Done {
            table: Some(table),
            rows: None,
        })
    }
}

/// The judgement of [`Loads::by_key`].
pub(super) fn judged(look: Look, end: EngineEnd) -> Result<(), ApiError> {
    match (look, end) {
        (Look::Here, _) | (_, EngineEnd::Succeeded { .. }) => Ok(()),
        // Nothing was sent to the engine, or the engine has let go of the load: no commit can follow.
        (_, end @ EngineEnd::NotRun(_))
        | (
            Look::Absent,
            end @ (EngineEnd::Failed { .. } | EngineEnd::Unknown { over: true, .. }),
        ) => Err(engine_error(end)),
        (_, EngineEnd::Unknown { cause, .. }) => Err(unknown(cause)),
        (Look::Unsure, EngineEnd::Failed { message, .. }) => {
            Err(unknown(Cause::new("the engine: ").plain(&message)))
        }
    }
}

/// [`table::drop_unused`], tried again when the store fails; `None` when it kept failing.
pub(super) async fn drop_made(
    state: &IcebergState,
    of: (Uuid, Uuid),
    made: &Made,
    support_id: &str,
) -> Option<Dropped> {
    for wait in TRIES {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        if let Ok(dropped) = table::drop_unused(state, of, made, support_id).await {
            return Some(dropped);
        }
    }
    None
}

/// Writes the end of a load, tried [`TRIES`] times; the next start ends it when the store still fails.
pub(super) async fn end(
    state: &IcebergState,
    of: (Uuid, Uuid),
    operation_id: Uuid,
    ended: Result<Done, ApiError>,
    support_id: &str,
) -> Result<(), ApiError> {
    let (outcome, progress) = match ended {
        Ok(done) => {
            let table = done.table.map(TableId::from_uuid);
            let progress =
                json!({"step": "done", "rows": done.rows, "table": table.map(|t| t.to_string())});
            (
                Outcome::Succeeded(table.map(ResourceRef::of)),
                Some(progress),
            )
        }
        Err(error) => (Outcome::Failed(failure(error, support_id)), None),
    };
    let mut last = Ok(());
    for wait in TRIES {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        last = end_once(state, of, operation_id, &outcome, progress.as_ref()).await;
        if last.is_ok() {
            break;
        }
    }
    last
}

async fn end_once(
    state: &IcebergState,
    (org_id, workspace_id): (Uuid, Uuid),
    operation_id: Uuid,
    outcome: &Outcome,
    progress: Option<&Value>,
) -> Result<(), ApiError> {
    let scope = Scope::Workspace(workspace_id);
    let id = OperationId::from_uuid(operation_id);
    let mut tx = state
        .store
        .workspace(org_id, workspace_id)
        .await
        .map_err(|e| api_error(e.into()))?;
    if progress.is_some() {
        operation::report(&mut tx, scope, id, progress).await?;
    }
    match operation::finish(&mut tx, scope, id, outcome).await {
        Ok(operation) => record_operation_end(&mut tx, scope, &operation, outcome, None).await?,
        // Already ended: an earlier try whose commit was answered with an error.
        Err(e) if e.code() == ErrorCode::NotReady || e.code() == ErrorCode::NotFound => {}
        Err(e) => return Err(e),
    }
    tx.commit().await.map_err(|e| api_error(e.into()))
}

/// The error object a failed operation shows.
fn failure(error: ApiError, support_id: &str) -> Value {
    let mut shown = json!({
        "code": error.code(),
        "message": error.message(),
        "support_id": support_id,
    });
    if let Some(class) = error.class() {
        shown["class"] = class.into();
    }
    shown
}

pub(super) fn copy_error(error: LoadCopyError) -> ApiError {
    let Some(class) = error.class() else {
        return match error {
            LoadCopyError::Absent => ApiError::new(
                ErrorCode::NotFound,
                "The file is not in the volume at that version.",
            ),
            LoadCopyError::Store(e) => internal(krishiv_platform_api::store_cause(&e)),
            e => internal(Cause::new("the file's copy: ").plain(&e.to_string())),
        };
    };
    let code = match error {
        LoadCopyError::Changed => ErrorCode::Conflict,
        LoadCopyError::NoSpace => ErrorCode::Unavailable,
        _ => ErrorCode::InvalidRequest,
    };
    let words = error.to_string();
    let mut letters = words.chars();
    let first = letters.next().map(char::to_uppercase);
    let message: String = first
        .into_iter()
        .flatten()
        .chain(letters)
        .chain(['.'])
        .collect();
    ApiError::new(code, message).with_class(class, None)
}

/// An engine end that wrote nothing, as an error.
fn engine_error(end: EngineEnd) -> ApiError {
    match end {
        EngineEnd::NotRun(error) => error,
        EngineEnd::Failed { class, message } => ApiError::new(ErrorCode::InvalidRequest, message)
            .with_class(class.unwrap_or_else(|| FAILED_CLASS.to_owned()), None),
        EngineEnd::Unknown { cause, .. } => ApiError::new(
            ErrorCode::Unavailable,
            "The compute did not finish the load. Nothing was written; load the file again.",
        )
        .with_class(FAILED_CLASS, None)
        .with_cause(cause),
        EngineEnd::Succeeded { .. } => internal(Cause::new("a load that succeeded has no error")),
    }
}

/// The end of a load that nobody can tell the outcome of.
pub(super) fn unknown(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "It is not known whether the rows are in the table. Look at the table before you load the file again.",
    )
    .with_class(UNKNOWN_CLASS, None)
    .with_cause(cause)
}

fn is_unknown(error: &ApiError) -> bool {
    error.class() == Some(UNKNOWN_CLASS)
}

fn prefixed(words: &str, error: &ApiError) -> ApiError {
    let new = ApiError::new(error.code(), format!("{words}{}", error.message()));
    match error.class() {
        Some(class) => new.with_class(class.to_owned(), None),
        None => new,
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn ends() -> [(&'static str, EngineEnd); 4] {
        let lost = |over| EngineEnd::Unknown {
            over,
            cause: Cause::new("lost"),
        };
        let failed = EngineEnd::Failed {
            class: Some("CAST_INVALID_INPUT".to_owned()),
            message: "bad".to_owned(),
        };
        let not_run = EngineEnd::NotRun(ApiError::new(ErrorCode::Unavailable, "asleep"));
        [
            ("not run", not_run),
            ("failed", failed),
            ("over", lost(true)),
            ("running", lost(false)),
        ]
    }

    #[test]
    fn only_a_load_that_can_no_longer_commit_is_called_failed() {
        for (look, unknown) in [
            (Look::Absent, &["running"][..]),
            (Look::Unsure, &["failed", "over", "running"][..]),
        ] {
            for (name, end) in ends() {
                let error = judged(look, end).unwrap_err();
                assert_eq!(
                    is_unknown(&error),
                    unknown.contains(&name),
                    "{look:?} {name}"
                );
            }
        }
        for (name, end) in ends() {
            assert!(judged(Look::Here, end).is_ok(), "{name}");
        }
    }

    #[test]
    fn a_failed_load_shows_the_engines_class_and_not_its_cause() {
        let [_, (_, failed), (_, over), _] = ends();
        let shown = failure(engine_error(failed), "sup");
        assert_eq!(
            shown,
            json!({"code": "invalid_request", "class": "CAST_INVALID_INPUT", "message": "bad", "support_id": "sup"})
        );
        assert!(
            !failure(engine_error(over), "sup")
                .to_string()
                .contains("lost")
        );
    }

    #[test]
    fn a_copy_that_failed_says_what_the_person_can_do() {
        let e = copy_error(LoadCopyError::Changed);
        assert_eq!(e.message(), "The file changed; preview it again.");
        assert_eq!(
            (e.code(), e.class()),
            (ErrorCode::Conflict, Some("KRISHIV_FILE_CHANGED"))
        );
        assert_eq!(
            copy_error(LoadCopyError::Absent).code(),
            ErrorCode::NotFound
        );
        assert_eq!(
            copy_error(LoadCopyError::NoSpace).code(),
            ErrorCode::Unavailable
        );
        assert_eq!(
            copy_error(LoadCopyError::TooLarge).code(),
            ErrorCode::InvalidRequest
        );
    }
}
