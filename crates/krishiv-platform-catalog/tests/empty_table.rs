// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The empty table the platform makes for a feature, against Postgres: its columns, owner and tags, the repeated step,
//! a name another table has, and the calls that make nothing.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::empty_table::{
    Column, EmptyTable, Member, PIPELINE_ID, PIPELINE_MEMBER, Place, create_empty_table,
};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::iceberg::store::{self, TableRow};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Sees everything, or all but the schemas; may do everything, or nothing.
#[derive(Debug, Clone, Copy)]
struct Open {
    may: bool,
    sees_schemas: bool,
}

impl View for Open {
    fn sees(&self, object: Object<'_>) -> bool {
        self.sees_schemas || !matches!(object, Object::Schema { .. })
    }
    fn may(&self, _: Verb, _: Object<'_>) -> bool {
        self.may
    }
    fn permission_version(&self) -> i64 {
        1
    }
}

impl Gate for Open {
    fn view<'a>(&'a self, _: &'a Caller, _: Uuid) -> ViewFuture<'a> {
        Box::pin(async move { Ok(Some(Box::new(*self) as Box<dyn View>)) })
    }

    fn policed<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
        _: Object<'a>,
    ) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn protected<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Object<'a>) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Files by address.
#[derive(Debug, Clone, Default)]
struct Memory {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    /// Every write fails.
    broken: bool,
    /// Every write is made, and its answer is lost.
    unanswered: bool,
    /// The recheck before the swap fails with a store error once a file was written.
    swap_fails: bool,
}

impl Recheck for Memory {
    fn flags<'a>(&'a self, _: &'a mut PgConnection, _: &'a [Uuid]) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async move {
            let written = self.files.lock().map_or(true, |files| !files.is_empty());
            if self.swap_fails && written {
                return Err(sqlx::Error::Protocol("the connection was lost".to_owned()));
            }
            Ok(AdmissionFlags::default())
        })
    }
    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
}

impl Files for Memory {
    fn read<'a>(&'a self, path: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            let files = self
                .files
                .lock()
                .map_err(|e| ReadError::Store(e.to_string()))?;
            files.get(path).cloned().ok_or(ReadError::Missing)
        })
    }
}

impl TableFiles for Memory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            if self.broken {
                return Err(WriteError::NotWritten("the store refused".to_owned()));
            }
            let mut files = self
                .files
                .lock()
                .map_err(|e| WriteError::NotWritten(e.to_string()))?;
            files.insert(path.to_owned(), bytes);
            if self.unanswered {
                return Err(WriteError::MayExist("the answer was lost".to_owned()));
            }
            Ok(())
        })
    }
}

impl Commits for Memory {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(self.clone())
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async move {
            Ok(CommitFacts {
                facts: TableFacts::default(),
                writer: Writer::Client,
            })
        })
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(self.clone())
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        "s3://root/".to_owned()
    }
}

struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    catalog: Uuid,
    owner: Caller,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let owner = Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        };
        let writer = store::Writer {
            org_id: org,
            workspace_id: ws,
            principal: owner.principal_id,
        };
        let mut tx = db.store.workspace(org, ws).await?;
        let catalog = store::create_managed_catalog(&mut tx, writer, "main").await?;
        store::create_schema(&mut tx, writer, &catalog, "sales", BTreeMap::new()).await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            catalog: catalog.id,
            owner,
        })
    }

    /// The files the refused commits name.
    async fn refused(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let files = sqlx::query_scalar("SELECT metadata_location FROM refused_commits ORDER BY 1")
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(files)
    }

    async fn make(
        &self,
        memory: &Memory,
        name: &str,
        columns: Vec<Column>,
        member_of: Option<Member>,
    ) -> Result<EmptyTable, IcebergError> {
        let gate = Open {
            may: true,
            sees_schemas: true,
        };
        self.make_as(gate, memory, name, columns, member_of).await
    }

    async fn make_as(
        &self,
        gate: Open,
        memory: &Memory,
        name: &str,
        columns: Vec<Column>,
        member_of: Option<Member>,
    ) -> Result<EmptyTable, IcebergError> {
        let state = IcebergState::new(
            self.db.store.clone(),
            Arc::new(gate),
            Arc::new(memory.clone()),
        );
        let at = Place {
            workspace_id: self.ws,
            catalog_id: self.catalog,
            schema: "sales".to_owned(),
            name: name.to_owned(),
        };
        create_empty_table(&state, self.owner, at, columns, member_of, "s1").await
    }

    /// `(id, owner, state, metadata_location)` of every table row.
    async fn tables(&self) -> Result<Vec<(Uuid, Uuid, String, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT o.id, o.owner_id, o.state, t.metadata_location FROM objects o \
             JOIN tables t ON t.object_id = o.id ORDER BY o.name_key",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// The metadata of the only table.
    async fn metadata(&self, memory: &Memory) -> Result<Value, Box<dyn Error>> {
        let tables = self.tables().await?;
        let [(_, _, _, Some(at))] = tables.as_slice() else {
            return Err(format!("not one live table: {tables:?}").into());
        };
        let files = memory.files.lock().map_err(|e| e.to_string())?;
        Ok(serde_json::from_slice(files.get(at).ok_or("no file")?)?)
    }
}

fn columns() -> Vec<Column> {
    vec![
        Column {
            name: "id".to_owned(),
            data_type: json!("long"),
            doc: Some("The order".to_owned()),
        },
        Column {
            name: "lines".to_owned(),
            data_type: json!({"type": "list", "element-required": true, "element": {
                "type": "struct", "fields": [{"name": "sku", "required": true, "type": "string"}],
            }}),
            doc: None,
        },
        Column {
            name: "notes".to_owned(),
            data_type: json!({"type": "map", "key": "string", "value": "string", "value-required": true}),
            doc: None,
        },
    ]
}

fn member(pipeline: u128, name: &str) -> Member {
    Member {
        pipeline_id: Uuid::from_u128(pipeline),
        member: name.to_owned(),
    }
}

/// Every `required`, `element-required` and `value-required` mark in a schema.
fn required_marks(value: &Value, found: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key == "required" || key.ends_with("-required") {
                    found.push(inner.clone());
                }
                required_marks(inner, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|i| required_marks(i, found)),
        _ => {}
    }
}

#[tokio::test]
async fn a_pipelines_table_is_empty_nullable_tagged_and_its_owners() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let made = w
        .make(&memory, "orders", columns(), Some(member(7, "orders")))
        .await?;
    assert!(made.made);
    let tables = w.tables().await?;
    assert_eq!(tables.len(), 1);
    assert_eq!(
        (tables[0].0, tables[0].1, tables[0].2.as_str()),
        (made.id, w.owner.principal_id, "live")
    );
    let metadata = w.metadata(&memory).await?;
    assert_eq!(metadata["location"], made.location.as_str());
    assert_eq!(metadata["current-snapshot-id"], -1);
    let schema = &metadata["schemas"][0];
    assert_eq!(schema["fields"][0]["doc"], "The order");
    assert_eq!(schema["fields"][2]["name"], "notes");
    let mut marks = Vec::new();
    required_marks(schema, &mut marks);
    assert_eq!(
        marks,
        vec![json!(false); 6],
        "three columns, an element, its field and a map's value"
    );
    let properties = &metadata["properties"];
    assert_eq!(properties[PIPELINE_ID], Uuid::from_u128(7).to_string());
    assert_eq!(properties[PIPELINE_MEMBER], "orders");
    Ok(())
}

#[tokio::test]
async fn the_step_repeated_finds_its_table_and_changes_nothing() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let first = w
        .make(&memory, "orders", columns(), Some(member(7, "orders")))
        .await?;
    let before = w.tables().await?;
    let again = w
        .make(&memory, "ORDERS", Vec::new(), Some(member(7, "orders")))
        .await?;
    assert_eq!(
        again,
        EmptyTable {
            made: false,
            ..first
        }
    );
    assert_eq!(w.tables().await?, before);
    Ok(())
}

#[tokio::test]
async fn another_table_keeps_its_name() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    // An ingest's table: no tags.
    w.make(&memory, "orders", columns(), None).await?;
    let properties = w.metadata(&memory).await?["properties"].clone();
    assert_eq!(properties.get(PIPELINE_ID), None);
    assert_eq!(properties.get(PIPELINE_MEMBER), None);
    w.make(&memory, "clean", columns(), Some(member(7, "clean")))
        .await?;
    let before = w.tables().await?;
    for (name, asked) in [
        ("orders", None),
        ("orders", Some(member(7, "orders"))),
        ("clean", None),
        ("clean", Some(member(8, "clean"))),
        ("clean", Some(member(7, "other"))),
    ] {
        let answer = w.make(&memory, name, columns(), asked.clone()).await;
        assert!(
            matches!(&answer, Err(IcebergError::TableExists(n)) if *n == format!("sales.{name}")),
            "{asked:?}: {answer:?}"
        );
    }
    assert_eq!(w.tables().await?, before);
    Ok(())
}

#[tokio::test]
async fn a_table_of_another_owner_with_the_same_tags_is_not_taken_over() -> TestResult {
    let mut w = Ws::new().await?;
    let memory = Memory::default();
    let asked = Some(member(7, "orders"));
    w.make(&memory, "orders", columns(), asked.clone()).await?;
    let before = w.tables().await?;
    w.owner.principal_id = Uuid::new_v4();
    let answer = w.make(&memory, "orders", columns(), asked).await;
    assert!(
        matches!(&answer, Err(IcebergError::TableExists(n)) if n == "sales.orders"),
        "{answer:?}"
    );
    assert_eq!(w.tables().await?, before);
    Ok(())
}

#[tokio::test]
async fn two_steps_at_once_make_one_table() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let asked = Some(member(7, "orders"));
    let (a, b) = tokio::join!(
        w.make(&memory, "orders", columns(), asked.clone()),
        w.make(&memory, "orders", columns(), asked.clone()),
    );
    let mut made = Vec::new();
    for answer in [a, b] {
        match answer {
            Ok(table) if table.made => made.push(table.id),
            Ok(_) | Err(IcebergError::TableExists(_)) => {}
            Err(other) => return Err(other.into()),
        }
    }
    let tables = w.tables().await?;
    let ids: Vec<Uuid> = tables.iter().map(|(id, ..)| *id).collect();
    assert_eq!(ids, made, "{tables:?}");
    let again = w.make(&memory, "orders", columns(), asked).await?;
    assert!(!again.made);
    assert_eq!(vec![again.id], made);
    Ok(())
}

#[tokio::test]
async fn a_failed_first_commit_frees_the_name() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        broken: true,
        ..Memory::default()
    };
    let asked = Some(member(7, "orders"));
    let failed = w.make(&broken, "orders", columns(), asked.clone()).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(w.tables().await?, vec![]);
    let made = w
        .make(&Memory::default(), "orders", columns(), asked)
        .await?;
    assert!(made.made);
    Ok(())
}

#[tokio::test]
async fn a_first_commit_that_records_its_file_frees_the_name() -> TestResult {
    let w = Ws::new().await?;
    let unanswered = Memory {
        unanswered: true,
        ..Memory::default()
    };
    let asked = Some(member(7, "orders"));
    let failed = w
        .make(&unanswered, "orders", columns(), asked.clone())
        .await;
    assert!(failed.is_err(), "{failed:?}");
    let left: Vec<String> = unanswered
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .keys()
        .cloned()
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(w.refused().await?, left);
    assert_eq!(w.tables().await?, vec![]);
    let made = w
        .make(&Memory::default(), "orders", columns(), asked)
        .await?;
    assert!(made.made);
    Ok(())
}

#[tokio::test]
async fn a_first_commit_that_leaves_an_unrecorded_file_keeps_the_name() -> TestResult {
    let w = Ws::new().await?;
    let failing = Memory {
        swap_fails: true,
        ..Memory::default()
    };
    let asked = Some(member(7, "orders"));
    let failed = w.make(&failing, "orders", columns(), asked.clone()).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(failing.files.lock().map_err(|e| e.to_string())?.len(), 1);
    // Nothing names the file, so the stage stays for housekeeping to find it.
    assert_eq!(w.refused().await?, Vec::<String>::new());
    let before = w.tables().await?;
    let states: Vec<&str> = before
        .iter()
        .map(|(_, _, state, _)| state.as_str())
        .collect();
    assert_eq!(states, ["staged"]);
    // The repeated step neither takes the stage for its table nor makes a second one.
    let again = w.make(&Memory::default(), "orders", columns(), asked).await;
    assert!(
        matches!(&again, Err(IcebergError::TableExists(n)) if n == "sales.orders"),
        "{again:?}"
    );
    assert_eq!(w.tables().await?, before);
    Ok(())
}

#[tokio::test]
async fn an_owner_without_the_right_and_a_type_that_cannot_be_read_make_nothing() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let gate = Open {
        may: false,
        sees_schemas: true,
    };
    let refused = w.make_as(gate, &memory, "orders", columns(), None).await;
    assert!(refused.is_err(), "{refused:?}");
    let bad = Column {
        name: "c".to_owned(),
        data_type: json!({"type": "set"}),
        doc: None,
    };
    let unread = w.make(&memory, "orders", vec![bad], None).await;
    assert!(
        matches!(unread, Err(IcebergError::BadRequest(_))),
        "{unread:?}"
    );
    assert_eq!(w.tables().await?, vec![]);
    Ok(())
}

#[tokio::test]
async fn a_schema_hidden_from_the_owner_is_not_found_and_leaves_a_record() -> TestResult {
    let w = Ws::new().await?;
    let gate = Open {
        may: true,
        sees_schemas: false,
    };
    let memory = Memory::default();
    let hidden = w.make_as(gate, &memory, "orders", columns(), None).await;
    assert!(
        matches!(hidden, Err(IcebergError::NoSuchNamespace(_))),
        "{hidden:?}"
    );
    assert_eq!(w.tables().await?, vec![]);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT action, outcome, object_kind FROM audit_records")
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(
        records,
        [(
            "object.create".to_owned(),
            "denied".to_owned(),
            Some("schema".to_owned())
        )]
    );
    Ok(())
}
