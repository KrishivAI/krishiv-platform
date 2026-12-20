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

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use krishiv_platform_api::{Caller, CallerToken, ErrorLine, store_cause};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::iceberg::address::namespace_from_path;
use crate::iceberg::cap::{Cap, Sent};
use crate::iceberg::commit::admission::admit;
use crate::iceberg::commit::check::{Files, MAX_COMMIT_READ, MAX_FILE, ReadError, check};
use crate::iceberg::commit::create;
use crate::iceberg::commit::hooks::{self, HookInput, TableFacts, Writer};
use crate::iceberg::commit::location::TableLocation;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::requirements::{Requirement, check_all};
use crate::iceberg::commit::stats;
use crate::iceberg::commit::swap::{self, Commit, Recheck, Refused, TableSwap, TxFuture};
use crate::iceberg::commit::updates::{self, Update};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Object, Verb};
use crate::iceberg::routes::{
    Asked, Call, Caught, FailureLog, IcebergState, Scope, body, caller, json, open, path,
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
    /// The caller's flags and leases, for step 2 and again for step 7. `token` is the bearer token the request was
    /// sent with (`None` for a session), so the flags see it revoked or expired after the request was let in.
    fn recheck(&self, caller: &Caller, token: Option<CallerToken>) -> Arc<dyn Recheck>;

    /// The table's facts and the caller as a writer of it, read in step 1's transaction.
    fn facts<'a>(
        &'a self,
        conn: &'a mut TenantTx,
        caller: &'a Caller,
        table: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts>;

    /// The table's files for this caller, after the access check.
    fn files(&self, caller: &Caller, table: &TableRow) -> Arc<dyn TableFiles>;

    /// The managed storage root a new table of the workspace goes under, ending in `/`.
    fn managed_root(&self, org_id: Uuid, workspace_id: Uuid) -> String;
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
    state.answer_as(&support_id, result)
}

/// What steps 1 and 2 read.
pub(crate) struct Step1 {
    table: TableRow,
    full_name: String,
    token: Option<CallerToken>,
    sent: Sent,
    /// The stored metadata file; `None` for a staged table's first commit.
    base: Option<String>,
    /// The staged create this is the first commit of.
    stage: Option<StagedTable>,
    recheck: Arc<dyn Recheck>,
    facts: CommitFacts,
    next: store::NextCommit,
    org_id: Uuid,
    workspace_id: Uuid,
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
    let namespace = namespace_from_path(&namespace)?;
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
        &caller,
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

/// Steps 3 to 8 for one table: answers the metadata file the table points at now and what it holds.
/// `first_version` is the format version a staged table's first commit starts from when the updates name none.
pub(crate) async fn run(
    state: &IcebergState,
    caller: &Caller,
    step: Step1,
    requirements: &[Requirement],
    updates: &[Update],
    first_version: Option<i64>,
    support_id: &str,
) -> Result<(String, TableMetadata), RunFailed> {
    let location = TableLocation::parse(&step.table.location)
        .ok_or_else(|| defect("the table's stored location is no address"))?;
    let files = state.commits.files(caller, &step.table);
    let limits = state.commit_limits.clone();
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
        check_all(requirements, old.as_ref())?;
        let now_ms = now_ms();
        let new = updates::apply(&start, updates, now_ms)?;
        let new = match &step.base {
            Some(_) if updates.is_empty() => return Ok::<_, IcebergError>((start, None)),
            Some(base) => with_log(&start, new, base),
            None => create::finish(new)?,
        };
        let bytes = check(&*files, &location, old.as_ref(), &new, limits.max_read).await?;
        Ok((start, Some((new, bytes, now_ms))))
    };
    let (old, changed) = tokio::time::timeout(limits.check_within, read)
        .await
        .map_err(|_| IcebergError::ObjectStore("the commit's reads took too long".to_owned()))??;
    // As Iceberg's reference catalog: requirements that hold and no updates answer the table as it is.
    let Some((new, mut bytes, now_ms)) = changed else {
        let base = step.base.unwrap_or_default();
        return Ok((base, old));
    };

    let file = serde_json::to_vec(new.as_map())
        .map_err(|e| defect(&format!("the new metadata is no JSON: {e}")))?;
    if file.len() > limits.max_metadata {
        return Err(RunFailed::from(IcebergError::BadRequest(format!(
            "the new metadata file would be {} bytes, above the bound of {}: expire snapshots or remove \
             properties first",
            file.len(),
            limits.max_metadata
        ))));
    }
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
    let commit = Commit {
        org_id: step.org_id,
        workspace_id: step.workspace_id,
        principal: caller.principal_id,
        token: step.token,
        sent: step.sent,
        actor: json!({"principal_id": caller.principal_id.to_string()}).to_string(),
        compute_member: None,
        support_id: support_id.to_owned(),
        write_started: Instant::now(),
        tables: vec![TableSwap {
            table_id: step.table.id,
            schema_id: step.table.schema_id,
            full_name: step.full_name,
            staged: step.stage.is_some(),
            base: step.base,
            metadata_location: metadata_location.clone(),
            snapshot_id: new.current_snapshot_id(),
            added_bytes: i64::try_from(bytes.added).unwrap_or(i64::MAX),
            write_id: None,
            last: false,
            tracking_epoch: passed.tracking_epoch,
            stats: stats::of(&old, &new),
        }],
    };
    let task = tokio::spawn(write_and_swap(
        state.store.clone(),
        step.recheck,
        files,
        commit,
        file,
        state.failures.clone(),
        limits.write_within,
    ));
    // A task that panicked or was stopped leaves the outcome unknown, so this is a `500`, and its file may be there.
    task.await.map_err(|_| RunFailed {
        error: IcebergError::Store(sqlx::Error::WorkerCrashed),
        unrecorded_file: true,
    })??;
    Ok((metadata_location, new))
}

/// Steps 1 and 2. The transaction ends here, rolled back: it only read. A name with no live table may be a staged
/// create of the caller's: its first commit.
async fn resolve(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    (prefix, namespace, name): (&str, &str, &str),
    support_id: &str,
) -> Result<Step1, IcebergError> {
    let mut scope = open(state, caller, cap, prefix).await?;
    let schema = scope.schema(namespace).await?;
    let (table, stage) = match scope.table(&schema, name).await {
        Ok(table) => {
            if let Err(no) = scope.require(
                Verb::Write,
                Object::Table {
                    catalog: &scope.catalog,
                    schema: &schema,
                    table: &table,
                },
                "committing to this table",
            ) {
                let asked = Asked {
                    act: Act::CommitTable,
                    verb: Verb::Write,
                    subject: Subject::table(&scope.catalog, &schema, &table),
                };
                return Err(scope.refused(state, support_id, &asked, no).await);
            }
            (table, None)
        }
        Err(IcebergError::NoSuchTable(missing)) => {
            // A stage is its creator's alone until it commits: anyone else finds no table.
            let stage = store::find_staged(&mut scope.tx, schema.id, name)
                .await?
                .filter(|s| s.owner_id == caller.principal_id)
                .ok_or(IcebergError::NoSuchTable(missing))?;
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
        Err(e) => return Err(e),
    };
    let step = prepare(state, &mut scope, &caller, &schema, table, stage).await?;
    scope.tx.rollback().await?;
    Ok(step)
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
    let absent = || IcebergError::NoSuchTable(table.name.clone());
    let next = store::next_commit(&mut scope.tx, table.id)
        .await?
        .ok_or_else(absent)?;
    let recheck = state.commits.recheck(caller, scope.token());
    let schemas = [table.schema_id];
    let mut flags = recheck.flags(&mut scope.tx, &schemas).await?;
    flags.table_reconciling = next.reconciling;
    admit(&flags)?;
    let facts = state.commits.facts(&mut scope.tx, caller, &table).await?;
    let base = match (&stage, &table.metadata_location) {
        (Some(_), _) => None,
        (None, Some(base)) => Some(base.clone()),
        (None, None) => return Err(absent()),
    };
    Ok(Step1 {
        full_name: table_name(&scope.catalog, schema, &table.name),
        token: scope.token(),
        sent: scope.sent(),
        table,
        base,
        stage,
        recheck,
        facts,
        next,
        org_id: scope.writer.org_id,
        workspace_id: scope.writer.workspace_id,
    })
}

/// Step 6a and steps 7 and 8.
async fn write_and_swap(
    store: Store,
    recheck: Arc<dyn Recheck>,
    files: Arc<dyn TableFiles>,
    commit: Commit,
    file: Vec<u8>,
    failures: FailureLog,
    write_within: Duration,
) -> Result<(), RunFailed> {
    let Some(table) = commit.tables.first() else {
        return Ok(());
    };
    let put = files.put_new(&table.metadata_location, file);
    let refused = match tokio::time::timeout(write_within, put).await {
        Ok(Ok(())) => swap::swap(&store, &*recheck, &commit).await.err(),
        Ok(Err(WriteError::NotWritten(message))) => {
            // No file, so nothing to record and nothing left behind.
            return Err(IcebergError::ObjectStore(message).into());
        }
        Ok(Err(WriteError::MayExist(message))) => {
            Some(swap::refuse(&store, &commit, IcebergError::ObjectStore(message)).await)
        }
        Err(_) => Some(swap::refuse(&store, &commit, IcebergError::CommitDeadline).await),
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
    let bytes = files.read(base, MAX_FILE).await.map_err(|e| match e {
        ReadError::Store(message) => IcebergError::ObjectStore(message),
        e => defect(&format!("the stored metadata file `{base}`: {e}")),
    })?;
    tokio::task::spawn_blocking(move || {
        serde_json::from_slice(&bytes)
            .ok()
            .and_then(TableMetadata::from_value)
    })
    .await
    .map_err(|_| IcebergError::Store(sqlx::Error::WorkerCrashed))?
    .ok_or_else(|| {
        defect(&format!(
            "the stored metadata file `{base}` is no table metadata"
        ))
    })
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
