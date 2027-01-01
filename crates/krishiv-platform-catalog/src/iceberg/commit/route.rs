// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `updateTable`: `POST /v1/{prefix}/namespaces/{namespace}/tables/{table}`, steps 1 to 8 of a commit to one live
//! table. Steps 1 and 2 read in one transaction that is rolled back before any store call; steps 3 to 6 hold no
//! connection; step 6a and the swap run as a task of their own, so a client that hangs up between them does not
//! leave a metadata file with no record.
//!
//! What comes from other modules is [`Commits`]: the caller's flags, the table's facts and its files.
//!
//! A staged create's first commit ([`crate::iceberg::create_table`]'s `stage-create`, or its plain create) runs the
//! same steps from Iceberg's empty metadata ([`create::empty`]) with no base and no metadata log; the swap makes
//! the stage live.
//!
//! **Not here yet:** `write_id` and the write's last commit (the key cutter's `table_writes`); the compute member
//! (compute-internal callers); the audit record of the commit and of each denial (AU-T4b); the on-demand check a
//! table's first commit runs after a `promoted` restore epoch (row ST-T4). Until that check exists this route
//! refuses every `reconciling` table at step 2, a promoted one too, so it is not mounted in a deployment that
//! restores without it.

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use krishiv_platform_api::{Caller, ErrorLine, store_cause};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_telemetry::metrics::iceberg_commit_conflict;
use krishiv_platform_types::log::Cause;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::api::wire::dotted;
use crate::branches::through::Through;
use crate::branches::{self, BranchTable};
use crate::iceberg::address::namespace_of_table;
use crate::iceberg::cap::{Cap, Sent};
use crate::iceberg::commit::admission::admit;
use crate::iceberg::commit::check::{Files, MAX_COMMIT_READ, MAX_FILE, ReadError, check_with};
use crate::iceberg::commit::create;
use crate::iceberg::commit::hooks::{
    self, CommitBytes, HookInput, RemovedSnapshots, TableFacts, Writer,
};
use crate::iceberg::commit::location::TableLocation;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::requirements::{Requirement, check_all};
use crate::iceberg::commit::stats;
use crate::iceberg::commit::swap::{
    self, Commit, Committer, Recheck, Refused, TableSwap, TxFuture,
};
use crate::iceberg::commit::updates::{self, Update};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Object, Verb};
use crate::iceberg::helpers::PipelineRun;
use crate::iceberg::keys::TableKeys;
use crate::iceberg::routes::{
    Asked, Call, Caught, FailureLog, Found, IcebergState, Scope, Want, body, caller, json,
    no_table, open_any_for, path,
};
use crate::iceberg::store::{self, SchemaRow, StagedTable, TableRow};
use crate::iceberg::trace::{Act, Subject, table_name};
use crate::iceberg::wire::{CommitTableRequest, CommitTableResponse};

/// Steps 3 to 5 read the store for at most this long.
pub const CHECK_WITHIN: Duration = Duration::from_secs(60);

/// Step 6a's write takes at most this long.
pub const WRITE_WITHIN: Duration = Duration::from_secs(10);

/// A new metadata file above this size is refused before the hooks (`400`). Well under the bound the next commit
/// reads the stored file with ([`MAX_FILE`]), so a file the commit path wrote is always readable again.
pub const MAX_METADATA: usize = 32 << 20;

/// At most this many commits decode files in steps 3 to 5 at once: each holds a whole file and a block of it.
pub const CHECKS_AT_ONCE: usize = 8;

/// The bounds of a commit; [`CommitLimits::default`] holds the specification's.
#[derive(Debug, Clone)]
pub struct CommitLimits {
    /// Steps 3 to 5, a wait for a turn included ([`CHECK_WITHIN`]).
    pub check_within: Duration,
    /// Step 6a's write ([`WRITE_WITHIN`]).
    pub write_within: Duration,
    /// The new metadata file's size in bytes ([`MAX_METADATA`]).
    pub max_metadata: usize,
    /// The bytes of manifest lists and manifests step 5 reads for one commit ([`MAX_COMMIT_READ`]). A commit that
    /// rewrites every manifest of a table cannot be split, so an install with a larger table raises it.
    pub max_read: u64,
    /// The turns of steps 3 to 5 ([`CHECKS_AT_ONCE`]), shared by every commit of the state.
    pub checks: Arc<tokio::sync::Semaphore>,
}

impl Default for CommitLimits {
    fn default() -> Self {
        Self {
            check_within: CHECK_WITHIN,
            write_within: WRITE_WITHIN,
            max_metadata: MAX_METADATA,
            max_read: MAX_COMMIT_READ,
            checks: Arc::new(tokio::sync::Semaphore::new(CHECKS_AT_ONCE)),
        }
    }
}

/// Why the metadata file was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// Nothing was written, for certain.
    #[error("{0}")]
    NotWritten(String),
    /// The file may be there, now or later. An address that already holds an object counts here: its name is new,
    /// so the object is this write's own first try.
    #[error("{0}")]
    MayExist(String),
}

/// A create-only write of one whole file.
pub type WriteFuture<'a> = Pin<Box<dyn Future<Output = Result<(), WriteError>> + Send + 'a>>;

/// One table's files for one commit: step 5's reads under a `read` key, step 6a's write under a `commit` key.
pub trait TableFiles: Files {
    /// Writes a new file at `path`, under the table's `metadata/` folder.
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a>;
}

/// The table's facts and who writes, as step 1 resolved the caller.
#[derive(Debug, Clone)]
pub struct CommitFacts {
    /// The facts of the hooks.
    pub facts: TableFacts,
    /// Who writes.
    pub writer: Writer,
}

/// What a commit asks of other modules; `platformd` implements it over identity, storage and the module that owns
/// each fact.
pub trait Commits: Send + Sync {
    /// The committer's flags and leases, for step 2 and again for step 7. A caller's token is in it, so the flags see
    /// one revoked or expired after the request was let in. A work has no principal to be suspended; every freeze
    /// holds it as it holds a caller.
    fn recheck(&self, org_id: Uuid, by: &Committer) -> Arc<dyn Recheck>;

    /// The table's facts and the committer as a writer of it, read in step 1's transaction.
    fn facts<'a>(
        &'a self,
        conn: &'a mut TenantTx,
        by: &'a Committer,
        table: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts>;

    /// The table's files for this committer, after the access check.
    fn files(&self, org_id: Uuid, by: &Committer, table: &TableRow) -> Arc<dyn TableFiles>;

    /// The managed storage root a new table of the workspace goes under, ending in `/`.
    fn managed_root(&self, org_id: Uuid, workspace_id: Uuid) -> String;

    /// What cuts the keys clients read the tables' files with; `None` where the tables' store gives none.
    fn keys(&self) -> Option<&dyn TableKeys> {
        None
    }
}

pub(crate) async fn update_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    request: Result<Json<CommitTableRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = commit(&state, caught, names, request, &support_id)
        .await
        .map(json);
    if result.as_ref().is_err_and(IcebergError::is_conflict) {
        iceberg_commit_conflict();
    }
    state.answer_as(&support_id, result)
}

/// What steps 1 and 2 read.
pub(crate) struct Step1 {
    pub(super) table: TableRow,
    pub(super) full_name: String,
    pub(super) by: Committer,
    /// The request's client, address and user agent, for the audit record.
    pub(super) sent: Sent,
    /// The run of a pipeline that commits, if one does.
    pub(super) run: Option<PipelineRun>,
    /// The branch the commit is made through, or whose ref it removes; `None` for a commit on the table itself.
    branch_id: Option<Uuid>,
    /// What that branch holds of the table, for a commit made through it.
    held: Option<BranchTable>,
    /// The stored metadata file; `None` for a staged table's first commit.
    pub(super) base: Option<String>,
    /// The staged create this is the first commit of.
    stage: Option<StagedTable>,
    pub(super) recheck: Arc<dyn Recheck>,
    pub(super) facts: CommitFacts,
    next: store::NextCommit,
    pub(super) org_id: Uuid,
    pub(super) workspace_id: Uuid,
}

/// What is left of the bounds on steps 3 to 6 ([`CommitLimits`]), for every table of a request together.
pub(super) struct Budget {
    /// When the reads must have ended.
    deadline: tokio::time::Instant,
    /// The bytes of manifest lists and manifests.
    read: u64,
    /// The bytes of new metadata files, which are held until they are written.
    metadata: usize,
}

impl Budget {
    /// A whole budget; its clock starts now.
    pub(super) fn new(limits: &CommitLimits) -> Self {
        Self {
            deadline: tokio::time::Instant::now() + limits.check_within,
            read: limits.max_read,
            metadata: limits.max_metadata,
        }
    }
}

async fn commit(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String, String)>, PathRejection>,
    request: Result<Json<CommitTableRequest>, JsonRejection>,
    support_id: &str,
) -> Result<CommitTableResponse, IcebergError> {
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace, name) = path(names)?;
    let request = body(request)?;
    let namespace = namespace_of_table(&namespace, &name)?;
    let step = resolve(
        state,
        caller,
        &cap,
        (&prefix, &namespace, &name),
        support_id,
    )
    .await?;
    if let Some(asked) = &request.identifier
        && (crate::iceberg::address::namespace_from_levels(&asked.namespace)? != namespace
            || asked.name != name)
    {
        return Err(IcebergError::BadRequest(
            "`identifier` names another table than the path".to_owned(),
        ));
    }
    let updates = request
        .updates
        .into_iter()
        .map(Update::from_value)
        .collect::<Result<Vec<_>, _>>()?;

    let (metadata_location, metadata) = run(
        state,
        step,
        &request.requirements,
        &updates,
        None,
        support_id,
    )
    .await
    .map_err(|failed| failed.error)?;
    Ok(CommitTableResponse {
        metadata_location,
        metadata: Value::Object(metadata.as_map().clone()),
    })
}

/// A commit that failed, and whether it may have left a metadata file in the table's folder that no
/// `refused_commits` row names: a failure of the store or an unknown answer to `COMMIT` after step 6a's
/// write, a refusal that could not be recorded, a swap task that stopped.
#[derive(Debug)]
pub(crate) struct RunFailed {
    /// Why, for the client.
    pub(crate) error: IcebergError,
    /// A metadata file may be there with no record: a staged create keeps its stage for housekeeping's check.
    pub(crate) unrecorded_file: bool,
}

impl From<IcebergError> for RunFailed {
    fn from(error: IcebergError) -> Self {
        Self {
            error,
            unrecorded_file: false,
        }
    }
}

/// What steps 3 to 6 make of one table's requirements and updates.
pub(super) enum Built {
    /// The requirements hold and there are no updates: nothing to write, and the table as it is.
    Same(TableMetadata),
    /// A new metadata file.
    New(Box<NewFile>),
}

/// A checked metadata file that is not written yet, and what its swap needs.
pub(super) struct NewFile {
    /// Where the file goes.
    pub(super) files: Arc<dyn TableFiles>,
    /// Its bytes.
    pub(super) file: Vec<u8>,
    pub(super) swap: TableSwap,
    /// What the commit adds to the stored bytes, this file included, and what it removes.
    pub(super) bytes: CommitBytes,
    /// What the file holds, as the commit answers it.
    metadata: TableMetadata,
}

/// Steps 3 to 8 for one table: answers the metadata file the table points at now and what it holds.
/// `first_version` is the format version a staged table's first commit starts from when the updates name none.
pub(crate) async fn run(
    state: &IcebergState,
    step: Step1,
    requirements: &[Requirement],
    updates: &[Update],
    first_version: Option<i64>,
    support_id: &str,
) -> Result<(String, TableMetadata), RunFailed> {
    let mut budget = Budget::new(&state.commit_limits);
    let changes = (requirements, updates);
    let new = match build(state, &step, changes, first_version, &mut budget).await? {
        Built::Same(metadata) => return Ok((step.base.unwrap_or_default(), metadata)),
        Built::New(new) => *new,
    };
    let metadata_location = new.swap.metadata_location.clone();
    let commit = Commit {
        org_id: step.org_id,
        workspace_id: step.workspace_id,
        by: step.by,
        sent: step.sent,
        branch_id: step.branch_id,
        compute_member: None,
        run: step.run,
        support_id: support_id.to_owned(),
        write_started: Instant::now(),
        tables: vec![new.swap],
        unchanged: Vec::new(),
    };
    land(state, step.recheck, commit, vec![(new.files, new.file)]).await?;
    Ok((metadata_location, new.metadata))
}

/// Steps 6a to 8 as a task of their own, which a client that hangs up does not stop. `files` are the new metadata
/// files of `commit.tables`, in their order, and where each goes.
pub(super) async fn land(
    state: &IcebergState,
    recheck: Arc<dyn Recheck>,
    commit: Commit,
    files: Vec<(Arc<dyn TableFiles>, Vec<u8>)>,
) -> Result<(), RunFailed> {
    let task = tokio::spawn(write_and_swap(
        state.store.clone(),
        recheck,
        commit,
        files,
        state.failures.clone(),
        state.commit_limits.write_within,
    ));
    // A task that panicked or was stopped leaves the outcome unknown, so this is a `500`, and its files may be there.
    task.await.map_err(|_| RunFailed {
        error: IcebergError::Store(sqlx::Error::WorkerCrashed),
        unrecorded_file: true,
    })?
}

/// Steps 3 to 6 for one table: checks the commit and makes its metadata file. It writes nothing, so a failure leaves
/// nothing behind.
/// A caller's updates may not name a branch's ref: only the platform's work removes one. A commit through a branch is
/// made on the branch's ref, and the metadata is the table as the branch shows it.
/// `budget` is the request's; what this table uses is taken from it.
pub(super) async fn build(
    state: &IcebergState,
    step: &Step1,
    (requirements, updates): (&[Requirement], &[Update]),
    first_version: Option<i64>,
    budget: &mut Budget,
) -> Result<Built, IcebergError> {
    if step.by.work().is_none()
        && let Some(name) = updates.iter().find_map(branch_ref)
    {
        return Err(IcebergError::BranchRefReserved(name.to_owned()));
    }
    let location = TableLocation::parse(&step.table.location)
        .ok_or_else(|| defect("the table's stored location is no address"))?;
    let files = state.commits.files(step.org_id, &step.by, &step.table);
    let limits = state.commit_limits.clone();
    let left = &mut budget.read;
    let read = async {
        // Waiting for a turn counts against the reads' bound.
        let _turn = limits
            .checks
            .acquire()
            .await
            .map_err(|_| defect("the commit checks' turns are closed"))?;
        let (old, start) = match (&step.base, &step.stage) {
            (Some(base), _) => {
                let old = stored(&*files, base).await?;
                (Some(old.clone()), old)
            }
            (None, Some(stage)) => {
                let version =
                    first_version.unwrap_or_else(|| create::first_commit_version(updates));
                let start = create::empty(version, &stage.table_uuid.to_string(), &stage.location);
                (None, start)
            }
            (None, None) => return Err(defect("a live table has no metadata file")),
        };
        let through = match (&step.held, &step.base) {
            (Some(held), Some(base)) => {
                let place = (step.org_id, step.workspace_id);
                let current = (base.as_str(), &start);
                Some(Through::read(&state.store, place, &*files, held, current).await?)
            }
            _ => None,
        };
        let (requirements, made) = match &through {
            Some(through) => {
                let (requirements, updates) = through.translate(&start, requirements, updates)?;
                (Cow::Owned(requirements), Cow::Owned(updates))
            }
            None => (Cow::Borrowed(requirements), Cow::Borrowed(updates)),
        };
        check_all(&requirements, old.as_ref())?;
        // What the client asked for, not what it became: a commit that changes nothing makes no ref either.
        if step.base.is_some() && updates.is_empty() {
            return Ok::<_, IcebergError>((start, None, through));
        }
        if let Some(old) = &old {
            updates::check_numbers(old, &made)?;
        }
        let now_ms = now_ms();
        let new = updates::apply(&start, &made, now_ms)?;
        let new = match &step.base {
            Some(base) => with_log(&start, new, base),
            None => create::finish(new)?,
        };
        let head = match &through {
            Some(through) => through.head(&start),
            None => old.as_ref().and_then(TableMetadata::current_snapshot_id),
        };
        let bytes = check_with(
            &*files,
            &location,
            (old.as_ref(), &new),
            head,
            (limits.max_read, left),
        )
        .await?;
        Ok((start, Some((new, bytes, now_ms)), through))
    };
    let (old, changed, through) = tokio::time::timeout_at(budget.deadline, read)
        .await
        .map_err(|_| IcebergError::ObjectStore("the commit's reads took too long".to_owned()))??;
    // As Iceberg's reference catalog: requirements that hold and no updates answer the table as it is.
    let Some((new, mut bytes, now_ms)) = changed else {
        return Ok(Built::Same(seen(through.as_ref(), old)));
    };

    let file = serde_json::to_vec(new.as_map())
        .map_err(|e| defect(&format!("the new metadata is no JSON: {e}")))?;
    let Some(metadata_left) = budget.metadata.checked_sub(file.len()) else {
        let before = limits.max_metadata.saturating_sub(budget.metadata);
        let with = if before == 0 {
            String::new()
        } else {
            format!(", with the {before} bytes of the request's other tables")
        };
        return Err(IcebergError::BadRequest(format!(
            "the new metadata file would be {} bytes{with}, above the bound of {}: expire snapshots or remove \
             properties first",
            file.len(),
            limits.max_metadata
        )));
    };
    budget.metadata = metadata_left;
    bytes.added = bytes
        .added
        .saturating_add(u64::try_from(file.len()).unwrap_or(u64::MAX));
    let passed = hooks::run(&HookInput {
        old: &old,
        new: &new,
        writer: step.facts.writer,
        bytes,
        facts: &step.facts.facts,
        now_ms,
    })
    .map_err(IcebergError::from)?;

    let metadata_location = format!(
        "{}/metadata/{:020}-{}.metadata.json",
        step.table.location.trim_end_matches('/'),
        step.next.version,
        step.next.file_id,
    );
    let swap = TableSwap {
        table_id: step.table.id,
        schema_id: step.table.schema_id,
        full_name: step.full_name.clone(),
        staged: step.stage.is_some(),
        base: step.base.clone(),
        metadata_location,
        snapshot_id: new.current_snapshot_id(),
        added_bytes: i64::try_from(bytes.added).unwrap_or(i64::MAX),
        write_id: None,
        last: false,
        tracking_epoch: passed.tracking_epoch,
        removed: RemovedSnapshots::new(&old, &new),
        stats: stats::of(&old, &new),
        reshaped: old.current_shape() != new.current_shape(),
    };
    Ok(Built::New(Box::new(NewFile {
        files,
        file,
        swap,
        bytes,
        metadata: seen(through.as_ref(), new),
    })))
}

/// The metadata a commit answers: through a branch, as the branch shows it.
fn seen(through: Option<&Through>, metadata: TableMetadata) -> TableMetadata {
    match through {
        Some(through) => through.seen(&metadata),
        None => metadata,
    }
}

/// Steps 1 and 2. The transaction ends here, rolled back: it only read.
async fn resolve(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    (prefix, namespace, name): (&str, &str, &str),
    support_id: &str,
) -> Result<Step1, IcebergError> {
    let want = Want {
        state,
        support_id,
        act: Act::CommitTable,
        verb: Verb::Write,
    };
    let scope = open_any_for(&want, caller, cap, prefix).await?;
    let (scope, step) = resolve_in(&want, scope, &caller, (namespace, name)).await?;
    scope.tx.rollback().await?;
    Ok(step)
}

/// Steps 1 and 2 for one table, in the scope's transaction. A name with no live table may be a staged create of the
/// caller's: its first commit.
pub(super) async fn resolve_in(
    want: &Want<'_>,
    scope: Scope,
    caller: &Caller,
    (namespace, name): (&str, &str),
) -> Result<(Scope, Step1), IcebergError> {
    let (state, support_id) = (want.state, want.support_id);
    let (mut scope, schema) = scope.schema_for(want, namespace).await?;
    let (table, stage) = match scope.look_table(&schema, name).await? {
        Found::Seen(table) => {
            let asked = Asked {
                act: Act::CommitTable,
                verb: Verb::Write,
                subject: Subject::table(&scope.catalog, &schema, &table),
            };
            if let Err(no) = scope.require(
                Verb::Write,
                Object::Table {
                    catalog: &scope.catalog,
                    schema: &schema,
                    table: &table,
                },
                "committing to this table",
            ) {
                return Err(scope.refused(state, support_id, &asked, no).await);
            }
            // The answer to a commit is the table's metadata, as a load's is.
            scope = scope
                .unpoliced(state, caller, support_id, &asked, (&schema, &table))
                .await?;
            (table, None)
        }
        unseen => {
            // A branch holds the tables of its cut: none is created through it. A stage is its creator's alone until
            // it commits: anyone else finds no table.
            let stage = match scope.branch {
                Some(_) => None,
                None => store::find_staged(&mut scope.tx, schema.id, name)
                    .await?
                    .filter(|s| s.owner_id == caller.principal_id),
            };
            let Some(stage) = stage else {
                let hidden = match unseen {
                    Found::Hidden(subject) => Some(subject),
                    Found::Seen(_) | Found::Absent => None,
                };
                let absent = no_table(&schema, name);
                return Err(scope.missing(want, hidden, absent).await);
            };
            if let Err(no) = scope.require(
                Verb::Create(Kind::Table),
                Object::Schema {
                    catalog: &scope.catalog,
                    schema: &schema,
                },
                "creating a table here",
            ) {
                let asked = Asked {
                    act: Act::CreateTable,
                    verb: Verb::Create(Kind::Table),
                    subject: Subject::schema(&scope.catalog, &schema),
                };
                return Err(scope.refused(state, support_id, &asked, no).await);
            }
            (staged_row(&schema, &stage), Some(stage))
        }
    };
    let held = scope.held(&table).await?;
    let mut step = prepare(state, &mut scope, caller, &schema, table, stage).await?;
    step.branch_id = held.as_ref().map(|h| h.branch_id);
    step.held = held;
    Ok((scope, step))
}

/// The rows of a staged create, as a table's.
pub(crate) fn staged_row(schema: &SchemaRow, stage: &StagedTable) -> TableRow {
    TableRow {
        id: stage.id,
        schema_id: schema.id,
        name: stage.name.clone(),
        name_key: stage.name_key.clone(),
        owner_id: stage.owner_id,
        location: stage.location.clone(),
        metadata_location: None,
        policy_version: 0,
        managed: true,
    }
}

/// Step 2 and the facts, in the scope's transaction, for a table step 1 resolved and the caller may write.
pub(crate) async fn prepare(
    state: &IcebergState,
    scope: &mut Scope,
    caller: &Caller,
    schema: &SchemaRow,
    table: TableRow,
    stage: Option<StagedTable>,
) -> Result<Step1, IcebergError> {
    if scope.catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let by = (Committer::caller(caller, scope.token()), scope.sent());
    let full_name = table_name(&scope.catalog, schema, &table.name);
    let place = (scope.writer.org_id, scope.writer.workspace_id);
    let run = scope.run().cloned();
    let mut step = admitted(state, &mut scope.tx, place, by, (table, full_name), stage).await?;
    step.run = run;
    Ok(step)
}

/// [`prepare`] for the platform's work `name`, which removes the ref of branch `branch_id` from a live table: no
/// access check, since nobody asked; the freezes and the hooks are a caller's. `None` when the table, its schema or its
/// catalog is gone or in the trash, or the workspace takes no commit.
pub(crate) async fn prepare_work(
    state: &IcebergState,
    tx: &mut TenantTx,
    place: (Uuid, Uuid),
    (name, branch_id): (&'static str, Uuid),
    table_id: Uuid,
) -> Result<Option<Step1>, IcebergError> {
    let Some((table, [catalog, schema])) = store::committable(tx, table_id).await? else {
        return Ok(None);
    };
    let full_name = dotted(&[catalog, schema, table.name.clone()]);
    let by = (Committer::Work(name), Sent::default());
    let mut step = admitted(state, tx, place, by, (table, full_name), None).await?;
    step.branch_id = Some(branch_id);
    // Whatever owns the table, the platform's maintenance commits to it (hooks (c), (d) and (f)).
    step.facts.writer = Writer::Maintenance;
    // Nobody asked for it, so no quota refuses it; its file still counts in the schema's byte total.
    step.facts.facts.quotas.clear();
    Ok(Some(step))
}

/// The metadata file `at` of a table (`None`: the one it points at now), read for the platform's work `name` within
/// `within`, and its address. `None` when the table takes no commit ([`store::committable`]) or has no file. It only
/// reads, so no freeze holds it.
pub(crate) async fn read_for_work(
    state: &IcebergState,
    (org_id, workspace_id): (Uuid, Uuid),
    name: &'static str,
    table_id: Uuid,
    at: Option<&str>,
    within: Duration,
) -> Result<Option<(String, Result<TableMetadata, String>)>, IcebergError> {
    let mut tx = state.store.workspace(org_id, workspace_id).await?;
    let found = store::committable(&mut tx, table_id).await?;
    tx.rollback().await?;
    match found {
        Some((table, _)) => read_metadata(state, org_id, name, &table, at, within).await,
        None => Ok(None),
    }
}

/// What a table's metadata says now, also when its workspace, catalog or schema is in the trash: only to learn whether
/// a commit landed before that. `None` when the table itself is gone or has no file. Never a base to commit on.
pub(crate) async fn read_history(
    state: &IcebergState,
    (org_id, workspace_id): (Uuid, Uuid),
    name: &'static str,
    table_id: Uuid,
    within: Duration,
) -> Result<Option<Result<TableMetadata, String>>, IcebergError> {
    let mut tx = state.store.workspace(org_id, workspace_id).await?;
    let found = store::table_by_id(&mut tx, table_id).await?;
    tx.rollback().await?;
    let Some(table) = found else {
        return Ok(None);
    };
    let read = read_metadata(state, org_id, name, &table, None, within).await?;
    Ok(read.map(|(_, metadata)| metadata))
}

async fn read_metadata(
    state: &IcebergState,
    org_id: Uuid,
    name: &'static str,
    table: &TableRow,
    at: Option<&str>,
    within: Duration,
) -> Result<Option<(String, Result<TableMetadata, String>)>, IcebergError> {
    let Some(at) = at.or(table.metadata_location.as_deref()) else {
        return Ok(None);
    };
    let files = state.commits.files(org_id, &Committer::Work(name), table);
    let metadata = tokio::time::timeout(within, parse_stored(&*files, at))
        .await
        .map_err(|_| {
            IcebergError::ObjectStore("the metadata file took too long to read".to_owned())
        })??;
    Ok(Some((at.to_owned(), metadata)))
}

impl Step1 {
    /// The stored metadata file the commit is built on.
    pub(crate) fn base(&self) -> Option<&str> {
        self.base.as_deref()
    }

    /// The stored metadata, read for the committer.
    pub(crate) async fn metadata(
        &self,
        state: &IcebergState,
    ) -> Result<Option<TableMetadata>, IcebergError> {
        let files = state.commits.files(self.org_id, &self.by, &self.table);
        match &self.base {
            Some(base) => stored(&*files, base).await.map(Some),
            None => Ok(None),
        }
    }
}

/// The branch ref an update sets or removes, if it names one.
fn branch_ref(update: &Update) -> Option<&str> {
    match update {
        Update::SetSnapshotRef { name, .. } | Update::RemoveSnapshotRef { name } => {
            Some(name.as_str()).filter(|name| branches::view::is_branch_ref(name))
        }
        _ => None,
    }
}

/// Step 2 and the facts for `by`, on a table that step 1 found under its full name.
async fn admitted(
    state: &IcebergState,
    tx: &mut TenantTx,
    (org_id, workspace_id): (Uuid, Uuid),
    (by, sent): (Committer, Sent),
    (table, full_name): (TableRow, String),
    stage: Option<StagedTable>,
) -> Result<Step1, IcebergError> {
    let absent = || IcebergError::NoSuchTable(table.name.clone());
    let next = store::next_commit(tx, table.id).await?.ok_or_else(absent)?;
    let recheck = state.commits.recheck(org_id, &by);
    let schemas = [table.schema_id];
    let mut flags = recheck.flags(tx, &schemas).await?;
    flags.table_reconciling = next.reconciling;
    admit(&flags)?;
    let mut facts = state.commits.facts(tx, &by, &table).await?;
    // Hook (g)'s fact is the catalog's own.
    facts.facts.branches = branches::store::pins(tx, table.id).await?;
    let base = match (&stage, &table.metadata_location) {
        (Some(_), _) => None,
        (None, Some(base)) => Some(base.clone()),
        (None, None) => return Err(absent()),
    };
    Ok(Step1 {
        full_name,
        by,
        sent,
        run: None,
        branch_id: None,
        held: None,
        table,
        base,
        stage,
        recheck,
        facts,
        next,
        org_id,
        workspace_id,
    })
}

/// Step 6a and steps 7 and 8. The files are written at once, and every write has ended before anything else happens:
/// one that failed stops the commit, and those that are there or may be get a record.
async fn write_and_swap(
    store: Store,
    recheck: Arc<dyn Recheck>,
    mut commit: Commit,
    files: Vec<(Arc<dyn TableFiles>, Vec<u8>)>,
    failures: FailureLog,
    write_within: Duration,
) -> Result<(), RunFailed> {
    let deadline = tokio::time::Instant::now() + write_within;
    let puts: Vec<_> = commit
        .tables
        .iter()
        .zip(files)
        .map(|(table, (files, file))| {
            let at = table.metadata_location.clone();
            tokio::spawn(async move {
                tokio::time::timeout_at(deadline, files.put_new(&at, file)).await
            })
        })
        .collect();
    let several = commit.several();
    let mut failed = None;
    let mut there = Vec::with_capacity(puts.len());
    for (table, put) in std::mem::take(&mut commit.tables).into_iter().zip(puts) {
        let (may_exist, error) = match put.await {
            Ok(Ok(Ok(()))) => (true, None),
            // No file, so nothing to record and nothing left behind.
            Ok(Ok(Err(WriteError::NotWritten(message)))) => {
                (false, Some(IcebergError::ObjectStore(message)))
            }
            Ok(Ok(Err(WriteError::MayExist(message)))) => {
                (true, Some(IcebergError::ObjectStore(message)))
            }
            Ok(Err(_)) => (true, Some(IcebergError::CommitDeadline)),
            Err(_) => (true, Some(IcebergError::Store(sqlx::Error::WorkerCrashed))),
        };
        if let Some(error) = error {
            failed.get_or_insert(if several {
                error.in_table(&table.full_name)
            } else {
                error
            });
        }
        if may_exist {
            there.push(table);
        }
    }
    commit.tables = there;
    let refused = match failed {
        None => swap::swap(&store, &*recheck, &commit).await.err(),
        Some(error) if commit.tables.is_empty() => return Err(error.into()),
        Some(error) => Some(swap::refuse(&store, &commit, error).await),
    };
    let Some(Refused {
        error,
        unrecorded,
        recorded,
    }) = refused
    else {
        return Ok(());
    };
    if let Some(cause) = unrecorded {
        failures(&ErrorLine {
            support_id: commit.support_id.clone(),
            status: error.status(),
            code: "RefusedCommitNotRecorded",
            cause: Cause::new("no refused_commits row for the refused metadata file: ")
                .cause(&store_cause(&cause)),
            ..ErrorLine::default()
        });
    }
    Err(RunFailed {
        error,
        unrecorded_file: !recorded,
    })
}

/// The stored metadata, parsed on the blocking pool. A file that is missing or is no table metadata is our defect,
/// not the client's.
pub(crate) async fn stored(
    files: &dyn TableFiles,
    base: &str,
) -> Result<TableMetadata, IcebergError> {
    parse_stored(files, base)
        .await?
        .map_err(|what| defect(&what))
}

/// [`stored`], with a file that is missing, too large or no table metadata told apart: the inner `Err` says which
/// file and why. The outer one is a failure of the object store or of the blocking pool.
async fn parse_stored(
    files: &dyn TableFiles,
    base: &str,
) -> Result<Result<TableMetadata, String>, IcebergError> {
    let bytes = match files.read(base, MAX_FILE).await {
        Ok(bytes) => bytes,
        Err(ReadError::Store(message)) => return Err(IcebergError::ObjectStore(message)),
        Err(e) => return Ok(Err(format!("the stored metadata file `{base}`: {e}"))),
    };
    let parsed = tokio::task::spawn_blocking(move || {
        serde_json::from_slice(&bytes)
            .ok()
            .and_then(TableMetadata::from_value)
    })
    .await
    .map_err(|_| IcebergError::Store(sqlx::Error::WorkerCrashed))?;
    Ok(parsed.ok_or_else(|| format!("the stored metadata file `{base}` is no table metadata")))
}

pub(crate) fn defect(what: &str) -> IcebergError {
    IcebergError::Store(sqlx::Error::Decode(what.into()))
}

/// The metadata log's entry for the file this commit replaces, by the rule of Iceberg's `TableMetadata.Builder`:
/// at most `write.metadata.previous-versions-max` (100, at least 1) entries, the oldest dropped first.
fn with_log(old: &TableMetadata, mut new: TableMetadata, base: &str) -> TableMetadata {
    let max = new
        .as_map()
        .get("properties")
        .and_then(|p| p.get("write.metadata.previous-versions-max"))
        .and_then(Value::as_str)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .max(1);
    let mut log = match new.as_map().get("metadata-log") {
        Some(Value::Array(entries)) => entries.clone(),
        _ => Vec::new(),
    };
    let mut entry = Map::new();
    entry.insert("metadata-file".to_owned(), Value::from(base));
    let stamp = old.as_map().get("last-updated-ms").cloned();
    entry.insert("timestamp-ms".to_owned(), stamp.unwrap_or(Value::from(0)));
    log.push(Value::Object(entry));
    let extra = log.len().saturating_sub(max);
    log.drain(..extra);
    new.as_map_mut()
        .insert("metadata-log".to_owned(), Value::Array(log));
    new
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use serde_json::json;

    use super::*;

    fn meta(value: Value) -> TableMetadata {
        TableMetadata::from_value(value).expect("an object")
    }

    #[test]
    fn the_metadata_log_takes_the_replaced_file_and_keeps_its_bound() {
        let old = meta(json!({"last-updated-ms": 5, "metadata-log": [
            {"metadata-file": "a", "timestamp-ms": 1}, {"metadata-file": "b", "timestamp-ms": 2}]}));
        let kept = |max: Option<&str>| {
            let mut new = old.clone();
            if let Some(max) = max {
                new.as_map_mut().insert(
                    "properties".to_owned(),
                    json!({"write.metadata.previous-versions-max": max}),
                );
            }
            let log = with_log(&old, new, "c");
            log.as_map().get("metadata-log").cloned()
        };
        let c = json!({"metadata-file": "c", "timestamp-ms": 5});
        let b = json!({"metadata-file": "b", "timestamp-ms": 2});
        assert_eq!(kept(Some("2")), Some(json!([b, c])));
        assert_eq!(kept(Some("0")), Some(json!([c])));
        assert_eq!(
            kept(None),
            Some(json!([{"metadata-file": "a", "timestamp-ms": 1}, b, c]))
        );
        let first = with_log(&meta(json!({})), meta(json!({})), "c");
        assert_eq!(
            first.as_map().get("metadata-log"),
            Some(&json!([{"metadata-file": "c", "timestamp-ms": 0}]))
        );
    }
}
