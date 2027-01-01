// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sample install (AO1-5): catalog `samples`, schema `tpch`, then each table of [`tpch::TABLES`] as a staged
//! create whose first commit adds one snapshot over the bundle's files. A table is the create path of
//! `create_table.rs` with two more updates (`add-snapshot`, `set-snapshot-ref main`), so it passes the same steps
//! 1 to 8 as any client's commit: the data files are copied under the table's folder and the manifests written
//! under its `metadata/` before the commit reads them in step 5.
//!
//! The caller is the person who clicked; the route checks they may create a catalog in the workspace. What was
//! made is returned so removal drops only that ([`Installed`]); the record of it is the store's `sample_installs`.
//!
//! A table's stage is kept once its run may have written under its folder (every failure after the stage's commit):
//! the row is already named in the record, so the retry's removal trashes it, and the trash's purge (or
//! housekeeping's removal of an expired stage) removes the row and then the folder. Deleting the row here would
//! leave the copied files in a folder no row names.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_api::Caller;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::iceberg::cap::Cap;
use crate::iceberg::commit::create::{self, NewTable};
use crate::iceberg::commit::route::{now_ms, prepare, run, staged_row};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::commit::updates::Update;
use crate::iceberg::error::IcebergError;
use crate::iceberg::routes::{IcebergState, open};
use crate::iceberg::store::{self, Writer};
use crate::samples::manifest_out::{self, DataFile};
use crate::samples::record;
use crate::samples::tpch::{self, Table};

/// The comment property, Iceberg's and Spark's `comment`.
const COMMENT: &str = "comment";
/// Iceberg's property naming each field id's Parquet column.
const NAME_MAPPING: &str = "schema.name-mapping.default";

/// One file of the bundle: its name in the bundle's folder of the table, its size and its row count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleFile {
    /// The file's name, `part-0.parquet` style: the copy keeps it under the table's `data/`.
    pub name: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its row count, from the file's Parquet footer.
    pub rows: u64,
}

/// A copy of one bundle file, create-only.
pub type CopyFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// The files shipped in the image (I6: no network); `platformd` implements it over the managed store.
pub trait SampleData: Send + Sync {
    /// The bundle's files of `table`, empty when the bundle has none.
    fn files(&self, table: &str) -> Vec<BundleFile>;
    /// Copies the bundle's `name` of `table` to the address `to`, under the table's `data/`.
    fn copy<'a>(&'a self, table: &'a str, name: &'a str, to: &'a str) -> CopyFuture<'a>;
}

/// What one install made, for its record and for removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Catalog `samples`.
    pub catalog_id: Uuid,
    /// Schema `tpch`.
    pub schema_id: Uuid,
    /// The tables, in [`tpch::TABLES`] order.
    pub table_ids: Vec<Uuid>,
}

/// Why an install stopped, with what it had made by then (removal's list).
#[derive(Debug)]
pub struct InstallFailed {
    /// The refusal or failure.
    pub error: IcebergError,
    /// What exists; `None` before the catalog was made.
    pub made: Option<Installed>,
}

/// Installs the sample into `workspace_id` as `caller`, for the operation `operation_id`: the workspace's
/// `sample_installs` row of that operation learns each object in the transaction that makes it
/// ([`record::made_catalog`], [`record::made_table`]), so an install stopped anywhere names all it may have left.
///
/// `kept` is what an earlier install made that its removal kept (a schema or catalog a person's table is in): the
/// catalog and the schema it names are used again while they are live, so a retry after a failure installs into
/// them instead of failing on their names.
///
/// # Errors
///
/// The first refusal or failure, with what was made before it ([`InstallFailed::made`]).
pub async fn install(
    state: &IcebergState,
    caller: &Caller,
    workspace_id: Uuid,
    operation_id: Uuid,
    data: &dyn SampleData,
    support_id: &str,
    kept: Option<&Installed>,
) -> Result<Installed, InstallFailed> {
    let writer = Writer {
        org_id: caller.org_id,
        workspace_id,
        principal: caller.principal_id,
    };
    let fail = |error: IcebergError, made: Option<Installed>| InstallFailed { error, made };
    let (catalog_id, schema_id) = catalog_and_schema(state, writer, operation_id, kept)
        .await
        .map_err(|e| fail(e, None))?;
    let mut made = Installed {
        catalog_id,
        schema_id,
        table_ids: Vec::with_capacity(tpch::TABLES.len()),
    };
    let prefix = format!("{workspace_id}.{catalog_id}");
    for table in tpch::TABLES {
        let made_by = (operation_id, support_id);
        match install_table(state, caller, &prefix, table, data, made_by).await {
            Ok(id) => made.table_ids.push(id),
            Err(error) => return Err(fail(error, Some(made))),
        }
    }
    Ok(made)
}

async fn catalog_and_schema(
    state: &IcebergState,
    writer: Writer,
    operation_id: Uuid,
    kept: Option<&Installed>,
) -> Result<(Uuid, Uuid), IcebergError> {
    let mut tx = state
        .store
        .workspace(writer.org_id, writer.workspace_id)
        .await?;
    let live = match kept {
        Some(k) => store::catalog_by_id(&mut tx, k.catalog_id).await?,
        None => None,
    };
    let catalog = match live {
        Some(catalog) => {
            store::lock_live_catalog(&mut tx, &catalog).await?;
            catalog
        }
        None => store::create_managed_catalog(&mut tx, writer, tpch::CATALOG).await?,
    };
    let found = match kept {
        Some(k) if k.catalog_id == catalog.id => {
            store::find_schema(&mut tx, catalog.id, tpch::SCHEMA)
                .await?
                .filter(|s| s.id == k.schema_id)
        }
        _ => None,
    };
    let schema = match found {
        Some(schema) => schema,
        None => {
            let properties = BTreeMap::from([(COMMENT.to_owned(), tpch::LABEL.to_owned())]);
            store::create_schema(&mut tx, writer, &catalog, tpch::SCHEMA, properties).await?
        }
    };
    record::made_catalog(
        &mut tx,
        writer.workspace_id,
        operation_id,
        catalog.id,
        schema.id,
    )
    .await?;
    tx.commit().await?;
    Ok((catalog.id, schema.id))
}

async fn install_table(
    state: &IcebergState,
    caller: &Caller,
    prefix: &str,
    table: &Table,
    data: &dyn SampleData,
    (operation_id, support_id): (Uuid, &str),
) -> Result<Uuid, IcebergError> {
    let bundle = data.files(table.name);
    if bundle.is_empty() {
        return Err(IcebergError::ObjectStore(format!(
            "the image's sample bundle has no files for `{}`",
            table.name
        )));
    }
    // `samples:install` is an entry of the route table: the frame's gate applied a token's cap before the
    // install was accepted, and the install runs as its holder.
    let mut scope = open(state, *caller, &Cap::default(), prefix).await?;
    let schema = scope.schema(tpch::SCHEMA).await?;
    let root = state
        .commits
        .managed_root(scope.writer.org_id, scope.writer.workspace_id);
    let stage = store::stage_table(
        &mut scope.tx,
        scope.writer,
        &scope.catalog,
        &schema,
        table.name,
        &root,
        None,
    )
    .await?;
    let row = staged_row(&schema, &stage);
    let workspace_id = scope.writer.workspace_id;
    let step = prepare(
        state,
        &mut scope,
        caller,
        &schema,
        row.clone(),
        Some(stage.clone()),
    )
    .await?;
    record::made_table(&mut scope.tx, workspace_id, operation_id, stage.id).await?;
    scope.tx.commit().await?;

    // From here on every failure keeps the stage (the module doc).
    let snapshot_id = new_snapshot_id();
    let files = copy_data(data, table, bundle, &stage.location).await?;
    let manifest_list = write_manifests(state, caller, &row, table, snapshot_id, &files).await?;
    let mut updates = creation(table, &stage.table_uuid.to_string(), &stage.location)?;
    updates.extend(snapshot_updates(snapshot_id, &manifest_list, &files)?);
    run(state, step, &[], &updates, Some(2), support_id)
        .await
        .map_err(|failed| failed.error)?;
    Ok(stage.id)
}

async fn copy_data(
    data: &dyn SampleData,
    table: &Table,
    bundle: Vec<BundleFile>,
    location: &str,
) -> Result<Vec<DataFile>, IcebergError> {
    let mut out = Vec::with_capacity(bundle.len());
    for file in bundle {
        let path = format!("{location}/data/{}", file.name);
        data.copy(table.name, &file.name, &path)
            .await
            .map_err(IcebergError::ObjectStore)?;
        out.push(DataFile {
            path,
            size: file.size,
            rows: file.rows,
        });
    }
    Ok(out)
}

/// Writes the manifest and the manifest list under the table's `metadata/`; answers the list's address.
async fn write_manifests(
    state: &IcebergState,
    caller: &Caller,
    row: &store::TableRow,
    table: &Table,
    snapshot_id: i64,
    files: &[DataFile],
) -> Result<String, IcebergError> {
    let put = state
        .commits
        .files(caller.org_id, &Committer::caller(caller, None), row);
    let metadata = format!("{}/metadata", row.location);
    let manifest_path = format!("{metadata}/{}-m0.avro", Uuid::new_v4());
    let manifest = manifest_out::manifest(&table.schema(), snapshot_id, files, sync());
    let length = u64::try_from(manifest.len()).unwrap_or(u64::MAX);
    put.put_new(&manifest_path, manifest)
        .await
        .map_err(|e| IcebergError::ObjectStore(e.to_string()))?;
    let list_path = format!("{metadata}/snap-{snapshot_id}-1-{}.avro", Uuid::new_v4());
    let list = manifest_out::manifest_list(&manifest_path, length, snapshot_id, files, sync());
    put.put_new(&list_path, list)
        .await
        .map_err(|e| IcebergError::ObjectStore(e.to_string()))?;
    Ok(list_path)
}

fn creation(table: &Table, table_uuid: &str, location: &str) -> Result<Vec<Update>, IcebergError> {
    let Value::Object(schema) = table.schema() else {
        return Err(IcebergError::BadRequest(
            "a sample schema is no object".to_owned(),
        ));
    };
    let properties = BTreeMap::from([
        (COMMENT.to_owned(), tpch::LABEL.to_owned()),
        (NAME_MAPPING.to_owned(), table.name_mapping()),
    ]);
    Ok(create::creation_updates(
        &NewTable {
            schema,
            spec: None,
            order: None,
            properties,
        },
        table_uuid,
        location,
    )?)
}

/// `add-snapshot` (an `append` of every file, schema 0) and `set-snapshot-ref main` to it.
fn snapshot_updates(
    snapshot_id: i64,
    manifest_list: &str,
    files: &[DataFile],
) -> Result<Vec<Update>, IcebergError> {
    let rows: u64 = files.iter().map(|f| f.rows).sum();
    let bytes: u64 = files.iter().map(|f| f.size).sum();
    let snapshot = json!({
        "action": "add-snapshot",
        "snapshot": {
            "snapshot-id": snapshot_id,
            "sequence-number": manifest_out::SEQUENCE,
            "timestamp-ms": now_ms(),
            "manifest-list": manifest_list,
            "schema-id": 0,
            "summary": {
                "operation": "append",
                "added-data-files": files.len().to_string(),
                "added-records": rows.to_string(),
                "added-files-size": bytes.to_string(),
                "total-data-files": files.len().to_string(),
                "total-records": rows.to_string(),
                "total-files-size": bytes.to_string(),
                "total-delete-files": "0",
                "total-position-deletes": "0",
                "total-equality-deletes": "0",
            },
        },
    });
    let main = json!({
        "action": "set-snapshot-ref",
        "ref-name": "main",
        "type": "branch",
        "snapshot-id": snapshot_id,
    });
    [snapshot, main]
        .into_iter()
        .map(|v| Update::from_value(v).map_err(IcebergError::from))
        .collect()
}

/// A positive snapshot id from a fresh UUID's high bits, as Iceberg's `SnapshotIdGenerator`.
fn new_snapshot_id() -> i64 {
    let (high, low) = Uuid::new_v4().as_u64_pair();
    i64::try_from((high ^ low) >> 1).unwrap_or(1)
}

fn sync() -> [u8; 16] {
    *Uuid::new_v4().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<DataFile> {
        vec![
            DataFile {
                path: "s3://b/t/data/part-0.parquet".to_owned(),
                size: 100,
                rows: 7,
            },
            DataFile {
                path: "s3://b/t/data/part-1.parquet".to_owned(),
                size: 50,
                rows: 3,
            },
        ]
    }

    #[test]
    fn snapshot_ids_are_positive() {
        for _ in 0..1000 {
            assert!(new_snapshot_id() >= 0);
        }
    }

    #[test]
    fn the_snapshot_updates_add_one_append_and_point_main_at_it() -> Result<(), IcebergError> {
        let updates = snapshot_updates(42, "s3://b/t/metadata/snap.avro", &files())?;
        assert_eq!(updates.len(), 2);
        let start = create::empty(2, &Uuid::nil().to_string(), "s3://b/t");
        let table =
            tpch::table("nation").ok_or_else(|| IcebergError::BadRequest("nation".into()))?;
        let mut all = creation(table, &Uuid::nil().to_string(), "s3://b/t")?;
        all.extend(updates);
        let applied = crate::iceberg::commit::updates::apply(&start, &all, now_ms())?;
        let metadata = create::finish(applied)?;
        let map = metadata.as_map();
        assert_eq!(map.get("current-snapshot-id"), Some(&json!(42)));
        let snapshot = &map["snapshots"][0];
        assert_eq!(snapshot["summary"]["operation"], json!("append"));
        assert_eq!(snapshot["summary"]["added-records"], json!("10"));
        assert_eq!(snapshot["summary"]["total-files-size"], json!("150"));
        assert_eq!(map["properties"][COMMENT], json!(tpch::LABEL));
        assert_eq!(map["properties"][NAME_MAPPING], json!(table.name_mapping()));
        assert_eq!(map["refs"]["main"]["snapshot-id"], json!(42));
        Ok(())
    }

    #[test]
    fn the_creation_keeps_the_sample_s_field_ids() -> Result<(), IcebergError> {
        for table in tpch::TABLES {
            let start = create::empty(2, &Uuid::nil().to_string(), "s3://b/t");
            let updates = creation(table, &Uuid::nil().to_string(), "s3://b/t")?;
            let metadata = create::finish(crate::iceberg::commit::updates::apply(
                &start, &updates, 1_000,
            )?)?;
            let schema = &metadata.as_map()["schemas"][0];
            assert_eq!(schema["fields"], table.schema()["fields"], "{}", table.name);
        }
        Ok(())
    }
}
