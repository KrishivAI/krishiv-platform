// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Lineage, as the modules that move data see it (LI-1a): what a run read and what it wrote.
//!
//! The ingest, pipeline and refresh modules hand a [`LineageRecord`] to a [`LineageSink`] in the transaction that
//! commits their work, so that the record exists if and only if the work does. Module crates do not depend on each
//! other: the records module implements the sink, the pipelines module says which pipelines are copies
//! ([`PipelineCopies`]), and `platformd` hands both over.

use std::{fmt, future::Future, pin::Pin};

use jiff::Timestamp;
use krishiv_platform_types::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

/// What a node is. The name of an object is no part of it: a rename keeps the node, a drop and a new object of the
/// same name make another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineageObject {
    /// A table or a view of the catalog.
    Table {
        /// Its object id.
        object_id: Uuid,
    },
    /// Files of a volume.
    Volume {
        /// The volume's object id.
        object_id: Uuid,
        /// The folder in it, without the volume's own path; empty for the whole volume.
        path_prefix: String,
    },
    /// Something in another system, behind a connection.
    Outside {
        /// The connection.
        connection_id: Uuid,
        /// What the other system calls it (`public.orders`), never its address or a credential.
        remote_name: String,
    },
    /// Files read by path.
    Path {
        /// The address. A user name, password or query string in it is cut off before it is stored.
        redacted_url: String,
    },
}

/// One end of a lineage edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageNode {
    /// What it is.
    pub object: LineageObject,
    /// The branch that was read or written; `None` for the main one. A branch is a node of its own.
    pub branch_id: Option<Uuid>,
    /// What it was called at that time, for display only.
    pub name_at_time: Option<String>,
}

/// The run that did the work, which is also the kind of the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineageRun {
    /// A pipeline's update.
    Pipeline {
        /// The update.
        update_id: Uuid,
    },
    /// An ingest run.
    Ingest {
        /// The run.
        run_id: Uuid,
    },
    /// A refresh of a dataset.
    Refresh {
        /// The dataset.
        dataset_id: Uuid,
        /// The engine's id of the refresh.
        refresh_id: String,
    },
    /// A sync out to another system.
    Sync {
        /// The run.
        run_id: Uuid,
    },
}

/// The kind of the principal that ran it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineagePrincipalKind {
    /// A person.
    Person,
    /// A service principal.
    Service,
    /// An agent.
    Agent,
}

/// What one commit of one stream read and wrote. Every source is taken to feed every target.
///
/// A record with no source or no target has no pair, so nothing is stored for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageRecord {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The run.
    pub run: LineageRun,
    /// The flow or stream in the run.
    pub stream: String,
    /// When the work was committed: the caller's stored time, not the clock, because a record that is sent again must
    /// say the same time.
    pub at: Timestamp,
    /// The principal it ran as.
    pub principal_id: String,
    /// The kind of that principal.
    pub principal_kind: LineagePrincipalKind,
    /// The job, when a job ran it.
    pub job_id: Option<Uuid>,
    /// The job's run.
    pub job_run_id: Option<Uuid>,
    /// The pipeline, when it was one.
    pub pipeline_id: Option<Uuid>,
    /// What it read.
    pub sources: Vec<LineageNode>,
    /// What it wrote.
    pub targets: Vec<LineageNode>,
}

/// Why a record was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineageLeftOut {
    /// The table has no partition for its day any more. Neither events nor edges are written: the event's key is what
    /// makes a record sent again count once, so an edge without its event could count twice.
    TooOld,
    /// Its day is too far ahead of the database's clock.
    ClockAhead,
}

/// What became of a record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineageRecorded {
    /// The events stored now; 0 for a record that was stored before.
    pub events: u64,
    /// Set when the record was left out. The caller logs it and goes on: lineage does not fail the work.
    pub left_out: Option<LineageLeftOut>,
}

/// The answer of [`LineageSink::record`].
pub type RecordedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<LineageRecorded, ApiError>> + Send + 'a>>;

/// Where lineage records go.
pub trait LineageSink: Send + Sync + 'static {
    /// Stores the record's events and folds them into the edges, in the caller's transaction, which must be one of
    /// the record's workspace. The same record sent again, in any order of its nodes and from any replica, changes
    /// nothing.
    ///
    /// Within one record the rows are taken in one fixed order, so two transactions with one record each do not
    /// deadlock. A transaction with several records can, and is then to be tried again like any other.
    ///
    /// # Errors
    ///
    /// The database's, as an [`ApiError`]. The transaction is then of no further use.
    fn record<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        record: &'a LineageRecord,
    ) -> RecordedFuture<'a>;
}

impl fmt::Debug for dyn LineageSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LineageSink")
    }
}

/// The answer of [`PipelineCopies::is_copy`].
pub type IsCopyFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>>;

/// Says whether a pipeline is a copy of another one. The sink asks, so that no caller has to say it, or can forget to.
pub trait PipelineCopies: Send + Sync + 'static {
    /// Whether the pipeline is a copy, read in the caller's transaction.
    ///
    /// # Errors
    ///
    /// The database's, as an [`ApiError`].
    fn is_copy<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        workspace: Uuid,
        pipeline: Uuid,
    ) -> IsCopyFuture<'a>;
}

impl fmt::Debug for dyn PipelineCopies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PipelineCopies")
    }
}

/// [`PipelineCopies`] of an install whose pipelines cannot be copied.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCopies;

impl PipelineCopies for NoCopies {
    fn is_copy<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        _workspace: Uuid,
        _pipeline: Uuid,
    ) -> IsCopyFuture<'a> {
        Box::pin(std::future::ready(Ok(false)))
    }
}
