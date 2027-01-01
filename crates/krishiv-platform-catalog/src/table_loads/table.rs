// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The table of a load: its checks as the caller, the empty table a `create` makes, the drop of that table when
//! nothing was loaded, and whether a load's key is in the table's history.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use krishiv_platform_api::Caller;
use krishiv_platform_api::operation::{self, Scope as OperationScope};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, TableId};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::iceberg::address::CatalogRef;
use crate::iceberg::cap::{Cap, Sent};
use crate::iceberg::commit::create::{self, NewTable};
use crate::iceberg::commit::route::{prepare, read_for_work, read_history, run, staged_row};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::create_table::unstage;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Object, Verb};
use crate::iceberg::routes::{Asked, IcebergState, Scope, open};
use crate::iceberg::store::{self, SchemaRow};
use crate::iceberg::trace::{self, Act, Subject};
use crate::table_loads::request::{Column, Destination};
use crate::trash::Level;

/// The work's name, for the log of what it does as the platform.
pub(super) const WORK: &str = "catalog.table_load";

/// The snapshot summary's entry that holds a load's key.
pub(super) const KEY: &str = "krishiv.idempotency-key";

/// How long one read of a table's metadata may take.
pub(super) const READ_TIME: Duration = Duration::from_secs(30);

/// The Iceberg format version of a table made here.
const FORMAT_VERSION: u8 = 2;

/// A table a load writes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Loaded {
    pub(super) id: Uuid,
    /// The catalog, schema and table names as stored.
    pub(super) names: [String; 3],
}

impl Loaded {
    pub(super) fn wire_id(&self) -> String {
        TableId::from_uuid(self.id).to_string()
    }
}

/// An empty table a load made, and the metadata file its create wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Made {
    pub(super) table: Loaded,
    pub(super) metadata: String,
}

/// What became of the empty table of a `create` that loaded nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dropped {
    /// It is gone.
    Yes,
    /// Somebody committed to it, moved it or renamed it: it stays.
    Changed,
    /// It was not there any more.
    Gone,
}

/// Whether a load's key is in a table's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    /// A snapshot has it: the load's rows are in the table.
    Here,
    /// Every snapshot since the load began is there, and none has it.
    Absent,
    /// No snapshot has it, and some may be missing, or the metadata could not be read.
    Unsure,
}

/// The caller's call on the catalog and the schema of `to`.
async fn place(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    workspace_id: Uuid,
    to: &Destination,
) -> Result<(Scope, SchemaRow), IcebergError> {
    let absent = || IcebergError::NoSuchWarehouse(to.catalog.name.clone());
    let mut tx = state.store.workspace(caller.org_id, workspace_id).await?;
    let found =
        store::resolve_catalog(&mut tx, &CatalogRef::Named(to.catalog.name.clone())).await?;
    tx.rollback().await?;
    let catalog = found.ok_or_else(absent)?;
    let mut scope = open(
        state,
        caller,
        cap,
        &format!("{workspace_id}.{}", catalog.id),
    )
    .await
    .map_err(|e| match e {
        // The prefix is ids; the caller asked by name.
        IcebergError::NoSuchWarehouse(_) => absent(),
        e => e,
    })?;
    let schema = scope.schema(&to.schema.name).await?;
    Ok((scope, schema))
}

fn names(scope: &Scope, schema: &SchemaRow, table: &str) -> [String; 3] {
    [
        scope.catalog.name.clone(),
        schema.name.clone(),
        table.to_owned(),
    ]
}

/// The place of a table to make, when the caller may make one there.
async fn place_to_create(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    workspace_id: Uuid,
    to: &Destination,
    support_id: &str,
) -> Result<(Scope, SchemaRow), IcebergError> {
    let (scope, schema) = place(state, caller, cap, workspace_id, to).await?;
    let verb = Verb::Create(Kind::Table);
    let object = Object::Schema {
        catalog: &scope.catalog,
        schema: &schema,
    };
    if let Err(no) = scope.require(verb, object, "creating a table here") {
        let asked = Asked {
            act: Act::CreateTable,
            verb,
            subject: Subject::schema(&scope.catalog, &schema),
        };
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    if scope.catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    if scope.catalog.kind != "managed" {
        return Err(IcebergError::NotOffered(
            "creating a table in a catalog that is not managed",
        ));
    }
    Ok((scope, schema))
}

/// Whether the caller may create the table `to` now: the answer names its place, and nothing is made.
pub(super) async fn may_create(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    workspace_id: Uuid,
    to: &Destination,
    support_id: &str,
) -> Result<[String; 3], IcebergError> {
    let (mut scope, schema) =
        place_to_create(state, caller, cap, workspace_id, to, support_id).await?;
    if store::find_table(&mut scope.tx, schema.id, &to.table.name)
        .await?
        .is_some()
    {
        return Err(IcebergError::TableExists(to.table.name.clone()));
    }
    let names = names(&scope, &schema, &to.table.name);
    scope.tx.rollback().await?;
    Ok(names)
}

/// The table `to`, when the caller may write to it now.
pub(super) async fn may_append(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    workspace_id: Uuid,
    to: &Destination,
    support_id: &str,
) -> Result<Loaded, IcebergError> {
    let (mut scope, schema) = place(state, caller, cap, workspace_id, to).await?;
    let table = scope.table(&schema, &to.table.name).await?;
    let object = Object::Table {
        catalog: &scope.catalog,
        schema: &schema,
        table: &table,
    };
    let asked = Asked {
        act: Act::CommitTable,
        verb: Verb::Write,
        subject: Subject::table(&scope.catalog, &schema, &table),
    };
    if let Err(no) = scope.require(Verb::Write, object, "writing to this table") {
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    // The engine commits as the caller, and that commit is refused where a policy applies to their reads.
    scope = scope
        .unpoliced(state, &caller, support_id, &asked, (&schema, &table))
        .await?;
    if scope.catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let names = names(&scope, &schema, &table.name);
    scope.tx.rollback().await?;
    Ok(Loaded {
        id: table.id,
        names,
    })
}

/// Makes the empty table `to` as the caller. The operation's progress, when the load has one, names it in the
/// transaction that stages it, so a run that stops here is one the start's recovery can clean up after.
pub(super) async fn create(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    (workspace_id, operation_id): (Uuid, Option<Uuid>),
    to: &Destination,
    support_id: &str,
) -> Result<Made, ApiError> {
    let (mut scope, schema) = place_to_create(state, caller, cap, workspace_id, to, support_id)
        .await
        .map_err(api_error)?;
    let root = state
        .commits
        .managed_root(scope.writer.org_id, scope.writer.workspace_id);
    let stage = store::stage_table(
        &mut scope.tx,
        scope.writer,
        &scope.catalog,
        &schema,
        &to.table.name,
        &root,
    )
    .await
    .map_err(api_error)?;
    let updates = create::creation_updates(
        &NewTable {
            schema: iceberg_schema(&to.columns),
            spec: None,
            order: None,
            properties: BTreeMap::new(),
        },
        &stage.table_uuid.to_string(),
        &stage.location,
    )
    .map_err(|e| api_error(e.into()))?;
    let table = Loaded {
        id: stage.id,
        names: names(&scope, &schema, &stage.name),
    };
    let row = staged_row(&schema, &stage);
    let step = prepare(state, &mut scope, &caller, &schema, row, Some(stage))
        .await
        .map_err(api_error)?;
    if let Some(operation_id) = operation_id {
        operation::report(
            &mut scope.tx,
            OperationScope::Workspace(workspace_id),
            OperationId::from_uuid(operation_id),
            Some(&json!({"step": "create_table", "table": table.wire_id(), "names": table.names})),
        )
        .await?;
    }
    scope.tx.commit().await.map_err(|e| api_error(e.into()))?;
    match run(
        state,
        step,
        &[],
        &updates,
        Some(FORMAT_VERSION.into()),
        support_id,
    )
    .await
    {
        Ok((metadata, _)) => Ok(Made { table, metadata }),
        Err(failed) => {
            if !failed.unrecorded_file {
                unstage(state, &caller, workspace_id, table.id).await;
            }
            Err(api_error(failed.error))
        }
    }
}

/// The columns as an Iceberg schema: all optional, numbered from 1.
fn iceberg_schema(columns: &[Column]) -> Map<String, Value> {
    let fields: Vec<Value> = (1_u32..)
        .zip(columns)
        .map(|(id, c)| json!({"id": id, "name": c.name, "required": false, "type": c.column_type.iceberg()}))
        .collect();
    Map::from_iter([
        ("type".to_owned(), "struct".into()),
        ("schema-id".to_owned(), 0.into()),
        ("fields".to_owned(), fields.into()),
    ])
}

/// Removes the table a load made when its metadata file is still `made.metadata` and its name is the load's: nobody
/// has committed to it or taken it over. The row goes for good, not to the trash, where a table nobody ever saw filled
/// would be noise. Its folder stays.
///
/// The locks are the commit's own ([`crate::iceberg::commit::swap`]) in its order, so a commit is wholly before this
/// (the table stays) or wholly after it (the commit finds no table).
pub(super) async fn drop_unused(
    state: &IcebergState,
    (org_id, workspace_id): (Uuid, Uuid),
    made: &Made,
    support_id: &str,
) -> Result<Dropped, IcebergError> {
    let id = made.table.id;
    let mut tx = state.store.workspace(org_id, workspace_id).await?;
    sqlx::query("SELECT id FROM workspaces WHERE id = $1 FOR SHARE")
        .bind(workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
    let schema: Option<Uuid> = sqlx::query_scalar(
        "SELECT schema_id FROM objects WHERE id = $1 AND kind = 'table' AND state = 'live' \
         AND deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(schema) = schema else {
        return Ok(Dropped::Gone);
    };
    sqlx::query("SELECT id FROM schemas WHERE id = $1 FOR SHARE")
        .bind(schema)
        .fetch_optional(&mut *tx)
        .await?;
    let locked: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT schema_id, name FROM objects WHERE id = $1 AND state = 'live' AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    match locked {
        None => return Ok(Dropped::Gone),
        Some((now, name)) if now != schema || name != made.table.names[2] => {
            return Ok(Dropped::Changed);
        }
        Some(_) => {}
    }
    let at: Option<Option<String>> =
        sqlx::query_scalar("SELECT metadata_location FROM tables WHERE object_id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if at.flatten().as_deref() != Some(made.metadata.as_str()) {
        return Ok(Dropped::Changed);
    }
    let version: i64 =
        sqlx::query_scalar("DELETE FROM objects WHERE id = $1 RETURNING version + 1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    state
        .trash
        .run_hooks(&mut tx, org_id, workspace_id, Level::Object, &[id])
        .await?;
    trace::done_by(
        &mut tx,
        workspace_id,
        (&Committer::Work(WORK), &Sent::default(), support_id),
        Act::DropTable,
        &Subject::table_named(id, &made.table.names.join(".")),
        version,
        &[("in_trash", false.into())],
    )
    .await?;
    tx.commit().await?;
    Ok(Dropped::Yes)
}

/// The last sequence number of a table, for [`look`] later; `None` when its metadata names none (format version 1),
/// cannot be read or is not there.
pub(super) async fn last_sequence(
    state: &IcebergState,
    of: (Uuid, Uuid),
    table: Uuid,
) -> Result<Option<i64>, IcebergError> {
    let read = read_for_work(state, of, WORK, table, None, READ_TIME).await?;
    Ok(read
        .and_then(|(_, metadata)| metadata.ok())
        .and_then(|m| sequence(m.as_map())))
}

/// Whether the load `key` is in the table's history. `after` is the table's last sequence number before the load.
pub(super) async fn look(
    state: &IcebergState,
    of: (Uuid, Uuid),
    table: Uuid,
    key: &str,
    after: Option<i64>,
) -> Look {
    // A deleted workspace's table is read too: the load may have been committed before the delete.
    match read_history(state, of, WORK, table, READ_TIME).await {
        Ok(Some(Ok(metadata))) => history(metadata.as_map(), key, after),
        _ => Look::Unsure,
    }
}

/// The metadata file of a table that has never held a snapshot nor taken a second commit; `None` for any other.
pub(super) async fn untouched(
    state: &IcebergState,
    of: (Uuid, Uuid),
    table: Uuid,
) -> Result<Option<String>, IcebergError> {
    let read = read_for_work(state, of, WORK, table, None, READ_TIME).await?;
    Ok(read.and_then(|(at, metadata)| {
        let metadata = metadata.ok()?;
        let empty = |name: &str| {
            metadata
                .as_map()
                .get(name)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        };
        (empty("snapshots") && empty("metadata-log")).then_some(at)
    }))
}

fn sequence(metadata: &Map<String, Value>) -> Option<i64> {
    metadata.get("last-sequence-number")?.as_i64()
}

fn history(metadata: &Map<String, Value>, key: &str, after: Option<i64>) -> Look {
    let snapshots = metadata
        .get("snapshots")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if snapshots.iter().any(|s| {
        s.pointer("/summary")
            .and_then(|v| v.get(KEY))
            .and_then(Value::as_str)
            == Some(key)
    }) {
        return Look::Here;
    }
    let (Some(after), Some(last)) = (after, sequence(metadata)) else {
        return Look::Unsure;
    };
    let since: BTreeSet<i64> = snapshots
        .iter()
        .filter_map(|s| s.get("sequence-number")?.as_i64())
        .filter(|n| (after + 1..=last).contains(n))
        .collect();
    if i64::try_from(since.len()).ok() == last.checked_sub(after) {
        Look::Absent
    } else {
        Look::Unsure
    }
}

/// A catalog refusal as the platform's API answers it.
pub(crate) fn api_error(error: IcebergError) -> ApiError {
    let code = match error.status() {
        400 | 422 | 501 => ErrorCode::InvalidRequest,
        401 => ErrorCode::Unauthenticated,
        403 => ErrorCode::PermissionDenied,
        404 => ErrorCode::NotFound,
        409 => ErrorCode::Conflict,
        _ => ErrorCode::Internal,
    };
    match error {
        IcebergError::Store(e) => internal(krishiv_platform_api::store_cause(&e.into())),
        IcebergError::Transaction(e) => internal(krishiv_platform_api::store_cause(&e)),
        IcebergError::NoSuchWarehouse(name) => {
            ApiError::new(code, format!("The catalog `{name}` does not exist."))
        }
        // The storage's own words are for the log only.
        IcebergError::ObjectStore(e) => {
            ApiError::new(code, IcebergError::ObjectStore(String::new()).to_string())
                .with_cause(Cause::new("the table's storage: ").plain(&e))
        }
        e => ApiError::new(code, e.to_string()),
    }
}

/// A failure whose cause is only for the log.
pub(crate) fn internal(cause: Cause) -> ApiError {
    ApiError::new(ErrorCode::Internal, "The server failed to answer.").with_cause(cause)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(last: i64, snapshots: &[(i64, Option<&str>)]) -> Map<String, Value> {
        let snapshots: Vec<Value> = snapshots
            .iter()
            .map(|(n, key)| json!({"sequence-number": n, "summary": {KEY: key}}))
            .collect();
        Map::from_iter([
            ("last-sequence-number".to_owned(), last.into()),
            ("snapshots".to_owned(), snapshots.into()),
        ])
    }

    #[test]
    fn a_key_in_any_snapshot_is_a_load_that_happened() {
        let m = metadata(9, &[(2, Some("k")), (9, None)]);
        assert_eq!(history(&m, "k", None), Look::Here);
        assert_eq!(history(&m, "k", Some(1)), Look::Here);
    }

    #[test]
    fn no_key_is_proof_only_when_every_snapshot_since_is_there() {
        let m = metadata(4, &[(1, None), (3, None), (4, Some("other"))]);
        assert_eq!(history(&m, "k", Some(2)), Look::Absent);
        assert_eq!(history(&m, "k", Some(4)), Look::Absent);
        // Snapshot 2 has expired: it may have been the load's.
        assert_eq!(history(&m, "k", Some(1)), Look::Unsure);
        assert_eq!(history(&m, "k", None), Look::Unsure);
        // A table behind where the load began is not the history the load saw.
        assert_eq!(history(&m, "k", Some(7)), Look::Unsure);
        assert_eq!(history(&Map::new(), "k", Some(0)), Look::Unsure);
    }

    #[test]
    fn a_storage_failure_keeps_its_words_out_of_the_answer() {
        let e = api_error(IcebergError::ObjectStore("s3://bucket/secret".to_owned()));
        assert_eq!(e.code(), ErrorCode::Conflict);
        assert!(!e.message().contains("secret"), "{}", e.message());
        let e = api_error(IcebergError::Store(sqlx::Error::WorkerCrashed));
        assert_eq!(e.code(), ErrorCode::Internal);
        assert_eq!(
            api_error(IcebergError::NotOffered("x")).code(),
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            api_error(IcebergError::NoSuchTable("t".to_owned())).code(),
            ErrorCode::NotFound
        );
    }
}
