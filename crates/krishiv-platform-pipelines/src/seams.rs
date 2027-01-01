// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What this module asks of storage, the engine and the catalog. `platformd` implements the traits, so this crate
//! depends on no other module.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, OrgId, WorkspaceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::project::Files;
use crate::storage::StorageUri;

/// The class of files that make no graph.
pub const GRAPH_INVALID: &str = "KRISHIV_PIPELINE_GRAPH_INVALID";

/// The answer of a seam.
pub type SeamFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The storage pipelines keep their state in.
pub trait Storage: Send + Sync + 'static {
    /// The folder of a workspace's own pipelines, or `None` where the installation has no managed storage. A pipeline
    /// made without a `storage` gets the folder of its id in it.
    ///
    /// # Errors
    /// An internal error when the configured root is not a folder this crate can read.
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError>;

    /// Whether `caller` may keep a pipeline at `folder`, which they named themselves: it lies in an external location
    /// on which they hold `WRITE FILES`, and shares nothing with managed storage.
    fn may_keep<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool>;
}

/// The pipeline a seam is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// Its id.
    pub pipeline_id: Uuid,
    /// Its name now.
    pub name: String,
    /// The folder of its state: its identity in the engine.
    pub storage: String,
    /// Whose rights it reads and writes with.
    pub owner: Uuid,
}

/// The engine's deployment record of a pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployed {
    /// What the engine calls the pipeline.
    pub engine_pipeline_id: Uuid,
    /// Its live version. It only grows.
    pub version: u64,
    /// The fingerprint of its graph.
    pub fingerprint: String,
    /// The deploy that made this version, where the engine keeps it.
    pub deploy_id: Option<Uuid>,
}

/// What a dataset is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DatasetKind {
    /// Computed anew, or kept up to date, from its whole query.
    MaterializedView,
    /// Appended to by its flows.
    StreamingTable,
    /// Written to a place outside the catalog.
    Sink,
    /// Seen only inside the pipeline; nothing is stored.
    TemporaryView,
}

/// How a dataset differs from the engine's live version, as the engine's dry run says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DatasetClass {
    /// Not at all.
    Unchanged,
    /// Only in options that keep its data.
    OptionsChanged,
    /// The files its table is written in.
    FormatChanged,
    /// It is new.
    Added,
    /// The new definition no longer has it.
    Removed,
    /// Its query.
    DefinitionChanged,
    /// Its key.
    KeyChanged,
}

impl DatasetClass {
    /// Whether someone must say what happens to the data it has.
    #[must_use]
    pub fn needs_decision(self) -> bool {
        matches!(
            self,
            Self::FormatChanged | Self::DefinitionChanged | Self::KeyChanged
        )
    }
}

/// What happens to the data of a changed dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// The data stays, and the new definition applies to what comes.
    Keep,
    /// The data is computed again from the start.
    FullRefresh,
}

/// A column of a dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetColumn {
    /// Its name.
    pub name: String,
    /// Its Iceberg type.
    pub data_type: Value,
    /// Its comment.
    pub doc: Option<String>,
}

/// One dataset of a dry run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// Its name in the graph.
    pub name: String,
    /// What it is.
    pub kind: DatasetKind,
    /// How it differs from the live version.
    pub class: DatasetClass,
    /// Whether its stateful operators are those of the live version, so that its state can be used on.
    pub operators_match: bool,
    /// Why the engine would compute it anew.
    pub reasons: Vec<String>,
    /// What the engine warns about.
    pub lints: Vec<String>,
    /// Its columns.
    pub columns: Vec<DatasetColumn>,
    /// The names its flows read, as the graph has them.
    pub reads: Vec<String>,
    /// Whether it runs code of the user: Python, or `foreachBatch`.
    pub user_code: bool,
    /// The actions of its data checks.
    pub check_actions: Vec<String>,
    /// Its data checks, read from the files under `checks/`; the engine does not report them.
    #[serde(default)]
    pub checks: Vec<crate::Check>,
    /// Whether a flow of it is `AUTO CDC`.
    pub auto_cdc: bool,
    /// The connections it reads or writes through.
    pub connections: Vec<String>,
}

impl Member {
    /// Whether it has a table in the catalog.
    #[must_use]
    pub fn has_table(&self) -> bool {
        matches!(
            self.kind,
            DatasetKind::MaterializedView | DatasetKind::StreamingTable
        ) && self.class != DatasetClass::Removed
    }
}

/// A problem that keeps the files of a pipeline from making a graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphProblem {
    /// What is wrong, one English sentence.
    pub message: String,
    /// The Krishiv or Spark error class, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// The path of the file it is in, as the version has it; absent where the engine does not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The line in the file, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The column in the line, in characters from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// The dataset it concerns, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
}

/// The refusal of files that make no graph: `422` with `details.problems`. [`Engine::dry_run`] answers it.
#[must_use]
pub fn graph_refused(problems: &[GraphProblem]) -> ApiError {
    let message = match problems {
        [only] => only.message.clone(),
        _ => format!("The pipeline's files have {} problems.", problems.len()),
    };
    let mut facts = serde_json::Map::new();
    facts.insert("problems".to_owned(), serde_json::json!(problems));
    ApiError::unprocessable(message)
        .with_class(GRAPH_INVALID, None)
        .with_facts(facts)
}

/// The answer of a dry run. The engine has registered the graph, and a deploy of `graph` takes exactly that one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRun {
    /// The registered graph.
    pub graph: String,
    /// Its fingerprint.
    pub fingerprint: String,
    /// The live version it was compared with.
    pub compared_with: Option<u64>,
    /// Its datasets.
    pub members: Vec<Member>,
}

/// A deploy to ask the engine for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployAsk {
    /// What names this deploy in the engine's record.
    pub deploy_id: Uuid,
    /// The live version it must follow.
    pub parent: Option<u64>,
    /// The registered graph.
    pub graph: String,
    /// Its fingerprint.
    pub fingerprint: String,
    /// What happens to the data of each changed dataset.
    pub decisions: BTreeMap<String, Decision>,
}

/// The engine that runs the pipelines.
pub trait Engine: Send + Sync + 'static {
    /// The live version of `subject`, or `None` where the engine has no record of it.
    ///
    /// An engine that cannot be asked is an error, never `None`: no record is a statement about the pipeline.
    fn live<'a>(&'a self, subject: &'a Subject) -> SeamFuture<'a, Option<Deployed>>;

    /// Registers the graph of `files` as `caller`, whose rights its Python code runs with, and compares it with the
    /// live version. It changes nothing that runs. Files that make no graph are refused with [`graph_refused`].
    fn dry_run<'a>(
        &'a self,
        caller: &'a Caller,
        subject: &'a Subject,
        files: &'a Files,
    ) -> SeamFuture<'a, DryRun>;

    /// Deploys a registered graph. It starts no run.
    fn deploy<'a>(&'a self, subject: &'a Subject, ask: &'a DeployAsk) -> SeamFuture<'a, Deployed>;
}

/// A source that a dataset's data comes from, through every level of views and datasets.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Source {
    /// The dataset.
    pub dataset: String,
    /// The table's row in the catalog; absent for a source outside it.
    pub table_id: Option<Uuid>,
    /// Its full name, or what a source outside the catalog is called.
    pub name: String,
    /// Its canonical address.
    pub path: Option<String>,
    /// The version of the policies that were read with it.
    pub policy_version: i64,
    /// The connection it is read through, for a source of another system.
    #[serde(default)]
    pub connection_id: Option<Uuid>,
}

/// What the catalog knows about the sources of pipelines.
pub trait Sources: Send + Sync + 'static {
    /// Every source of every dataset of `run`.
    ///
    /// Refused unless `caller` may read each source, make or change each target and use each connection. A source with
    /// a filter or a mask is refused, and so is one whose answer is not known.
    fn resolve<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>>;

    /// Takes the organization's lock on table locations (shared) and then the catalog rows of `sources` in the order of
    /// their ids, and checks again that none has a filter or a mask and that no path touches a registered table. The
    /// locks last until `tx` ends.
    ///
    /// The lock is `pg_advisory_xact_lock_shared(hashtextextended('table_locations:' || org, 0))`. The access crate
    /// takes the same key exclusive (`policy::dependents::LOCATIONS`) before a filter or a mask reaches a table, and
    /// looks for the datasets that read it.
    fn hold<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        sources: &'a [Source],
    ) -> SeamFuture<'a, ()>;

    /// Every source of `run` as [`Self::resolve`], for a run that starts: the rights asked about are those of the
    /// pipeline's owner, because the run reads with them.
    fn resolve_for_run<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>>;

    /// The views that `run` reads through, as they are now. They stay as they are until `tx` ends, so that a change
    /// of one either comes first and is seen here, or finds the run and marks it
    /// ([`crate::Pipelines::mark_stale`]).
    fn used_names<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<UsedName>>;
}

/// A view that a run read through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsedName {
    /// Its name when the run started.
    pub name: String,
    /// Its id.
    pub view_id: Uuid,
    /// The version of it that the run read.
    pub view_version: i64,
}

/// What someone may do with a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableRights {
    /// The table.
    pub table_id: Uuid,
    /// They may see that it exists.
    pub browse: bool,
    /// They may read its rows.
    pub select: bool,
    /// They own it or may manage it.
    pub manage: bool,
}

/// The tables of the catalog that datasets fill.
pub trait Tables: Send + Sync + 'static {
    /// What `caller` may do with the table called `full_name` (`catalog.schema.table`). Nothing when there is no such
    /// table, or when they may not see it: an answer must not tell the two apart.
    fn rights<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        full_name: &'a str,
    ) -> SeamFuture<'a, Option<TableRights>>;

    /// The datasets among `names` whose table name is taken by a table that is not this pipeline's.
    fn taken<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        subject: &'a Subject,
        engine_pipeline_id: Option<Uuid>,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>>;

    /// The datasets among `names` whose table `caller` may see. One without a table is not among them.
    fn visible<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>>;

    /// How many rows the table called `full_name` has. `None` when that is not known without reading it, when the name
    /// is by now that of another table than `table_id`, and when `caller` may not read all of it: no right to, or a row
    /// filter or a column mask that applies to them.
    fn rows<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        full_name: &'a str,
        table_id: Uuid,
    ) -> SeamFuture<'a, Option<u64>>;

    /// Makes the empty table of `member`, owned by the pipeline's owner and tagged with `engine_pipeline_id`, and
    /// answers its id. A table that already has the tags is left as it is.
    ///
    /// # Errors
    /// A `Conflict` when another's table has the name.
    fn make<'a>(
        &'a self,
        subject: &'a Subject,
        engine_pipeline_id: Uuid,
        member: &'a Member,
    ) -> SeamFuture<'a, Uuid>;
}

/// The schemas a copy writes to. Each has the copy's id in `schemas.copy_of`, and only those are ever touched: a schema
/// that merely has the name of one is somebody's own.
pub trait CopySchemas: Send + Sync + 'static {
    /// Drops the schemas of `copy` with everything in them, as `by`, at the time of the transaction, and answers their
    /// names.
    fn drop<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        copy: Uuid,
        by: Uuid,
    ) -> SeamFuture<'a, Vec<String>>;

    /// Brings back the schemas of `copy` that were dropped with it at `deleted_us`, in microseconds, and answers their
    /// names. One already past its time in the trash stays gone.
    ///
    /// # Errors
    /// A `Conflict` when another schema has the name by now, `NotReady` when its catalog is in the trash.
    fn restore<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        copy: Uuid,
        deleted_us: i64,
    ) -> SeamFuture<'a, Vec<String>>;
}

/// The definition of a registered graph.
#[derive(Clone, PartialEq, Eq)]
pub struct RegisteredGraph {
    /// Its `PipelineCommand` messages, in order. They hold the author's code and literals: `Debug` leaves them out.
    pub commands: Vec<Vec<u8>>,
    /// The catalog that its names mean where they give none.
    pub catalog: String,
    /// The schema that its names mean where they give none.
    pub schema: String,
}

impl fmt::Debug for RegisteredGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisteredGraph")
            .field("commands", &self.commands.len())
            .field("catalog", &self.catalog)
            .field("schema", &self.schema)
            .finish()
    }
}

/// The engine's graphs as a copy needs them: read, and registered again after the platform changed them.
pub trait CopyGraphs: Send + Sync + 'static {
    /// The definition of `graph`, which a dry run registered for `subject`.
    fn registered<'a>(
        &'a self,
        caller: &'a Caller,
        subject: &'a Subject,
        graph: &'a str,
    ) -> SeamFuture<'a, RegisteredGraph>;

    /// Registers `commands` as the next graph of the copy `subject` and compares it with the copy's live version, as
    /// [`Engine::dry_run`] does for files. Every dataset with a table is named in full.
    fn register<'a>(
        &'a self,
        caller: &'a Caller,
        subject: &'a Subject,
        commands: &'a [Vec<u8>],
    ) -> SeamFuture<'a, DryRun>;
}

/// The schemas that a copy is about to write to.
pub trait CopyTargets: Send + Sync + 'static {
    /// Makes those of `schemas`, each a catalog and a name, that are not there yet: owned by the owner of `subject`,
    /// with its id in `schemas.copy_of`. One that is there must have that id already.
    ///
    /// # Errors
    /// `PermissionDenied`, with the catalog, where one is missing and one of `callers` may not create a schema there:
    /// whoever acts comes first, then the owner when that is somebody else. A `Conflict` of the class [`NAME_TAKEN`](crate::pipelines::NAME_TAKEN) when a schema that is not this copy's has
    /// the name.
    fn make<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        callers: &'a [Caller],
        subject: &'a Subject,
        schemas: &'a BTreeSet<(String, String)>,
    ) -> SeamFuture<'a, ()>;
}

/// What a run asks of the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunAsk {
    /// Names this ask and no other. The engine does not start one run for it: an ask is sent once and never again.
    pub request_id: Uuid,
    /// Its place among the asks of the pipeline: a later one has a higher token.
    pub token: i64,
    /// Where to run it. No other generation may get it.
    pub generation: Generation,
    /// The engine's version to run. The engine refuses another live version.
    pub version: u64,
    /// The datasets to refresh; empty for all.
    pub datasets: Vec<String>,
    /// Those of them to compute again from nothing.
    pub full_refresh: Vec<String>,
}

/// One start of a compute. A later start of the same compute has a higher generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Generation {
    /// The compute.
    pub compute_id: Uuid,
    /// Its generation.
    pub number: i64,
}

/// One dataset in a run of the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatasetRun {
    /// Its name.
    pub name: String,
    /// The engine's word for its state.
    pub status: String,
    /// The engine's id of the refresh.
    pub refresh_id: Option<String>,
    /// How it was refreshed.
    pub method: Option<String>,
    /// Why in that way, as a code.
    pub reason: Option<String>,
    /// Why, in words.
    pub reason_text: Option<String>,
    /// The class of its error.
    pub error_class: Option<String>,
    /// When its first commit of the run was made, in microseconds since 1970.
    pub committed_us: Option<i64>,
}

/// Where a run of a pipeline goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The compute.
    pub compute_id: Uuid,
    /// Its generation that takes runs now; nothing while none does.
    pub number: Option<i64>,
}

/// An ask that was stored, and perhaps sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentAsk {
    /// Its [`RunAsk::request_id`].
    pub request_id: Uuid,
    /// Its [`RunAsk::token`].
    pub token: i64,
    /// Its [`RunAsk::generation`].
    pub generation: Generation,
    /// When it was made, in microseconds since 1970: a run that began before it is another one.
    pub asked_us: i64,
}

/// What the engine said to an ask.
#[derive(Debug, Clone)]
pub enum Answer {
    /// It started this run.
    Run(Box<EngineRun>),
    /// It started nothing and never will for this ask, nor for one like it.
    Refused(ApiError),
    /// It started nothing and never will for this ask, but may for a later one: the compute is starting, for example.
    NotYet(ApiError),
}

/// What became of a start that nobody answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// It started this run, which may be over.
    Run(Box<EngineRun>),
    /// It has no run: everything that may have got the request is stopped.
    Never,
    /// Not known yet: a run may still begin.
    Open,
}

/// A run as the engine has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRun {
    /// The engine's id of it.
    pub run_id: String,
    /// The engine's word for its state.
    pub status: String,
    /// The principal it runs as.
    pub run_as: Option<String>,
    /// Where it runs.
    pub generation: Option<Generation>,
    /// The class of its error.
    pub error_class: Option<String>,
    /// Its error in words. It may hold values of rows.
    pub error_message: Option<String>,
    /// Its datasets.
    pub datasets: Vec<DatasetRun>,
}

/// The runs of the engine.
///
/// An error below 500 is a refusal, and any other leaves open what happened. [`Self::start`] says itself what is known.
pub trait Runs: Send + Sync + 'static {
    /// Where the run `update` of `subject` goes.
    fn place<'a>(&'a self, subject: &'a Subject, update: Uuid) -> SeamFuture<'a, Place>;

    /// Starts a run, on the generation that `ask` names and no other. An error is no answer: the run may have begun, or
    /// may still begin.
    fn start<'a>(&'a self, subject: &'a Subject, ask: &'a RunAsk) -> SeamFuture<'a, Answer>;

    /// Looks for the run that a start without an answer may have left. It starts nothing.
    fn find<'a>(&'a self, subject: &'a Subject, ask: &'a SentAsk) -> SeamFuture<'a, Found>;

    /// The run `run_id`, or `None` where the engine has no record of it.
    fn read<'a>(
        &'a self,
        subject: &'a Subject,
        run_id: &'a str,
    ) -> SeamFuture<'a, Option<EngineRun>>;

    /// Asks the run to stop between two datasets. It is over only when [`Self::read`] says so.
    fn stop<'a>(&'a self, subject: &'a Subject, run_id: &'a str) -> SeamFuture<'a, ()>;

    /// Whether placement has confirmed that `generation`, which ran `subject`, is stopped, so nothing of it can commit any more. A
    /// generation that only cannot be reached is not stopped.
    fn is_stopped<'a>(
        &'a self,
        subject: &'a Subject,
        generation: Generation,
    ) -> SeamFuture<'a, bool>;
}

/// The query that counts the rows of a dataset that its checks do not hold for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckQuery {
    /// The compute of the run that is measured.
    pub compute: Uuid,
    /// The table of the dataset.
    pub table: Uuid,
    /// The `SELECT` list: counts only. The reader adds `FROM` with the name that it resolves for `table`.
    pub select: String,
}

/// Why a query of checks has no counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmeasured {
    /// A mask or row filter applies to the owner, so the counts would be wrong.
    Masked,
    /// The owner may not read the table, or it is gone.
    Unavailable,
    /// The compute does not serve.
    ComputeStopped,
    /// The query took longer than it was given.
    Timeout,
    /// The query failed.
    Error,
}

/// Reads the counts of checks, as the pipeline's owner and through the normal query path.
pub trait Checker: Send + Sync + 'static {
    /// The one row of `query`, asked for no longer than `within`. An error says that nothing is known yet: the same
    /// is asked again later.
    fn read<'a>(
        &'a self,
        subject: &'a Subject,
        query: &'a CheckQuery,
        within: Duration,
    ) -> SeamFuture<'a, Result<Vec<i64>, Unmeasured>>;
}

/// Reads cron schedules, with the rules that jobs have.
pub trait Calendar: Send + Sync + 'static {
    /// The first time after `after` that `expression` names in `time_zone`; `None` when there is none.
    ///
    /// # Errors
    /// What is wrong with the expression or the zone, for the person who wrote it.
    fn next(
        &self,
        expression: &str,
        time_zone: &str,
        after: jiff::Timestamp,
    ) -> Result<Option<jiff::Timestamp>, String>;
}

/// The job runs that pipelines run in.
pub trait Queue: Send + Sync + 'static {
    /// Queues a job run for a run of `subject` in `tx`, and answers with its id. It appears when `tx` commits.
    fn enqueue<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
    ) -> SeamFuture<'a, Uuid>;

    /// Asks the job run `job_run` to end as cancelled, in `tx`. One that is over stays as it is.
    fn cancel<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        job_run: Uuid,
    ) -> SeamFuture<'a, ()>;

    /// How the job run `job_run` ended, read in `tx`; `None` while it is not over. One that is not there any more
    /// ended as cancelled.
    fn ended<'a>(&'a self, tx: &'a mut TenantTx, job_run: Uuid) -> SeamFuture<'a, Option<JobEnd>>;

    /// Whether `attempt` of the job run `job_run` still holds its lease, read in `tx`. Nobody else gets the lease until
    /// `tx` ends.
    fn holds<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        job_run: Uuid,
        attempt: &'a AttemptLease,
    ) -> SeamFuture<'a, bool>;
}

/// The lease under which an attempt of a job run's task works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptLease {
    /// The task.
    pub task_key: String,
    /// The repair of the job run it belongs to.
    pub repair_pass: u32,
    /// Its number among the attempts.
    pub attempt: u32,
    /// The epoch of the lease. Whoever takes the lease over raises it.
    pub epoch: i64,
}

/// The lease of a pipeline: who supervises it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineLease {
    /// The organization.
    pub org: OrgId,
    /// The workspace.
    pub ws: WorkspaceId,
    /// The pipeline.
    pub pipeline: Uuid,
    /// The supervisor that holds it.
    pub owner: Uuid,
    /// Its epoch. Whoever claims the lease raises it.
    pub epoch: i64,
}

/// Who carries a run on. Every write of a step checks it, so a driver that was replaced changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// An attempt of the job run, while it holds its lease.
    Attempt(AttemptLease),
    /// Whoever finds a run whose job run is over.
    JobOver,
    /// The supervisor of a continuous pipeline, while it holds the pipeline's lease.
    Lease(PipelineLease),
}

/// How a job run ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobEnd {
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// The class its last attempt failed with, when there was one.
    pub class: Option<String>,
    /// The text its last attempt failed with, when there was one.
    pub message: Option<String>,
}

/// Something of the workspace whose events start a pipeline, besides a volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSource {
    /// A job, by its id.
    Job(Uuid),
    /// A table of the catalog, by its id.
    Table(Uuid),
}

/// The jobs and tables that a pipeline's triggers name. Volumes are read through
/// [`krishiv_platform_api::volumes::VolumeReader`].
pub trait Watch: Send + Sync {
    /// The job with this id or name, when `caller` may read it.
    fn job<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        name: &'a str,
    ) -> SeamFuture<'a, Option<Uuid>>;

    /// The table `catalog.schema.table`, when `caller` may read it.
    fn table<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        name: &'a str,
    ) -> SeamFuture<'a, Option<Uuid>>;

    /// Whether `caller` may still read `source`.
    fn may_read<'a>(
        &'a self,
        caller: &'a Caller,
        workspace_id: Uuid,
        source: EventSource,
    ) -> SeamFuture<'a, bool>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(message: &str) -> GraphProblem {
        GraphProblem {
            message: message.to_owned(),
            class: None,
            file: None,
            line: None,
            column: None,
            dataset: None,
        }
    }

    #[test]
    fn one_problem_is_the_message_and_several_are_counted() {
        let one = graph_refused(&[problem("The graph has a cycle.")]);
        assert_eq!(one.message(), "The graph has a cycle.");
        let two = graph_refused(&[problem("The first."), problem("The second.")]);
        assert_eq!(two.message(), "The pipeline's files have 2 problems.");
        for refused in [one, two] {
            assert_eq!(refused.status(), 422);
            assert_eq!(refused.class(), Some(GRAPH_INVALID));
        }
    }

    #[test]
    fn only_views_and_streaming_tables_that_stay_have_a_table() {
        use DatasetClass::{Added, Removed, Unchanged};
        use DatasetKind::{MaterializedView, Sink, StreamingTable, TemporaryView};
        for (kind, stays) in [
            (MaterializedView, true),
            (StreamingTable, true),
            (Sink, false),
            (TemporaryView, false),
        ] {
            for (class, has_table) in [(Added, stays), (Unchanged, stays), (Removed, false)] {
                let member = Member {
                    name: "d".to_owned(),
                    kind,
                    class,
                    operators_match: true,
                    reasons: Vec::new(),
                    lints: Vec::new(),
                    columns: Vec::new(),
                    reads: Vec::new(),
                    user_code: false,
                    check_actions: Vec::new(),
                    checks: Vec::new(),
                    auto_cdc: false,
                    connections: Vec::new(),
                };
                assert_eq!(member.has_table(), has_table, "{kind:?} {class:?}");
            }
        }
    }
}
