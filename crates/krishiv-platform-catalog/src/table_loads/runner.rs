// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a load needs from outside the catalog: a compute that runs it ([`LoadRunner`]) and the volumes' files on this
//! machine ([`SourceFiles`]). `platformd` gives both, so this crate knows neither the engine nor the store's kind.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_ext::storage::folder::scratch::ScratchFolders;
use krishiv_platform_ext::storage::{StorageBackend, StorageError};
use krishiv_platform_store::Store;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use super::request::{Column, FileFormat};
use crate::volumes::load_copy::{self, LoadAt, LoadCopyError, LoadSource};

/// The future a runner or the files answer with.
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The computes, as a load sees them.
pub trait LoadRunner: Send + Sync + 'static {
    /// Whether `caller` may run on the compute named `compute`, and its seat there. A `403` is recorded here,
    /// as a statement's is; a `404` that hides a compute is recorded by the access layer, as on every route.
    ///
    /// The answer is the refusal otherwise: `404`, or `403` with its chain.
    fn admit<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute: &'a str,
    ) -> Answer<'a, Result<Box<dyn LoadSeat>, HttpError>>;

    /// Whether the load `operation_id` ever got its statement: without one, nothing was sent to an engine.
    fn was_submitted(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        operation_id: Uuid,
    ) -> Answer<'_, Result<bool, ApiError>>;
}

/// A caller's place on a compute.
pub trait LoadSeat: Send + 'static {
    /// Whether the caller's statements there may write.
    fn may_write(&self) -> bool;

    /// Runs `load` to its end, as the caller. It must be awaited to the end.
    fn run(self: Box<Self>, load: EngineLoad) -> Answer<'static, EngineEnd>;
}

/// What an engine is asked to do.
#[derive(Debug, Clone)]
pub struct EngineLoad {
    /// The load's operation, or an id made for the load when it has none; its statement has the same id, and so has
    /// an append's idempotency key.
    pub operation_id: Uuid,
    /// What is read.
    pub source: EngineSource,
    /// What is made of it.
    pub step: EngineStep,
    /// The SHA-256 of the request.
    pub request_hash: [u8; 32],
    /// How long the compute may take to start.
    pub start_time: Duration,
    /// How long the load may run.
    pub time: Duration,
}

/// What an engine reads for a load.
#[derive(Debug, Clone)]
pub enum EngineSource {
    /// A file.
    File {
        /// Its path on this machine.
        path: String,
        /// How it is read.
        format: FileFormat,
    },
    /// A table of a catalog, which the engine opens as the caller.
    Table {
        /// The catalog, the schema and the table.
        names: [String; 3],
        /// The rows to read; `None` for all.
        rows: Option<Between>,
    },
}

/// The rows whose `column` is above `from` and at most `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Between {
    /// The column.
    pub column: String,
    /// The value the rows are above; `None` from the lowest one.
    pub from: Option<Bound>,
    /// The highest value the rows have.
    pub to: Bound,
}

/// A value of the column that orders a table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// A whole number.
    Number(i128),
    /// A moment, in microseconds since 1970 in UTC.
    Time(i64),
    /// A date and time of day without a zone, in microseconds since 1970 on the same clock.
    LocalTime(i64),
}

/// The step of a load that an engine takes.
#[derive(Debug, Clone)]
pub enum EngineStep {
    /// Reads the first rows.
    Preview {
        /// How many.
        rows: u16,
    },
    /// Reads the highest value of a column of the source, which must be a table: one row with one value.
    Highest {
        /// The column.
        column: String,
        /// The value is wanted as microseconds since 1970: for a column of moments.
        micros: bool,
    },
    /// Appends the source to a table in one commit.
    Append {
        /// The catalog, the schema and the table.
        table: [String; 3],
        /// The columns.
        columns: Vec<Column>,
    },
    /// Writes the source to a table in one commit, under a key of the caller's own.
    Write {
        /// The catalog, the schema and the table.
        table: [String; 3],
        /// The columns.
        columns: Vec<Column>,
        /// The idempotency key: a table takes it once.
        key: String,
        /// The source's rows take the place of all rows of the table.
        replace: bool,
    },
}

/// How an engine ended a load.
#[derive(Debug)]
pub enum EngineEnd {
    /// It finished.
    Succeeded {
        /// The rows, when the engine said.
        rows: Option<u64>,
    },
    /// It was never sent: nothing was read or written.
    NotRun(ApiError),
    /// The engine says it failed.
    Failed {
        /// The engine's error class.
        class: Option<String>,
        /// Its message.
        message: String,
    },
    /// No answer says how it ended.
    Unknown {
        /// It does not run any more.
        over: bool,
        /// What was seen last.
        cause: Cause,
    },
}

/// The volumes' files, brought to where an engine on this machine can read them.
pub trait SourceFiles: Send + Sync + 'static {
    /// Copies the source version to the load's own folder and answers the copy's path. The caller has checked
    /// `READ VOLUME`.
    fn bring<'a>(
        &'a self,
        store: &'a Store,
        at: LoadAt,
        source: LoadSource<'a>,
    ) -> Answer<'a, Result<String, LoadCopyError>>;

    /// Removes the load's folder.
    fn remove(&self, at: LoadAt) -> Answer<'_, Result<(), StorageError>>;
}

/// The [`SourceFiles`] of a volume store and a folder of this machine.
#[derive(Debug)]
pub struct LocalFiles<B> {
    backend: Arc<B>,
    scratch: ScratchFolders,
}

impl<B> LocalFiles<B> {
    /// The files of `backend`, copied to `scratch`.
    #[must_use]
    pub const fn new(backend: Arc<B>, scratch: ScratchFolders) -> Self {
        Self { backend, scratch }
    }
}

impl<B: StorageBackend + 'static> SourceFiles for LocalFiles<B> {
    fn bring<'a>(
        &'a self,
        store: &'a Store,
        at: LoadAt,
        source: LoadSource<'a>,
    ) -> Answer<'a, Result<String, LoadCopyError>> {
        Box::pin(async move {
            let file = at.file().map_err(LoadCopyError::Storage)?;
            let pinned = load_copy::pin(store, &*self.backend, &at, &source).await?;
            load_copy::bring_over(&*self.backend, &self.scratch, &at, &pinned).await?;
            Ok(self.scratch.path_of(&file).to_string_lossy().into_owned())
        })
    }

    fn remove(&self, at: LoadAt) -> Answer<'_, Result<(), StorageError>> {
        Box::pin(async move { load_copy::remove(&self.scratch, &at).await })
    }
}
