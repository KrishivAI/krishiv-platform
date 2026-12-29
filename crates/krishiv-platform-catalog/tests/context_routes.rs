// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The context item routes and what the tools read of the items, on a real Postgres, with a fixed gate standing in
//! for the decision function.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::reads::Asked;
use krishiv_platform_catalog::context::routes::{entries, mount_context};
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, TableId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Every object is seen and may be read, but for the tables named here.
#[derive(Debug, Clone, Default)]
struct Hides(BTreeSet<String>);

impl View for Hides {
    fn sees(&self, object: Object<'_>) -> bool {
        !matches!(object, Object::Table { table, .. } if self.0.contains(&table.name))
    }

    fn may(&self, _: Verb, object: Object<'_>) -> bool {
        self.sees(object)
    }

    fn permission_version(&self) -> i64 {
        0
    }
}

impl Gate for Hides {
    fn view<'a>(&'a self, _: &'a Caller, _: Uuid) -> ViewFuture<'a> {
        let view = Box::new(self.clone()) as Box<dyn View>;
        Box::pin(async move { Ok(Some(view)) })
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

/// Whether the caller is an admin of the workspace.
#[derive(Debug, Clone, Copy)]
struct Admin(bool);

impl HoldsCheck for Admin {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move { Ok(self.0) })
    }
}

/// The routes' own rights are the access layer's, tested with the program that mounts them.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move { Ok(()) })
    }
}

/// Every table has the same metadata file, with the columns `id` and `customer_id`. Nothing is committed here.
#[derive(Debug, Clone, Copy)]
struct OneSchema;

const NO_COMMIT: &str = "this test commits nothing";

impl Recheck for OneSchema {
    fn flags<'a>(&'a self, _: &'a mut PgConnection, _: &'a [Uuid]) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async { Err(sqlx::Error::Protocol(NO_COMMIT.to_owned())) })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl Files for OneSchema {
    fn read<'a>(&'a self, _: &'a str, _: u64) -> ReadFuture<'a> {
        let metadata = json!({
            "format-version": 2, "table-uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1", "location": "s3://b/t",
            "last-sequence-number": 0, "last-updated-ms": 1000, "last-column-id": 2, "current-schema-id": 1,
            "schemas": [
                {"type": "struct", "schema-id": 0, "fields": [
                    {"id": 1, "name": "old", "required": false, "type": "long"}]},
                {"type": "struct", "schema-id": 1, "fields": [
                    {"id": 1, "name": "id", "required": true, "type": "long", "doc": "The order's number."},
                    {"id": 2, "name": "customer_id", "required": false, "type": "string"}]}],
            "default-spec-id": 0, "partition-specs": [{"spec-id": 0, "fields": []}], "last-partition-id": 999,
            "default-sort-order-id": 0, "sort-orders": [{"order-id": 0, "fields": []}], "properties": {}
        });
        Box::pin(async move { Ok(metadata.to_string().into_bytes()) })
    }
}

impl TableFiles for OneSchema {
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async { Err(WriteError::NotWritten(NO_COMMIT.to_owned())) })
    }
}

impl Commits for OneSchema {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(OneSchema)
    }

    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async { Err(sqlx::Error::Protocol(NO_COMMIT.to_owned())) })
    }

    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(OneSchema)
    }

    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        "s3://b/".to_owned()
    }
}

/// A workspace with the tables `main.sales.orders` and `main.sales.customers`.
struct Ws {
    db: TestDb,
    ws: Uuid,
    caller: Caller,
    orders: String,
    customers: String,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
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

        let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, $3, 'main', 'main', 'managed', 'workspace', $4, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(catalog)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'sales', 'sales', $5, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(schema)
        .bind(catalog)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        let mut tables = Vec::new();
        for name in ["orders", "customers"] {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                 owner_id, created_by, state) VALUES ($1, $2, $3, $4, 'table', 'relation', $5, $5, $6, $6, 'live')",
            )
            .bind(org)
            .bind(ws)
            .bind(id)
            .bind(schema)
            .bind(name)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
                 created_by) VALUES ($1, $2, $3, 'iceberg', 's3://b/' || $3::text, \
                 's3://b/' || $3::text || '/m.json', true, $4)",
            )
            .bind(org)
            .bind(ws)
            .bind(id)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            tables.push(TableId::from_uuid(id).to_string());
        }
        tx.commit().await?;
        let [orders, customers] = <[String; 2]>::try_from(tables).map_err(|t| format!("{t:?}"))?;
        Ok(Self {
            db,
            ws,
            caller: Caller {
                org_id: org,
                principal_id: owner,
            },
            orders,
            customers,
        })
    }

    fn items(&self, admin: bool, hidden: &[&str]) -> ContextItems {
        let hides = Hides(hidden.iter().map(|name| (*name).to_owned()).collect());
        let catalog =
            IcebergState::new(self.db.store.clone(), Arc::new(hides), Arc::new(OneSchema));
        ContextItems::new(catalog, Arc::new(Admin(admin)))
    }

    /// The router with the caller signed in, an admin or not, who does not see the tables in `hidden`.
    fn app(&self, admin: bool, hidden: &[&str]) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(self.caller));
        Ok(
            mount_context(router, &self.items(admin, hidden))?
                .finish((), FrameConfig::default())?,
        )
    }

    fn path(&self) -> String {
        format!("/api/v1/w/{}/context", WorkspaceId::from_uuid(self.ws))
    }

    /// Creates an item and answers it.
    async fn create(&self, app: &Router, item: &Value) -> Result<Value, Box<dyn Error>> {
        let got = call(app, Method::POST, &self.path(), None, Some(item)).await?;
        if got.status != StatusCode::CREATED {
            return Err(format!("{}: {}", got.status, got.body).into());
        }
        Ok(got.body)
    }

    fn join(&self) -> Value {
        json!({"name": "orders to customers", "source": "the data team", "published": true, "document": {
            "kind": "relationship", "from": {"table": self.orders, "columns": ["customer_id"]},
            "to": {"table": self.customers, "columns": ["id"]}, "role": "buyer"}})
    }

    async fn count(&self, query: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.caller.org_id, self.ws).await?;
        let count = sqlx::query_scalar(query).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        Ok(count)
    }
}

fn term(name: &str, published: bool, tables: &[&str]) -> Value {
    json!({"name": name, "source": "the data team", "published": published, "tables": tables,
        "document": {"kind": "term", "definition": format!("What {name} means."), "synonyms": ["attrition"]}})
}

struct Got {
    status: StatusCode,
    tag: Option<String>,
    location: Option<String>,
    body: Value,
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    if_match: Option<&str>,
    body: Option<&Value>,
) -> Result<Got, Box<dyn Error>> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(tag) = if_match {
        request = request.header("if-match", tag);
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let response = app.clone().oneshot(request.body(body)?).await?;
    let header = |name: &str| {
        let value = response.headers().get(name)?;
        value.to_str().ok().map(str::to_owned)
    };
    let (status, tag, location) = (response.status(), header("etag"), header("location"));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Got {
        status,
        tag,
        location,
        body,
    })
}

/// The texts under `key` of the list `list`.
fn texts<'a>(answer: &'a Value, list: &str, key: &str) -> Vec<&'a str> {
    let items = answer[list].as_array().map(Vec::as_slice);
    items
        .unwrap_or_default()
        .iter()
        .filter_map(|item| item[key].as_str())
        .collect()
}

#[tokio::test]
async fn an_item_is_created_changed_and_deleted_at_the_version_it_was_read() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(true, &[])?;

    let made = call(
        &app,
        Method::POST,
        &w.path(),
        None,
        Some(&term("Churn", false, &[])),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("no id")?;
    assert!(id.starts_with("ctx_"), "{id}");
    let item = format!("{}/{id}", w.path());
    assert_eq!(made.location.as_deref(), Some(item.as_str()));
    assert_eq!(made.body["version"], 1);
    let first = made.tag.ok_or("no ETag")?;

    // The name is taken whatever its case, for an item of the same kind.
    let again = call(
        &app,
        Method::POST,
        &w.path(),
        None,
        Some(&term("CHURN", false, &[])),
    )
    .await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);

    // The same content again changes nothing and leaves no record; new content makes version 2.
    let records = "SELECT count(*) FROM audit_records WHERE action LIKE 'context_item.%'";
    let before = w.count(records).await?;
    let same = term("Churn", false, &[]);
    let kept = call(&app, Method::PUT, &item, Some(&first), Some(&same)).await?;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["version"], 1);
    assert_eq!(w.count(records).await?, before);
    let finished = term("Churn", true, &[]);
    let changed = call(&app, Method::PUT, &item, Some(&first), Some(&finished)).await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["version"], 2);
    assert_eq!(changed.body["published"], true);
    assert_eq!(w.count(records).await?, before + 1);

    // The version that was read first is gone.
    let stale = call(&app, Method::PUT, &item, Some(&first), Some(&same)).await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let stale = call(&app, Method::DELETE, &item, Some(&first), None).await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );

    // An item keeps its kind.
    let other = json!({"name": "Churn", "source": "x", "tables": [w.orders],
        "document": {"kind": "verified_query", "question": "How many?", "sql": "SELECT 1"}});
    let refused = call(&app, Method::PUT, &item, None, Some(&other)).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert!(
        refused.body.to_string().contains("document"),
        "{}",
        refused.body
    );

    let second = changed.tag.ok_or("no ETag")?;
    let gone = call(&app, Method::DELETE, &item, Some(&second), None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for path in [&item, &format!("{}/nonsense", w.path())] {
        let missing = call(&app, Method::DELETE, path, None, None).await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    }
    assert_eq!(w.count("SELECT count(*) FROM context_items").await?, 0);
    Ok(())
}

#[tokio::test]
async fn an_item_that_is_not_whole_is_refused_by_field() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(true, &[])?;
    let unknown = TableId::from_uuid(Uuid::new_v4()).to_string();
    let mut unnamed = term("Churn", true, &[]);
    unnamed["name"] = json!(" ");
    let mut unsourced = term("Churn", true, &[]);
    unsourced["source"] = json!("");
    let mut long = term("Churn", true, &[]);
    long["document"]["definition"] = json!("x".repeat(4_001));
    let mut uneven = w.join();
    uneven["document"]["to"]["columns"] = json!(["id", "region"]);
    let query = json!({"name": "q", "source": "x",
        "document": {"kind": "verified_query", "question": "How many?", "sql": "SELECT 1"}});
    for (item, field) in [
        (unnamed, "name"),
        (unsourced, "source"),
        (long, "document"),
        (uneven, "document"),
        (query, "tables"),
        (term("Churn", true, &[&unknown]), "tables"),
    ] {
        let refused = call(&app, Method::POST, &w.path(), None, Some(&item)).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert!(
            refused.body["error"]["details"]
                .to_string()
                .contains(&format!("\"{field}")),
            "{field}: {}",
            refused.body
        );
    }
    assert_eq!(w.count("SELECT count(*) FROM context_items").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_list_holds_no_draft_and_no_item_about_a_table_the_caller_does_not_see() -> TestResult {
    let w = Ws::new().await?;
    let admin = w.app(true, &[])?;
    w.create(&admin, &term("Churn", true, &[])).await?;
    w.create(&admin, &term("Draft", false, &[])).await?;
    w.create(&admin, &term("Order", true, &[&w.orders])).await?;
    w.create(&admin, &w.join()).await?;

    let names = |got: &Got| {
        let mut names: Vec<String> = texts(&got.body, "items", "name")
            .into_iter()
            .map(str::to_owned)
            .collect();
        names.sort();
        names
    };
    let all = call(&admin, Method::GET, &w.path(), None, None).await?;
    assert_eq!(
        names(&all),
        ["Churn", "Draft", "Order", "orders to customers"]
    );
    let member = w.app(false, &[])?;
    let seen = call(&member, Method::GET, &w.path(), None, None).await?;
    assert_eq!(names(&seen), ["Churn", "Order", "orders to customers"]);
    let partly = w.app(false, &["customers"])?;
    let seen = call(&partly, Method::GET, &w.path(), None, None).await?;
    assert_eq!(names(&seen), ["Churn", "Order"]);
    assert!(
        !seen.body.to_string().contains(&w.customers),
        "{}",
        seen.body
    );

    // One at a time, each once.
    let mut walked = Vec::new();
    let mut uri = format!("{}?page_size=1", w.path());
    for _ in 0..5 {
        let page = call(&member, Method::GET, &uri, None, None).await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        walked.extend(names(&page));
        let Some(next) = page.body["next_page_token"].as_str() else {
            break;
        };
        uri = format!("{}?page_size=1&page_token={next}", w.path());
    }
    walked.sort();
    assert_eq!(walked, ["Churn", "Order", "orders to customers"]);
    Ok(())
}

#[tokio::test]
async fn the_tools_read_finished_items_and_name_their_source() -> TestResult {
    let w = Ws::new().await?;
    let admin = w.app(true, &[])?;
    let churn = w.create(&admin, &term("Churn", true, &[])).await?;
    w.create(&admin, &term("Churn draft", false, &[])).await?;
    w.create(&admin, &term("Order", true, &[&w.orders])).await?;
    w.create(&admin, &w.join()).await?;
    let query = json!({"name": "open orders", "source": "finance", "published": true, "tables": [w.orders],
        "document": {"kind": "verified_query", "question": "How many orders?",
            "sql": "SELECT count(*) FROM main.sales.orders"}});
    w.create(&admin, &query).await?;

    // An admin's tools answer no draft either.
    let items = w.items(true, &[]);
    let asked = Asked {
        query: Some("ATTRITION churn"),
        ..Asked::default()
    };
    let terms = items
        .search_terms(&w.caller, w.ws, asked)
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(texts(&terms, "terms", "name"), ["Churn"], "{terms}");
    assert_eq!(terms["terms"][0]["id"], churn["id"]);
    assert_eq!(terms["terms"][0]["version"], 1);
    assert_eq!(terms["terms"][0]["source"], "the data team");

    let about = items
        .table_context(&w.caller, w.ws, "main.sales.orders")
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(about["table"], "main.sales.orders");
    assert_eq!(texts(&about, "columns", "name"), ["id", "customer_id"]);
    assert_eq!(texts(&about, "terms", "name"), ["Order"]);
    assert_eq!(
        about["relationships"][0]["to"]["table"],
        "main.sales.customers"
    );
    assert_eq!(about["truncated"], false, "{about}");

    let asked = Asked {
        table: Some("main.sales.orders"),
        ..Asked::default()
    };
    let queries = items
        .verified_queries(&w.caller, w.ws, asked)
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        texts(&queries, "verified_queries", "question"),
        ["How many orders?"],
        "{queries}"
    );
    assert_eq!(queries["verified_queries"][0]["source"], "finance");

    // The other end of the join is hidden: the join is not there, and neither is the hidden table.
    let partly = w.items(false, &["customers"]);
    let about = partly
        .table_context(&w.caller, w.ws, "main.sales.orders")
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(about["relationships"], json!([]));
    assert!(!about.to_string().contains("customers"), "{about}");
    let (hidden, absent) = (
        partly
            .table_context(&w.caller, w.ws, "main.sales.customers")
            .await,
        partly
            .table_context(&w.caller, w.ws, "main.sales.nothing")
            .await,
    );
    let (Err(hidden), Err(absent)) = (hidden, absent) else {
        return Err("a table the caller may not read was answered".into());
    };
    assert_eq!(hidden.status(), 404);
    assert_eq!(
        (hidden.status(), hidden.message()),
        (absent.status(), absent.message())
    );
    Ok(())
}
