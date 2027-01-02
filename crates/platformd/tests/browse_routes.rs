// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's browse routes, lookup, commits and `PATCH` as `platformd` decides them (`catalog.md` sections 3.3 and
//! 11): the caller's real grants, what is hidden, the pages, and what a change leaves in the audit log and the outbox.

use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::browse::{entries, mount_browse};
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::samples::manifest_out::manifest_list;
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{AlertId, PlatformId, WorkspaceId};
use platformd::trash::browse_routes;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Answer = (u16, Option<String>, Value);

/// Under `s3://b/orders/metadata`: the metadata files `2.json` (a snapshot, but no head), `3.json` (the head 30) and
/// `4.json` (no snapshot), and `list.avro`, the manifest list of the head 30. No other file.
struct OneFile;

impl Files for OneFile {
    fn read<'a>(&'a self, path: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            if path == "s3://b/orders/metadata/3.json" {
                let metadata = json!({
                    "current-snapshot-id": 30,
                    "snapshots": [
                        {"snapshot-id": 20, "manifests": ["s3://b/orders/metadata/a.avro"]},
                        {"snapshot-id": 30, "manifest-list": "s3://b/orders/metadata/list.avro"},
                    ],
                });
                return Ok(metadata.to_string().into_bytes());
            }
            if path == "s3://b/orders/metadata/4.json" {
                return Ok(json!({"snapshots": []}).to_string().into_bytes());
            }
            if path == "s3://b/orders/metadata/list.avro" {
                let manifest = "s3://b/orders/metadata/a.avro";
                return Ok(manifest_list(manifest, 9, 30, &[], [7; 16]));
            }
            if path != "s3://b/orders/metadata/2.json" {
                return Err(ReadError::Missing);
            }
            let metadata = json!({
                "current-schema-id": 0,
                "schemas": [{"schema-id": 0, "fields": [
                    {"id": 1, "name": "id", "required": true, "type": "long"},
                    {"id": 2, "name": "note", "required": false, "type": "string", "doc": "free text"},
                ]}],
                "snapshots": [{"snapshot-id": 9_007_199_254_740_993_i64, "summary": {"operation": "append"}}],
            });
            Ok(metadata.to_string().into_bytes())
        })
    }
}

impl TableFiles for OneFile {
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async { Err(WriteError::NotWritten("a read writes nothing".to_owned())) })
    }
}

impl Commits for OneFile {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        unreachable!("a browse route commits nothing")
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        unreachable!("a browse route commits nothing")
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(OneFile)
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        unreachable!("a browse route makes no table")
    }
}

/// A workspace whose default catalog `main` with the schema `sales` is `boss`'s; `reader` is a plain member.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    reader: Uuid,
    catalog: Uuid,
    schema: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, reader, catalog, schema] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    for (sql, name) in [
        (
            "INSERT INTO organizations (id, name, name_key) SELECT $1, $3, $3 WHERE $2::uuid IS NOT NULL",
            "o",
        ),
        (
            "INSERT INTO endpoint_labels (region, label) SELECT $3, $2::text WHERE $1::uuid IS NOT NULL",
            "local",
        ),
        (
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $2::text, 'local')",
            "a",
        ),
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(ws)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    for (id, name) in [(boss, "boss"), (reader, "reader")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let w = World {
        db,
        org,
        ws,
        boss,
        reader,
        catalog,
        schema,
    };
    let mut tx = w.db.store.workspace(org, ws).await?;
    for id in [boss, reader] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    w.catalog(catalog, "main", "managed", Some("workspace"))
        .await?;
    w.schema(schema, catalog, "sales", None).await?;
    Ok(w)
}

impl World {
    async fn catalog(&self, id: Uuid, name: &str, kind: &str, role: Option<&str>) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            r#"INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, connection_id, owner_id,
                                   created_by, options)
             VALUES ($1, $2, $3, $4, $4, $5, $6, CASE $5 WHEN 'foreign' THEN $3 END, $7, $7,
                     CASE $5 WHEN 'foreign' THEN '{"database": "db"}'::jsonb ELSE '{}' END)"#,
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(kind)
        .bind(role)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn schema(
        &self,
        id: Uuid,
        catalog: Uuid,
        name: &str,
        personal: Option<Uuid>,
    ) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, personal_of, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, $5, $5, $6, coalesce($6, $7), $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(catalog)
        .bind(name)
        .bind(personal)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A live object of `boss` in `schema`, with `ns` its name space.
    async fn object(
        &self,
        schema: Uuid,
        kind: &str,
        ns: &str,
        name: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, lower($6), $7, $7) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(schema)
        .bind(kind)
        .bind(ns)
        .bind(name)
        .bind(self.boss)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The Iceberg table `Orders` in `sales` with its metadata at `metadata`.
    async fn table(&self, metadata: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = self
            .object(self.schema, "table", "relation", "Orders")
            .await?;
        self.run(
            &format!(
                "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
                                     stored_bytes, created_by) \
                 VALUES ($1, $2, $3, 'iceberg', 's3://b/orders', 's3://b/orders/metadata/{metadata}', true, 12, $3)"
            ),
            id,
        )
        .await?;
        Ok(id)
    }

    /// A statement on the organization `$1`, the workspace `$2` and `id` `$3`.
    async fn run(&self, sql: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn grant(&self, to: Uuid, verb: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(verb)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `USE` for `reader` on `main` and `sales`.
    async fn enter(&self) -> TestResult {
        self.grant(self.reader, "USE", "catalog", self.catalog)
            .await?;
        self.grant(self.reader, "USE", "schema", self.schema).await
    }

    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let store = self.db.store.clone();
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(DecisionCheck::new(
                store.clone(),
                Arc::new(Cache::default()),
            )))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }))
            .idempotency(Idempotency::new(store.clone(), Arc::new(SystemClock)));
        Ok(
            mount_browse(router, &browse_routes(store, Arc::new(OneFile)))?
                .finish((), FrameConfig::default())?,
        )
    }

    async fn send(&self, who: Uuid, request: Request<Body>) -> Result<Answer, Box<dyn Error>> {
        let response = self.app(who)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let tag = response
            .headers()
            .get("etag")
            .and_then(|t| t.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, tag, serde_json::from_slice(&bytes)?))
    }

    async fn get(&self, who: Uuid, what: &str) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let request = Request::get(format!("/api/v1/w/{ws}/{what}")).body(Body::empty())?;
        self.send(who, request).await
    }

    /// `GET`, which answers `200`.
    async fn ok(&self, who: Uuid, what: &str) -> Result<Value, Box<dyn Error>> {
        let (status, _, body) = self.get(who, what).await?;
        assert_eq!(status, 200, "{what}: {body}");
        Ok(body)
    }

    async fn mute(&self, who: Uuid, id: Uuid, on: bool) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let uri = format!("/api/v1/w/{ws}/tables/{id}/stats/mute");
        let request = if on {
            Request::put(uri)
        } else {
            Request::delete(uri)
        };
        self.send(who, request.body(Body::empty())?).await
    }

    async fn patch(
        &self,
        who: Uuid,
        id: Uuid,
        tag: Option<&str>,
        body: &Value,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::patch(format!("/api/v1/w/{ws}/objects/{id}"))
            .header("content-type", "application/json");
        if let Some(tag) = tag {
            request = request.header("if-match", tag);
        }
        self.send(who, request.body(Body::from(body.to_string()))?)
            .await
    }

    /// `method` on `path` under the workspace, with `If-Match: tag` and a JSON `body` when given.
    async fn write(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        tag: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        if let Some(tag) = tag {
            request = request.header("if-match", tag);
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        self.send(who, request).await
    }

    /// The workspace role `role` for `who`.
    async fn role(&self, who: Uuid, role: &str) -> TestResult {
        self.run(
            &format!(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, $3, '{role}', $3)"
            ),
            who,
        )
        .await
    }

    /// `CREATE` of `kind` for `to` on the securable `id` of type `on`.
    async fn grant_create(&self, to: Uuid, kind: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, 'CREATE', $5, $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(kind)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `action outcome` of every audit record, then `type seq` of every event.
    async fn traces(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut all: Vec<String> = sqlx::query_scalar(
            "SELECT action || ' ' || outcome FROM audit_records ORDER BY action, outcome",
        )
        .fetch_all(&mut *tx)
        .await?;
        all.extend(
            sqlx::query_scalar::<_, String>("SELECT type || ' ' || seq FROM outbox ORDER BY seq")
                .fetch_all(&mut *tx)
                .await?,
        );
        tx.rollback().await?;
        Ok(all)
    }
}

/// The `name` of each item of a list's answer.
fn names(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect()
}

#[tokio::test]
async fn a_caller_sees_what_its_grants_show_and_the_rest_is_absent() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let hidden = w
        .object(w.schema, "view", "relation", "secret_view")
        .await?;
    let model = w
        .object(w.schema, "registered_model", "model", "churn")
        .await?;
    let (catalogs, schemas, objects) = (
        "catalogs",
        format!("catalogs/{}/schemas", w.catalog),
        format!("schemas/{}/objects", w.schema),
    );

    // Nothing granted: an empty list at the top, and every id below is absent.
    assert!(names(&w.ok(w.reader, catalogs).await?).is_empty());
    for path in [
        format!("catalogs/{}", w.catalog),
        schemas.clone(),
        format!("schemas/{}", w.schema),
        objects.clone(),
        format!("objects/{table}"),
        format!("tables/{table}/commits"),
        "objects/not-an-id".to_owned(),
        "lookup?name=main.sales.orders".to_owned(),
    ] {
        assert_eq!(w.get(w.reader, &path).await?.0, 404, "{path}");
    }

    w.enter().await?;
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(names(&w.ok(w.reader, catalogs).await?), ["main"]);
    assert_eq!(names(&w.ok(w.reader, &schemas).await?), ["sales"]);
    assert_eq!(names(&w.ok(w.reader, &objects).await?), ["Orders"]);
    for id in [hidden, model] {
        assert_eq!(w.get(w.reader, &format!("objects/{id}")).await?.0, 404);
    }
    // The owner of all sees all, by name; a kind with no word in the access model shows to who manages the schema.
    assert_eq!(
        names(&w.ok(w.boss, &objects).await?),
        ["churn", "Orders", "secret_view"]
    );
    assert_eq!(
        names(&w.ok(w.boss, &format!("{objects}?kind=view")).await?),
        ["secret_view"]
    );
    assert_eq!(
        w.get(w.boss, &format!("{objects}?kind=catalog")).await?.0,
        400
    );

    let (_, tag, catalog) = w.get(w.reader, &format!("catalogs/{}", w.catalog)).await?;
    assert_eq!(tag.as_deref(), Some("\"1\""));
    assert_eq!(catalog["kind"], "managed");
    let (_, tag, schema) = w.get(w.reader, &format!("schemas/{}", w.schema)).await?;
    assert_eq!(tag.as_deref(), Some("\"1\""));
    assert_eq!(schema["catalog_id"], w.catalog.to_string());
    assert_eq!(schema["personal_of"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn what_the_platform_keeps_staged_dropped_or_for_itself_is_absent_to_its_owner() -> TestResult
{
    let w = world().await?;
    let own = w.object(w.schema, "volume", "volume", "__files").await?;
    let staged = w.object(w.schema, "view", "relation", "staged").await?;
    w.run(
        "UPDATE objects SET state = 'staged', expires_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        staged,
    )
    .await?;
    let dropped = w.object(w.schema, "view", "relation", "dropped").await?;
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        dropped,
    )
    .await?;
    let under = Uuid::new_v4();
    w.schema(under, w.catalog, "__workspace", None).await?;
    let below = w.object(under, "volume", "volume", "files").await?;
    for id in [own, staged, dropped, below] {
        assert_eq!(w.get(w.boss, &format!("objects/{id}")).await?.0, 404);
    }
    let objects = w
        .ok(w.boss, &format!("schemas/{}/objects", w.schema))
        .await?;
    assert!(names(&objects).is_empty());
    let schemas = w
        .ok(w.boss, &format!("catalogs/{}/schemas", w.catalog))
        .await?;
    assert_eq!(names(&schemas), ["sales"]);
    for name in [
        "main.__workspace",
        "main.sales.__files",
        "main.sales.staged",
    ] {
        assert_eq!(w.get(w.boss, &format!("lookup?name={name}")).await?.0, 404);
        let found = w.ok(w.boss, &format!("search?q={name}")).await?;
        assert_eq!(found, json!({"items": [], "more": false}), "{name}");
    }
    for q in ["__", "files", "staged", "dropped"] {
        let found = w.ok(w.boss, &format!("search?q={q}")).await?;
        assert_eq!(found, json!({"items": [], "more": false}), "{q}");
    }
    Ok(())
}

#[tokio::test]
async fn an_objects_columns_and_definition_take_read() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    w.run(
        r#"INSERT INTO views (org_id, workspace_id, object_id, dialects, schema_json, created_by)
           VALUES ($1, $2, $3, '{"spark": "SELECT 1 AS one"}',
                   '{"fields": [{"id": 1, "name": "one", "required": true, "type": "int"}]}', $3)"#,
        view,
    )
    .await?;
    w.enter().await?;

    let full = w.ok(w.boss, &format!("objects/{table}")).await?;
    assert_eq!(full["full_name"], "main.sales.Orders");
    assert_eq!(
        full["details"],
        json!({"format": "iceberg", "location": "s3://b/orders", "managed": true, "stored_bytes": 12})
    );
    assert_eq!(
        full["columns"],
        json!([
            {"name": "id", "type": "bigint", "nullable": false, "comment": null, "masked": false},
            {"name": "note", "type": "string", "nullable": true, "comment": "free text", "masked": false},
        ])
    );
    let full = w.ok(w.boss, &format!("objects/{view}")).await?;
    assert_eq!(
        full["details"],
        json!({"security": "definer", "dialects": {"spark": "SELECT 1 AS one"}})
    );
    assert_eq!(full["columns"][0]["type"], "int");

    // `WRITE` shows the table and reads nothing of it.
    w.grant(w.reader, "WRITE", "table", table).await?;
    let seen = w.ok(w.reader, &format!("objects/{table}")).await?;
    assert_eq!(seen["name"], "Orders");
    assert!(seen.get("columns").is_none(), "{seen}");

    // A metadata file that is gone leaves the rest of the answer.
    w.run(
        "UPDATE tables SET metadata_location = 's3://b/orders/metadata/gone.json' \
         WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
        table,
    )
    .await?;
    let gone = w.ok(w.boss, &format!("objects/{table}")).await?;
    assert_eq!(gone["name"], "Orders");
    assert!(gone.get("columns").is_none(), "{gone}");
    Ok(())
}

#[tokio::test]
async fn a_metric_views_definition_takes_read_and_names_only_the_sources_the_caller_sees()
-> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let metric = w
        .object(w.schema, "metric_view", "relation", "orders_mv")
        .await?;
    // A second source that only the owner sees.
    let hidden = w.object(w.schema, "view", "relation", "hidden").await?;
    w.run(
        &format!(
            r#"INSERT INTO metric_views (org_id, workspace_id, object_id, yaml, spec_version, source_type,
                   source_text, source_ids, resolved_in, parse_options, fields, schema_json,
                   created_by_statement, created_by)
               VALUES ($1, $2, $3, 'version: 0.1', '0.1', 'asset', 'main.sales.Orders',
                   ARRAY['{table}'::uuid, '{hidden}'::uuid], '{{}}', '{{}}',
                   '{{"filter": "id > 0", "dimensions": [{{"name": "Id", "expr": "id"}}],
                     "measures": [{{"name": "Orders", "expr": "count(*)"}}]}}',
                   '{{"fields": [{{"id": 1, "name": "id", "required": false, "type": "long"}},
                                {{"id": 2, "name": "n", "required": false, "type": "long"}}]}}',
                   $3, $3)"#
        ),
        metric,
    )
    .await?;
    w.enter().await?;

    let full = w.ok(w.boss, &format!("objects/{metric}")).await?;
    assert_eq!(
        full["details"],
        json!({
            "spec_version": "0.1", "dimension_count": 1, "measure_count": 1,
            "source": {"type": "asset", "text": "main.sales.Orders", "objects": [
                {"id": table.to_string(), "full_name": "main.sales.Orders"},
                {"id": hidden.to_string(), "full_name": "main.sales.hidden"},
            ]},
            "filter": "id > 0",
            "dimensions": [{"name": "Id", "expr": "id"}],
            "measures": [{"name": "Orders", "expr": "count(*)"}],
            "yaml": "version: 0.1",
        })
    );
    assert_eq!(
        full["columns"],
        json!([
            {"name": "id", "type": "bigint", "nullable": true, "comment": null, "masked": false,
             "field": "Id"},
            {"name": "n", "type": "bigint", "nullable": true, "comment": null, "masked": false,
             "field": "Orders", "measure": true},
        ])
    );

    // A list counts the fields and shows no definition.
    let listed = w
        .ok(
            w.boss,
            &format!("schemas/{}/objects?kind=metric_view", w.schema),
        )
        .await?;
    assert_eq!(
        listed["items"][0]["details"],
        json!({"spec_version": "0.1", "dimension_count": 1, "measure_count": 1})
    );

    // `WRITE` shows the metric view and reads nothing of it.
    w.grant(w.reader, "WRITE", "metric_view", metric).await?;
    let seen = w.ok(w.reader, &format!("objects/{metric}")).await?;
    assert_eq!(
        seen["details"],
        json!({"spec_version": "0.1", "dimension_count": 1, "measure_count": 1})
    );
    assert!(seen.get("columns").is_none(), "{seen}");

    // `READ` on the metric view names the sources the reader sees, and no id of another.
    w.grant(w.reader, "READ", "metric_view", metric).await?;
    w.grant(w.reader, "READ", "table", table).await?;
    let read = w.ok(w.reader, &format!("objects/{metric}")).await?;
    assert_eq!(
        read["details"]["source"]["objects"],
        json!([{"id": table.to_string(), "full_name": "main.sales.Orders"}])
    );
    assert!(!read.to_string().contains(&hidden.to_string()), "{read}");

    // A rename keeps the id and the definition.
    let path = format!("objects/{metric}:rename");
    let (status, _, body) = w
        .write(
            w.boss,
            "POST",
            &path,
            None,
            Some(&json!({"name": "revenue"})),
        )
        .await?;
    assert_eq!(status, 200, "{body}");
    let renamed = w.ok(w.boss, &format!("objects/{metric}")).await?;
    assert_eq!(renamed["full_name"], "main.sales.revenue");
    assert_eq!(renamed["details"], full["details"]);

    // The object's deletion takes the row with it.
    w.run(
        "DELETE FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        metric,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_lookup_finds_every_visible_securable_of_the_name() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let function = w.object(w.schema, "function", "function", "orders").await?;
    let odd = w.object(w.schema, "view", "relation", "a.b`c").await?;
    let (users, mine) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(users, "users", "managed", Some("users")).await?;
    w.schema(mine, users, "boss", Some(w.boss)).await?;
    let note = w.object(mine, "volume", "volume", "files").await?;

    let ids = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["id"].as_str().map(str::to_owned))
            .collect()
    };
    for (name, found) in [
        ("MAIN", vec![w.catalog]),
        ("workspace", vec![w.catalog]),
        ("workspace.sales", vec![w.schema]),
        ("main.Sales.ORDERS", vec![table, function]),
        ("main.sales.orders%26kind=function", vec![]),
        ("main.sales.orders&kind=function", vec![function]),
        ("main.sales.%60a.b%60%60c%60", vec![odd]),
        ("me", vec![mine]),
        ("me.files", vec![note]),
        ("users.boss.files", vec![note]),
        ("me.files.more", vec![]),
        ("none", vec![]),
        ("main.none.orders", vec![]),
        ("main.sales.orders&kind=view", vec![]),
        ("main.sales.%00", vec![]),
        ("main.%00", vec![]),
    ] {
        let (status, _, body) = w.get(w.boss, &format!("lookup?name={name}")).await?;
        assert_eq!(status, if found.is_empty() { 404 } else { 200 }, "{name}");
        let found: Vec<String> = found.iter().map(Uuid::to_string).collect();
        assert_eq!(ids(&body), found, "{name}");
    }
    for bad in ["", "a..b", "a.b.c.d", "a&kind=tables"] {
        let (status, ..) = w.get(w.boss, &format!("lookup?name={bad}")).await?;
        assert_eq!(status, 400, "{bad}");
    }
    let odd = w
        .ok(w.boss, "lookup?name=main.sales.%60a.b%60%60c%60")
        .await?;
    assert_eq!(odd["items"][0]["full_name"], "main.sales.`a.b``c`");

    // Only what the caller sees, and `me` is the caller's own.
    w.enter().await?;
    w.grant(w.reader, "READ", "table", table).await?;
    let seen = w.ok(w.reader, "lookup?name=main.sales.orders").await?;
    assert_eq!(ids(&seen), [table.to_string()]);
    assert_eq!(w.get(w.reader, "lookup?name=me").await?.0, 404);
    Ok(())
}

/// The full names of a search's answer, and whether there are more.
fn found(answer: &Value) -> (Vec<&str>, bool) {
    let items = answer["items"].as_array().into_iter().flatten();
    (
        items.filter_map(|i| i["full_name"].as_str()).collect(),
        answer["more"] == true,
    )
}

#[tokio::test]
async fn a_search_finds_a_part_of_a_name_the_closest_first() -> TestResult {
    let w = world().await?;
    w.table("2.json").await?;
    for name in ["reorders", "orders_2026", "a.b`c", "50%_off"] {
        w.object(w.schema, "view", "relation", name).await?;
    }
    w.object(w.schema, "function", "function", "order").await?;
    let ops = Uuid::new_v4();
    w.schema(ops, w.catalog, "orders_ops", None).await?;
    w.object(ops, "volume", "volume", "inbox").await?;

    let full =
        |names: &[&str]| -> Vec<String> { names.iter().map(|n| format!("main.{n}")).collect() };
    for (q, names) in [
        (
            "ORDER",
            &[
                "sales.order",
                "sales.Orders",
                "sales.orders_2026",
                "orders_ops",
                "sales.reorders",
            ][..],
        ),
        (
            "%20orders%20",
            &[
                "sales.Orders",
                "sales.orders_2026",
                "orders_ops",
                "sales.reorders",
            ],
        ),
        ("order&kind=function", &["sales.order"]),
        ("order&kind=schema", &["orders_ops"]),
        ("order&kind=catalog", &[]),
        ("sal.reo", &["sales.reorders"]),
        ("ai.ops", &["orders_ops"]),
        ("ai.sal.reo", &["sales.reorders"]),
        ("ops.", &["orders_ops.inbox"]),
        ("ai.ops.", &["orders_ops.inbox"]),
        ("%60a.b%60%60c%60", &["sales.`a.b``c`"]),
        ("0%25_", &["sales.`50%_off`"]),
        ("%25", &["sales.`50%_off`"]),
        ("nothing", &[]),
        ("other.orders", &[]),
    ] {
        let answer = w.ok(w.boss, &format!("search?q={q}")).await?;
        let (seen, more) = found(&answer);
        assert_eq!(seen, full(names), "{q}");
        assert!(!more, "{q}");
    }
    let catalog = w.ok(w.boss, "search?q=mai").await?;
    assert_eq!(
        catalog,
        json!({
            "items": [{"id": w.catalog.to_string(), "kind": "catalog", "full_name": "main"}],
            "more": false,
        })
    );
    // A page holds the closest and says that there are more; one that holds them all does not.
    let page = w.ok(w.boss, "search?q=order&page_size=4").await?;
    let first = [
        "sales.order",
        "sales.Orders",
        "sales.orders_2026",
        "orders_ops",
    ];
    assert_eq!(found(&page).0, full(&first));
    assert!(found(&page).1);
    assert!(!found(&w.ok(w.boss, "search?q=order&page_size=5").await?).1);

    let long = "a".repeat(1_025);
    for bad in [
        "q=",
        "q=%20",
        "q=.",
        "q=a.b.c.d",
        "q=a%00",
        "q=a&kind=tables",
        "q=a&page_size=0",
        "q=a&page_token=x",
        "name=a",
        &format!("q={long}"),
    ] {
        assert_eq!(
            w.get(w.boss, &format!("search?{bad}")).await?.0,
            400,
            "{bad:.40}"
        );
    }
    Ok(())
}

/// A hidden match changes nothing in the answer: not its rows, not `more`, and not whether it is an error.
#[tokio::test]
async fn a_search_says_nothing_of_what_the_caller_may_not_see() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    // More than one round of a list, all of them hidden from the reader, before and after the one they may see.
    w.run(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), schema_id, 'view', 'relation', n, n, owner_id, created_by \
         FROM objects, LATERAL (SELECT p || i AS n FROM generate_series(1, 1500) i, unnest(ARRAY['a_orders', 'orders_']) p) x \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        table,
    )
    .await?;
    let nothing = json!({"items": [], "more": false});
    let hidden = ["orders", "nothing", "main.sales.", "orders&page_size=1"];
    for q in hidden.into_iter().chain(["sales", "main", "main."]) {
        assert_eq!(
            w.ok(w.reader, &format!("search?q={q}")).await?,
            nothing,
            "{q}"
        );
    }
    // `USE` shows the catalog and the schema themselves, and still nothing of what lies in the schema.
    w.enter().await?;
    for q in hidden {
        assert_eq!(
            w.ok(w.reader, &format!("search?q={q}")).await?,
            nothing,
            "{q}"
        );
    }
    for (q, name) in [
        ("main", "main"),
        ("sales", "main.sales"),
        ("main.", "main.sales"),
    ] {
        let answer = w.ok(w.reader, &format!("search?q={q}")).await?;
        assert_eq!(found(&answer), (vec![name], false), "{q}");
    }
    w.grant(w.reader, "READ", "table", table).await?;
    for q in ["orders", "main.sales.", "sal.ord", "orders&page_size=1"] {
        let answer = w.ok(w.reader, &format!("search?q={q}")).await?;
        assert_eq!(found(&answer), (vec!["main.sales.Orders"], false), "{q}");
    }
    let boss = w.ok(w.boss, "search?q=orders&page_size=1").await?;
    assert_eq!(found(&boss), (vec!["main.sales.Orders"], true));
    Ok(())
}

#[tokio::test]
async fn a_foreign_catalog_shows_by_the_grants_of_its_own_kind() -> TestResult {
    let w = world().await?;
    let (crm, public) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(crm, "crm", "foreign", None).await?;
    w.schema(public, crm, "public", None).await?;
    let table = w.object(public, "table", "relation", "leads").await?;
    w.grant(w.reader, "USE", "catalog", crm).await?;
    assert!(names(&w.ok(w.reader, "catalogs").await?).is_empty());
    w.grant(w.reader, "USE", "foreign_catalog", crm).await?;
    w.grant(w.reader, "USE", "schema", public).await?;
    w.grant(w.reader, "READ", "table", table).await?;
    let listed = w.ok(w.reader, "catalogs").await?;
    assert_eq!(listed["items"][0]["kind"], "foreign");
    let seen = w.ok(w.reader, &format!("objects/{table}")).await?;
    assert_eq!(seen["full_name"], "crm.public.leads");
    Ok(())
}

#[tokio::test]
async fn the_commits_come_newest_first_to_who_may_read_the_table() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    w.run(
        "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, snapshot_id, committed_by) \
         SELECT $1, $2, $3, n, 'm', CASE n WHEN 2 THEN 9007199254740993 WHEN 3 THEN 5 END, $3 \
         FROM generate_series(1, 3) n",
        table,
    )
    .await?;
    let path = format!("tables/{table}/commits");
    let page = w.ok(w.boss, &format!("{path}?page_size=2")).await?;
    let brief = |page: &Value| -> Vec<(Value, Value, Value)> {
        page["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                (
                    c["id"].clone(),
                    c["snapshot_id"].clone(),
                    c["operation"].clone(),
                )
            })
            .collect()
    };
    assert_eq!(
        brief(&page),
        [
            // The table no longer keeps this snapshot.
            (json!(3), json!("5"), Value::Null),
            (json!(2), json!("9007199254740993"), json!("append")),
        ]
    );
    let token = page["next_page_token"].as_str().ok_or("no token")?;
    let page = w
        .ok(w.boss, &format!("{path}?page_size=2&page_token={token}"))
        .await?;
    assert_eq!(brief(&page), [(json!(1), Value::Null, Value::Null)]);
    assert!(page.get("next_page_token").is_none());
    assert_eq!(
        w.get(w.boss, &format!("tables/{view}/commits")).await?.0,
        404
    );
    // A token of another list.
    let first = w.ok(w.boss, "catalogs?page_size=1").await?;
    assert!(first.get("next_page_token").is_none());

    w.enter().await?;
    w.grant(w.reader, "WRITE", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 403);
    assert_eq!(w.traces().await?, ["table.read denied"]);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 200);
    Ok(())
}

#[tokio::test]
async fn the_stats_trend_comes_newest_first_to_who_may_read_the_table_and_shows_the_mute()
-> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    w.run(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version, \
                                         operation, total_records) \
         SELECT $1, $2, $3, n, n * 10, 2, 'append', n * 100 FROM generate_series(1, 3) n",
        table,
    )
    .await?;
    let path = format!("tables/{table}/stats");
    let page = w.ok(w.boss, &format!("{path}?page_size=2")).await?;
    let ids = |page: &Value| -> Vec<Value> {
        page["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| c["id"].clone())
            .collect()
    };
    assert_eq!(ids(&page), [json!(3), json!(2)]);
    assert_eq!(page["items"][0]["total_records"], json!(300));
    assert_eq!(page["muted_at"], Value::Null);
    let token = page["next_page_token"].as_str().ok_or("no token")?;
    let page = w
        .ok(w.boss, &format!("{path}?page_size=2&page_token={token}"))
        .await?;
    assert_eq!(ids(&page), [json!(1)]);
    assert!(page["next_page_token"].is_null());
    assert_eq!(w.get(w.boss, &format!("tables/{view}/stats")).await?.0, 404);

    w.enter().await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 404);
    w.grant(w.reader, "WRITE", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 403);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 200);

    let (status, _, muted) = w.mute(w.boss, table, true).await?;
    assert_eq!(status, 200);
    let at = muted["muted_at"].clone();
    assert!(at.is_string());
    assert_eq!(w.ok(w.boss, &path).await?["muted_at"], at);
    Ok(())
}

/// Three commits of `table`; the last, of the snapshot 30, left 100 data files and 20 delete files.
const COMMITS: &str = "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, \
                                                       format_version, operation, total_bytes, total_data_files, \
                                                       total_delete_files) \
                       SELECT $1, $2, $3, n, n * 10, 2, 'append', n * 1000, 97 + n, 17 + n \
                       FROM generate_series(1, 3) n";

#[tokio::test]
async fn the_health_is_of_the_head_and_shown_to_who_may_read_the_table() -> TestResult {
    let w = world().await?;
    let table = w.table("3.json").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    let path = format!("tables/{table}/health");

    // No commit on record: unknown, not healthy.
    let health = w.ok(w.boss, &path).await?;
    assert_eq!(health["score"], Value::Null);
    assert_eq!(health["grade"], Value::Null);
    assert_eq!(
        health["checks"][0],
        json!({"check": "small_files", "level": "unknown", "cause": "not_recorded"})
    );

    w.run(COMMITS, table).await?;
    let health = w.ok(w.boss, &path).await?;
    assert!(health["committed_at"].is_string(), "{health}");
    let check = |name: &str, level: &str, cause: Value| json!({"check": name, "level": level, "cause": cause});
    assert_eq!(
        health,
        json!({
            "score": 92, "grade": "A", "snapshot_id": "30", "committed_at": health["committed_at"],
            "data_files": 100, "delete_files": 20, "total_bytes": 3000, "snapshots": 2, "manifests": 1,
            "checks": [
                check("small_files", "ok", Value::Null),
                check("many_files", "ok", Value::Null),
                check("delete_files", "warning", Value::Null),
                check("snapshots", "ok", Value::Null),
                check("manifests", "ok", Value::Null),
                check("orphan_files", "unknown", json!("not_measured")),
            ],
        })
    );
    let trend = w.ok(w.boss, &format!("tables/{table}/stats")).await?;
    assert_eq!(trend["items"][0]["total_data_files"], json!(100));
    assert_eq!(trend["items"][0]["total_delete_files"], json!(20));
    assert_eq!(
        w.get(w.boss, &format!("tables/{view}/health")).await?.0,
        404
    );

    w.enter().await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 404);
    w.grant(w.reader, "WRITE", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 403);
    assert_eq!(w.traces().await?, ["table.read denied"]);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 200);
    Ok(())
}

#[tokio::test]
async fn rows_without_a_data_file_are_a_contradiction_not_an_empty_table() -> TestResult {
    let w = world().await?;
    let table = w.table("3.json").await?;
    w.run(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version, operation, \
                                         total_bytes, total_records, total_data_files, total_delete_files) \
         VALUES ($1, $2, $3, 1, 30, 2, 'append', 0, 5, 0, 0)",
        table,
    )
    .await?;
    let health = w.ok(w.boss, &format!("tables/{table}/health")).await?;
    assert_eq!(health["score"], Value::Null);
    assert_eq!(health["data_files"], Value::Null);
    assert_eq!(health["checks"][0]["cause"], json!("inconsistent"));
    Ok(())
}

#[tokio::test]
async fn an_unreadable_metadata_file_leaves_the_recorded_numbers() -> TestResult {
    let w = world().await?;
    let table = w.table("9.json").await?;
    w.run(COMMITS, table).await?;
    let health = w.ok(w.boss, &format!("tables/{table}/health")).await?;
    assert_eq!(health["score"], Value::Null);
    assert_eq!(health["data_files"], json!(100));
    assert_eq!(health["snapshot_id"], json!("30"));
    assert_eq!(health["snapshots"], Value::Null);
    assert_eq!(health["manifests"], Value::Null);
    for n in [3, 4] {
        assert_eq!(health["checks"][n]["cause"], json!("unreadable"));
    }
    Ok(())
}

#[tokio::test]
async fn a_table_without_a_snapshot_is_healthy() -> TestResult {
    let w = world().await?;
    let table = w.table("4.json").await?;
    let health = w.ok(w.boss, &format!("tables/{table}/health")).await?;
    assert_eq!(health["score"], json!(100));
    assert_eq!(health["snapshot_id"], Value::Null);
    assert_eq!(health["data_files"], json!(0));
    assert_eq!(health["manifests"], json!(0));
    Ok(())
}

/// The statistics, the health and the figures of an alert event count every row, so a table with a row filter gives
/// them to nobody, its admin included.
#[tokio::test]
async fn the_counts_of_a_table_with_a_row_filter_are_refused() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let path = format!("tables/{table}/stats");
    assert_eq!(w.get(w.boss, &path).await?.0, 200);
    w.run(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, subject_id, \
                                   figures) \
         VALUES ($1, $2, $3::uuid::text, 'Volume drop', 'table_volume_drop', '2026-01-02T00:00:00Z', 'table', \
                 $3::uuid::text, '{\"rows_after\": 1}')",
        table,
    )
    .await?;
    let tag = Uuid::new_v4();
    w.run(
        "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
         VALUES ($1, $2, $3, 'region', 'region', gen_random_uuid(), gen_random_uuid())",
        tag,
    )
    .await?;
    w.run(
        "INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'row_filter', 'true', gen_random_uuid())",
        tag,
    )
    .await?;
    let health = format!("tables/{table}/health");
    // The policy alone, on no table, refuses nothing.
    assert_eq!(w.get(w.boss, &path).await?.0, 200);
    assert_eq!(w.get(w.boss, &health).await?.0, 200);
    let events = w.ok(w.boss, "alert-events").await?;
    assert_eq!(events["items"][0]["figures"]["rows_after"], 1, "{events}");
    w.run(
        &format!(
            "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, assigned_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'table', '{table}', gen_random_uuid())"
        ),
        tag,
    )
    .await?;
    let (status, _, body) = w.get(w.boss, &path).await?;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.traces().await?, ["table.read denied"]);
    let (status, _, body) = w.get(w.boss, &health).await?;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body.get("data_files"), None, "{body}");
    assert_eq!(w.traces().await?, ["table.read denied"; 2]);
    let events = w.ok(w.boss, "alert-events").await?;
    assert_eq!(events["items"][0]["subject_id"], table.to_string());
    assert_eq!(events["items"][0]["figures"], Value::Null, "{events}");
    Ok(())
}

#[tokio::test]
async fn a_mute_takes_manage_keeps_its_first_time_and_leaves_a_record() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    w.enter().await?;
    assert_eq!(w.mute(w.reader, table, true).await?.0, 404);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.mute(w.reader, table, true).await?.0, 403);
    assert_eq!(w.mute(w.reader, table, false).await?.0, 403);

    let (first_status, _, first) = w.mute(w.boss, table, true).await?;
    let (again_status, _, again) = w.mute(w.boss, table, true).await?;
    assert_eq!((first_status, again_status), (200, 200));
    assert!(first["muted_at"].is_string(), "{first}");
    assert_eq!(first["muted_at"], again["muted_at"]);
    let (status, _, gone) = w.mute(w.boss, table, false).await?;
    assert_eq!(status, 200);
    assert_eq!(gone["muted_at"], Value::Null);
    assert_eq!(w.mute(w.boss, table, false).await?.0, 200);
    let traces = w.traces().await?;
    assert!(
        traces.iter().any(|t| t == "table.stats.mute denied")
            && traces.iter().any(|t| t == "table.stats.unmute denied")
            && traces.iter().any(|t| t == "table.stats.mute allowed"),
        "{traces:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_tables_maintenance_setting_wins_over_the_workspaces_key_by_key() -> TestResult {
    let w = world().await?;
    w.role(w.boss, "admin").await?;
    let table = w.table("2.json").await?;
    let path = format!("tables/{table}/maintenance");
    let number = |value: i64, source: &str, inherited: i64, floor: i64, ceiling: i64| json!({"value": value, "source": source, "inherited": inherited, "floor": floor, "ceiling": ceiling});
    let flag = |value: bool, source: &str, inherited: bool| json!({"value": value, "source": source, "inherited": inherited});

    let (status, tag, body) = w.get(w.boss, &path).await?;
    assert_eq!((status, tag.as_deref()), (200, Some("\"0\"")), "{body}");
    assert_eq!(
        body,
        json!({
            "version": 0, "can_change": true, "applies": true,
            "snapshot_expiry": {
                "enabled": flag(true, "default", true),
                "keep_days": number(7, "default", 7, 1, 3650),
                "keep_last": number(1, "default", 1, 1, 10_000),
            },
            "orphans": {
                "enabled": flag(false, "default", false),
                "older_than_days": number(7, "default", 7, 7, 3650),
            },
        })
    );

    let of_workspace =
        json!({"snapshot_expiry": {"keep_days": 30, "keep_last": 5}, "orphans": {"enabled": true}});
    let (status, tag, body) = w
        .write(
            w.boss,
            "PUT",
            "maintenance",
            Some("\"0\""),
            Some(&of_workspace),
        )
        .await?;
    assert_eq!((status, tag.as_deref()), (200, Some("\"1\"")), "{body}");
    assert_eq!(
        body["snapshot_expiry"]["keep_days"],
        number(30, "workspace", 7, 1, 3650)
    );

    let of_table = json!({"snapshot_expiry": {"keep_days": 90}, "orphans": {"enabled": false}});
    let (status, tag, body) = w
        .write(w.boss, "PUT", &path, Some("\"0\""), Some(&of_table))
        .await?;
    assert_eq!((status, tag.as_deref()), (200, Some("\"1\"")), "{body}");
    let days = &body["snapshot_expiry"]["keep_days"];
    assert_eq!(days, &number(90, "table", 30, 1, 3650));
    let last = &body["snapshot_expiry"]["keep_last"];
    assert_eq!(last, &number(5, "workspace", 5, 1, 10_000));
    assert_eq!(body["orphans"]["enabled"], flag(false, "table", true));

    // The same again changes nothing; a stale version is refused.
    let (_, tag, _) = w
        .write(w.boss, "PUT", &path, Some("\"1\""), Some(&of_table))
        .await?;
    assert_eq!(tag.as_deref(), Some("\"1\""));
    let stale = w
        .write(w.boss, "PUT", &path, Some("\"0\""), Some(&json!({})))
        .await?;
    assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED.as_u16());

    // A key left out is inherited again, and the version goes on.
    let (_, tag, body) = w
        .write(w.boss, "PUT", &path, None, Some(&json!({})))
        .await?;
    assert_eq!(tag.as_deref(), Some("\"2\""));
    assert_eq!(
        body["snapshot_expiry"]["keep_days"],
        number(30, "workspace", 30, 1, 3650)
    );
    assert_eq!(
        w.traces().await?,
        [
            "table.maintenance.update allowed",
            "table.maintenance.update allowed",
            "workspace.maintenance.update allowed",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_maintenance_number_under_its_floor_is_refused_by_name() -> TestResult {
    let w = world().await?;
    w.role(w.boss, "admin").await?;
    let table = w.table("2.json").await?;
    for path in [
        "maintenance".to_owned(),
        format!("tables/{table}/maintenance"),
    ] {
        for (bad, field) in [
            (
                json!({"snapshot_expiry": {"keep_days": 0}}),
                "snapshot_expiry.keep_days",
            ),
            (
                json!({"snapshot_expiry": {"keep_last": 10_001}}),
                "snapshot_expiry.keep_last",
            ),
            (
                json!({"orphans": {"older_than_days": 6}}),
                "orphans.older_than_days",
            ),
            (
                json!({"orphans": {"older_than_days": 4_294_967_303_i64}}),
                "orphans.older_than_days",
            ),
            (json!({"orphans": {"now": true}}), "now"),
        ] {
            let (status, _, body) = w.write(w.boss, "PUT", &path, None, Some(&bad)).await?;
            assert_eq!(status, 400, "{path} {bad}: {body}");
            assert!(body.to_string().contains(field), "{path} {bad}: {body}");
        }
        assert_eq!(w.ok(w.boss, &path).await?["version"], 0);
    }
    Ok(())
}

#[tokio::test]
async fn maintenance_settings_take_manage_and_a_table_that_krishiv_cleans() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let view = w.object(w.schema, "view", "relation", "v").await?;
    let path = format!("tables/{table}/maintenance");
    let days = json!({"snapshot_expiry": {"keep_days": 30}});
    w.enter().await?;

    assert_eq!(w.get(w.reader, &path).await?.0, 404);
    w.grant(w.reader, "WRITE", "table", table).await?;
    assert_eq!(w.get(w.reader, &path).await?.0, 403);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.ok(w.reader, &path).await?["can_change"], false);
    let refused = w.write(w.reader, "PUT", &path, None, Some(&days)).await?;
    assert_eq!(refused.0, 403);
    w.grant(w.reader, "MANAGE", "table", table).await?;
    assert_eq!(w.ok(w.reader, &path).await?["can_change"], true);
    let set = w.write(w.reader, "PUT", &path, None, Some(&days)).await?;
    assert_eq!(set.0, 200, "{}", set.2);

    // The workspace's are read by every member and changed by an admin.
    assert_eq!(w.ok(w.reader, "maintenance").await?["can_change"], false);
    // Who may not change them learns that, not what is wrong with the body.
    let bad = json!({"snapshot_expiry": {"keep_days": 0}});
    let refused = w
        .write(w.reader, "PUT", "maintenance", None, Some(&bad))
        .await?;
    assert_eq!(refused.0, 403);
    assert_eq!(
        w.traces().await?,
        [
            "table.maintenance.update allowed",
            "table.maintenance.update denied",
            "table.read denied",
            "workspace.maintenance.update denied",
        ]
    );

    let of_view = format!("tables/{view}/maintenance");
    assert_eq!(w.get(w.boss, &of_view).await?.0, 404);
    assert_eq!(
        w.write(w.boss, "PUT", &of_view, None, Some(&days)).await?.0,
        404
    );
    w.run(
        "UPDATE tables SET managed = false WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
        table,
    )
    .await?;
    let external = w.ok(w.boss, &path).await?;
    assert_eq!(
        (&external["applies"], &external["can_change"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(
        w.write(w.boss, "PUT", &path, None, Some(&days)).await?.0,
        409
    );
    Ok(())
}

#[tokio::test]
async fn the_alert_events_come_newest_first_and_name_only_what_the_caller_sees() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let hidden = w.object(w.schema, "view", "relation", "v").await?;
    w.enter().await?;
    let add = |kind: &str, at: &str, end: &str| {
        format!(
            "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, resolved_at, \
                                       subject_kind, subject_id, figures) \
             VALUES ($1, $2, $3::uuid::text, 'A rule', '{kind}', '{at}', {end}, 'table', $3::uuid::text, \
                     '{{\"n\": 1}}')"
        )
    };
    w.run(
        &add(
            "table_late",
            "2026-01-01T00:00:00Z",
            "'2026-01-01T01:00:00Z'",
        ),
        table,
    )
    .await?;
    w.run(
        &add("table_volume_drop", "2026-01-02T00:00:00Z", "NULL"),
        table,
    )
    .await?;
    // A subject that is no table the caller may see.
    w.run(
        &add("table_small_load", "2026-01-03T00:00:00Z", "NULL"),
        hidden,
    )
    .await?;
    w.run(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, subject_id, \
                                   figures) \
         VALUES ($1, $2, 'r1', 'Refusals', 'access_refused', '2026-01-04T00:00:00Z', 'principal', $3::uuid::text, '{}')",
        w.boss,
    )
    .await?;
    let kinds = |body: &Value| -> Vec<String> {
        body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["kind"].as_str().map(str::to_owned))
            .collect()
    };
    let all = [
        "access_refused",
        "table_small_load",
        "table_volume_drop",
        "table_late",
    ];

    // The list is every member's; what an event is about is not.
    let seen = w.ok(w.reader, "alert-events").await?;
    assert_eq!(kinds(&seen), all);
    for event in seen["items"].as_array().into_iter().flatten() {
        assert_eq!(event["subject_hidden"], true, "{event}");
        assert_eq!(event["subject_id"], Value::Null, "{event}");
        assert_eq!(event["figures"], Value::Null, "{event}");
    }
    // The rule of a table is the table; another rule's id tells nothing.
    assert_eq!(seen["items"][0]["rule_id"], "r1");
    assert_eq!(seen["items"][2]["rule_id"], Value::Null);
    assert_eq!(seen["items"][2]["rule_name"], Value::Null);
    let of_table = format!("alert-events?rule={table}");
    assert_eq!(
        kinds(&w.ok(w.reader, &of_table).await?),
        Vec::<String>::new()
    );

    // Seen by a grant that does not read: named, without the numbers.
    w.grant(w.reader, "WRITE", "table", table).await?;
    let seen = w.ok(w.reader, &of_table).await?;
    assert_eq!(kinds(&seen), all[2..]);
    assert_eq!(seen["items"][0]["subject_id"], table.to_string());
    assert_eq!(seen["items"][0]["subject_hidden"], false);
    assert_eq!(seen["items"][0]["figures"], Value::Null);
    w.grant(w.reader, "READ", "table", table).await?;
    let seen = w.ok(w.reader, &of_table).await?;
    assert_eq!(seen["items"][0]["figures"]["n"], 1);
    assert_eq!(seen["items"][0]["resolved_at"], Value::Null);
    assert!(seen["items"][1]["resolved_at"].is_string());

    // The filters and the pages.
    let open = w.ok(w.boss, "alert-events?state=open").await?;
    assert_eq!(kinds(&open), all[..3]);
    let ended = w.ok(w.boss, "alert-events?state=resolved").await?;
    assert_eq!(kinds(&ended), all[3..]);
    let refused = w.get(w.boss, "alert-events?state=new").await?.0;
    assert!((400..500).contains(&refused), "{refused}");
    let mut paged = Vec::new();
    let mut path = "alert-events?page_size=3".to_owned();
    for _ in 0..3 {
        let page = w.ok(w.reader, &path).await?;
        paged.extend(kinds(&page));
        let Some(token) = page["next_page_token"].as_str() else {
            break;
        };
        path = format!("alert-events?page_size=3&page_token={token}");
    }
    assert_eq!(paged, all);

    // A mute ends what is open.
    assert_eq!(w.mute(w.boss, table, true).await?.0, 200);
    let open = w.ok(w.boss, "alert-events?state=open").await?;
    assert_eq!(kinds(&open), all[..2]);
    Ok(())
}

#[tokio::test]
async fn an_alerts_events_name_it_only_to_who_may_read_the_alert() -> TestResult {
    let w = world().await?;
    let alert = AlertId::from_uuid(Uuid::new_v4());
    w.run(
        "INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, \
                             query_version, created_by) \
         VALUES ($1, $2, $3, 'few_orders', '{}', $3, $3, '{}', 1, $3)",
        alert.as_uuid(),
    )
    .await?;
    for (subject, at) in [("alert", 1), ("alert_run_as", 2)] {
        w.run(
            &format!(
                "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
                                           subject_id, figures) \
                 SELECT $1, $2, '{alert}', name, 'chart', '2026-01-0{at}T00:00:00Z', '{subject}', '{alert}', '{{}}' \
                 FROM alerts WHERE id = $3"
            ),
            alert.as_uuid(),
        )
        .await?;
    }
    let of_alert = format!("alert-events?rule={alert}");

    // A member who may not read it learns that something fired, not what.
    let seen = w.ok(w.reader, "alert-events").await?;
    assert_eq!(seen["items"].as_array().map(Vec::len), Some(2));
    for event in seen["items"].as_array().into_iter().flatten() {
        assert_eq!(event["subject_hidden"], true, "{event}");
        for key in ["rule_id", "rule_name", "subject_id", "figures"] {
            assert_eq!(event[key], Value::Null, "{event}");
        }
    }
    assert_eq!(w.ok(w.reader, &of_alert).await?["items"], json!([]));

    // Its creator reads it, and so does an admin of the workspace.
    w.role(w.boss, "admin").await?;
    let creator = "UPDATE alerts SET created_by = $3 WHERE org_id = $1 AND workspace_id = $2";
    w.run(creator, w.reader).await?;
    for who in [w.reader, w.boss] {
        let seen = w.ok(who, &of_alert).await?;
        assert_eq!(seen["items"][0]["subject_kind"], "alert_run_as");
        assert_eq!(seen["items"][1]["subject_kind"], "alert");
        for event in seen["items"].as_array().into_iter().flatten() {
            assert_eq!(event["subject_hidden"], false, "{event}");
            assert_eq!(event["rule_name"], "few_orders", "{event}");
            assert_eq!(event["rule_id"], alert.to_string(), "{event}");
            assert_eq!(event["subject_id"], alert.to_string(), "{event}");
        }
    }

    // On one list, page by page, the reader sees their own alert and nothing of somebody else's.
    let other = AlertId::from_uuid(Uuid::new_v4());
    w.run(
        "INSERT INTO alerts (org_id, workspace_id, id, name, document, run_as, query_id, query_document, \
                             query_version, created_by) \
         VALUES ($1, $2, $3, 'secret_plan', '{}', $3, $3, '{}', 1, $3)",
        other.as_uuid(),
    )
    .await?;
    w.run(
        &format!(
            "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
                                       subject_id, figures) \
             SELECT $1, $2, '{other}', name, 'chart', '2026-01-03T00:00:00Z', 'alert', '{other}', '{{}}' \
             FROM alerts WHERE id = $3"
        ),
        other.as_uuid(),
    )
    .await?;
    let mut names = Vec::new();
    let mut path = "alert-events?page_size=1".to_owned();
    loop {
        let seen = w.ok(w.reader, &path).await?;
        names.push(seen["items"][0]["rule_name"].clone());
        let Some(token) = seen["next_page_token"].as_str() else {
            break;
        };
        path = format!("alert-events?page_size=1&page_token={token}");
    }
    assert_eq!(
        names,
        [json!(null), json!("few_orders"), json!("few_orders")]
    );
    // An alert the reader may not read and one that does not exist give the same answer.
    let unknown = AlertId::from_uuid(Uuid::new_v4());
    let answer = |id: AlertId| format!("alert-events?page_size=1&rule={id}");
    assert_eq!(
        w.ok(w.reader, &answer(other)).await?,
        w.ok(w.reader, &answer(unknown)).await?
    );
    Ok(())
}

#[tokio::test]
async fn a_comment_changes_by_version_and_leaves_a_record_and_an_event() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    w.enter().await?;
    let note = json!({"comment": "raw"});
    assert_eq!(w.patch(w.reader, table, None, &note).await?.0, 404);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.patch(w.reader, table, None, &note).await?.0, 403);

    let (status, tag, body) = w.patch(w.boss, table, Some("\"1\""), &note).await?;
    assert_eq!((status, tag.as_deref()), (200, Some("\"2\"")), "{body}");
    assert_eq!(
        (&body["comment"], &body["version"]),
        (&json!("raw"), &json!(2))
    );
    assert_eq!(body["columns"][0]["name"], "id");
    assert_eq!(
        w.patch(w.boss, table, Some("\"1\""), &note).await?.0,
        StatusCode::PRECONDITION_FAILED.as_u16()
    );
    // Nothing named, nothing changed.
    let (_, tag, body) = w.patch(w.boss, table, None, &json!({})).await?;
    assert_eq!(
        (tag.as_deref(), &body["comment"]),
        (Some("\"2\""), &json!("raw"))
    );
    let (_, tag, body) = w
        .patch(w.boss, table, None, &json!({"comment": null}))
        .await?;
    assert_eq!(
        (tag.as_deref(), &body["comment"]),
        (Some("\"3\""), &Value::Null)
    );
    for bad in ["a\0".to_owned(), "x".repeat(4_001)] {
        let bad = w
            .patch(w.boss, table, None, &json!({"comment": bad}))
            .await?;
        assert_eq!(bad.0, 400);
    }
    assert_eq!(
        w.traces().await?,
        [
            "object.update allowed",
            "object.update allowed",
            "object.update denied",
            // The stale `If-Match`: allowed, then refused.
            "object.update failed",
            "object.altered 2",
            "object.altered 3",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn nobody_changes_what_lies_in_the_system_catalog() -> TestResult {
    let w = world().await?;
    let (system, access) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(system, "system", "system", Some("system"))
        .await?;
    w.schema(access, system, "access", None).await?;
    let audit = w.object(access, "view", "relation", "audit").await?;
    let answer = w
        .patch(w.boss, audit, None, &json!({"comment": "mine"}))
        .await?;
    assert_eq!(answer.0, 403);
    // Nobody can grant it: no hint, no record.
    assert!(!answer.2.to_string().contains("owner"), "{}", answer.2);
    let table = w.object(access, "table", "relation", "events").await?;
    let days = json!({"snapshot_expiry": {"keep_days": 30}});
    let path = format!("tables/{table}/maintenance");
    let answer = w.write(w.boss, "PUT", &path, None, Some(&days)).await?;
    assert_eq!(answer.0, 403, "{}", answer.2);
    assert!(w.traces().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_full_page_tells_nothing_of_the_hidden_rows_behind_it() -> TestResult {
    // `USE` on a catalog shows its schemas; the viewer role shows every catalog and no schema.
    for viewer in [false, true] {
        let w = world().await?;
        if viewer {
            w.role(w.reader, "viewer").await?;
            w.grant(w.reader, "USE", "schema", w.schema).await?;
        } else {
            w.enter().await?;
        }
        for name in ["a", "c"] {
            let id = w.object(w.schema, "view", "relation", name).await?;
            w.grant(w.reader, "READ", "view", id).await?;
        }
        let objects = format!("schemas/{}/objects", w.schema);
        let parents = if viewer {
            format!("catalogs/{}/schemas", w.catalog)
        } else {
            "catalogs".to_owned()
        };
        let lists = [(parents, 1), (objects.clone(), 2)];
        let mut before = Vec::new();
        for (list, size) in &lists {
            let page = w.ok(w.reader, &format!("{list}?page_size={size}")).await?;
            assert_eq!(names(&page).len(), *size, "{list}");
            assert!(page.get("next_page_token").is_none(), "{list}");
            before.push(page);
        }

        w.catalog(Uuid::new_v4(), "zz", "managed", None).await?;
        w.schema(Uuid::new_v4(), w.catalog, "zz", None).await?;
        for name in ["b", "zz"] {
            w.object(w.schema, "view", "relation", name).await?;
        }
        for ((list, size), before) in lists.iter().zip(&before) {
            let page = w.ok(w.reader, &format!("{list}?page_size={size}")).await?;
            assert_eq!(&page, before, "{list}");
        }

        // A visible row behind a hidden one gives a token, and the next page has it.
        let path = format!("{objects}?page_size=1");
        let first = w.ok(w.reader, &path).await?;
        assert_eq!(names(&first), ["a"]);
        let token = first["next_page_token"].as_str().ok_or("no token")?;
        let last = w
            .ok(w.reader, &format!("{path}&page_token={token}"))
            .await?;
        assert_eq!(names(&last), ["c"]);
        assert!(last.get("next_page_token").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn a_written_token_answers_about_no_row_of_another_list() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    let (catalog, schema) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(catalog, "hidden", "managed", None).await?;
    w.schema(schema, catalog, "hidden", None).await?;
    let object = w.object(schema, "view", "relation", "secret").await?;
    let own = w.object(w.schema, "view", "relation", "v").await?;
    let now = krishiv_platform_types::clock::Clock::now(&SystemClock);
    let filters = krishiv_platform_api::page::filters_of(None);
    let objects = format!("schemas/{}/objects", w.schema);
    let schemas = format!("catalogs/{}/schemas", w.catalog);
    // A token without a name, or from before the lists went by the bytes of the names, says the same whatever its id is.
    for (list, id) in [
        (&objects, object),
        (&objects, Uuid::new_v4()),
        (&objects, own),
        (&schemas, schema),
        (&schemas, Uuid::new_v4()),
        (&schemas, w.schema),
    ] {
        for key in [
            vec!["bytes".into(), Value::Null, id.to_string().into()],
            vec![Value::Null, id.to_string().into()],
        ] {
            let token = krishiv_platform_api::page::encode(key, &filters, now);
            let path = format!("{list}?page_token={}", token.as_str());
            let (status, _, body) = w.get(w.reader, &path).await?;
            assert_eq!(status, 400, "{path}: {body}");
            assert!(body.to_string().contains("no longer valid"), "{body}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_functions_signature_takes_run_and_its_body_manage() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    let function = w.object(w.schema, "function", "function", "f").await?;
    w.run(
        r#"INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by)
           VALUES ($1, $2, $3, 'sql', '{"returns": "int"}', 'SELECT 1', $3)"#,
        function,
    )
    .await?;
    let path = format!("objects/{function}");
    assert_eq!(w.get(w.reader, &path).await?.0, 404);
    w.grant(w.reader, "RUN", "function", function).await?;
    let seen = w.ok(w.reader, &path).await?;
    assert_eq!(seen["details"]["language"], "sql");
    assert_eq!(seen["details"]["signature"], json!({"returns": "int"}));
    assert!(seen["details"].get("body").is_none(), "{seen}");
    let full = w.ok(w.boss, &path).await?;
    assert_eq!(full["details"]["signature"], json!({"returns": "int"}));
    assert_eq!(full["details"]["body"], "SELECT 1");
    let listed = w
        .ok(w.boss, &format!("schemas/{}/objects", w.schema))
        .await?;
    assert!(listed["items"][0]["details"].get("signature").is_none());

    // `RUN` on the schema flows to its functions, and still shows no body.
    let other = w.object(w.schema, "function", "function", "g").await?;
    w.run(
        r#"INSERT INTO functions (org_id, workspace_id, object_id, language, signature, body, created_by)
           VALUES ($1, $2, $3, 'sql', '{"returns": "date"}', 'SELECT 2', $3)"#,
        other,
    )
    .await?;
    let other = format!("objects/{other}");
    assert_eq!(w.get(w.reader, &other).await?.0, 404);
    w.grant(w.reader, "RUN", "schema", w.schema).await?;
    let seen = w.ok(w.reader, &other).await?;
    assert_eq!(seen["details"]["signature"], json!({"returns": "date"}));
    assert!(seen["details"].get("body").is_none(), "{seen}");

    // `MANAGE` by a grant shows the body of that function only: the reader owns neither.
    w.grant(w.reader, "MANAGE", "function", function).await?;
    let managed = w.ok(w.reader, &path).await?;
    assert_eq!(managed["details"]["body"], "SELECT 1");
    let seen = w.ok(w.reader, &other).await?;
    assert!(seen["details"].get("body").is_none(), "{seen}");
    Ok(())
}

#[tokio::test]
async fn a_list_finds_what_lies_behind_ten_thousand_hidden_rows() -> TestResult {
    let w = world().await?;
    w.run(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
         SELECT $1, $2, gen_random_uuid(), $3, 'view', 'relation', k, k, o.owner_id, o.owner_id \
         FROM schemas o, generate_series(1, 10005) n, LATERAL (SELECT 'h' || lpad(n::text, 5, '0') AS k) x \
         WHERE o.id = $3",
        w.schema,
    )
    .await?;
    w.enter().await?;
    for name in ["a", "b", "z"] {
        let id = w.object(w.schema, "view", "relation", name).await?;
        w.grant(w.reader, "READ", "view", id).await?;
    }
    let path = format!("schemas/{}/objects?page_size=2", w.schema);
    let first = w.ok(w.reader, &path).await?;
    assert_eq!(names(&first), ["a", "b"]);
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    // The next page has the row behind them all, and nothing points at those between.
    let second = w
        .ok(w.reader, &format!("{path}&page_token={token}"))
        .await?;
    assert_eq!(names(&second), ["z"]);
    assert!(second.get("next_page_token").is_none());

    // Filters and lists do not share tokens.
    let other = format!("schemas/{}/objects?kind=view&page_token={token}", w.schema);
    assert_eq!(w.get(w.reader, &other).await?.0, 400);
    Ok(())
}

/// `READ` on a schema shows every view of it, and an index only to who manages the schema.
#[tokio::test]
async fn a_list_mixes_kinds_seen_whole_with_single_rows() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    for (kind, class, name) in [
        ("view", "relation", "a"),
        ("index", "index", "b"),
        ("view", "relation", "c"),
    ] {
        w.object(w.schema, kind, class, name).await?;
    }
    let path = format!("schemas/{}/objects", w.schema);
    assert!(names(&w.ok(w.reader, &path).await?).is_empty());
    w.grant(w.reader, "READ", "schema", w.schema).await?;
    assert_eq!(names(&w.ok(w.reader, &path).await?), ["a", "c"]);
    let first = w.ok(w.reader, &format!("{path}?page_size=1")).await?;
    assert_eq!(names(&first), ["a"]);
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    let last = w
        .ok(w.reader, &format!("{path}?page_size=1&page_token={token}"))
        .await?;
    assert_eq!(names(&last), ["c"]);
    assert!(last.get("next_page_token").is_none());
    let indexes = w.ok(w.reader, &format!("{path}?kind=index")).await?;
    assert!(names(&indexes).is_empty());
    assert_eq!(names(&w.ok(w.boss, &path).await?), ["a", "b", "c"]);
    Ok(())
}

#[tokio::test]
async fn a_drop_takes_manage_and_leaves_the_securable_in_the_trash() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    w.enter().await?;
    let path = format!("objects/{table}");
    // Hidden: absent, and no record.
    assert_eq!(w.write(w.reader, "DELETE", &path, None, None).await?.0, 404);
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(w.write(w.reader, "DELETE", &path, None, None).await?.0, 403);
    assert_eq!(
        w.write(w.boss, "DELETE", &path, Some("\"7\""), None)
            .await?
            .0,
        StatusCode::PRECONDITION_FAILED.as_u16()
    );
    let (status, _, body) = w
        .write(w.boss, "DELETE", &path, Some("\"1\""), None)
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({"id": table.to_string(), "kind": "table", "full_name": "main.sales.Orders", "in_trash": true})
    );
    assert_eq!(w.get(w.boss, &path).await?.0, 404);
    assert_eq!(w.write(w.boss, "DELETE", &path, None, None).await?.0, 404);
    assert_eq!(
        w.traces().await?,
        [
            "object.drop allowed",
            "object.drop denied",
            "object.dropped 2"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_schema_or_catalog_with_live_children_drops_only_with_cascade() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let schema = format!("schemas/{}", w.schema);
    let (status, _, body) = w.write(w.boss, "DELETE", &schema, None, None).await?;
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("conflict")),
        "{body}"
    );
    assert!(body.to_string().contains("cascade=true"), "{body}");
    let (status, _, body) = w
        .write(
            w.boss,
            "DELETE",
            &format!("{schema}?cascade=true"),
            None,
            None,
        )
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["kind"], &body["in_trash"]),
        (&json!("schema"), &json!(true))
    );
    assert_eq!(w.get(w.boss, &format!("objects/{table}")).await?.0, 404);
    // The workspace's default catalog is never dropped, nor a person's own schema; nothing is recorded.
    let main = format!("catalogs/{}?cascade=true", w.catalog);
    assert_eq!(w.write(w.boss, "DELETE", &main, None, None).await?.0, 403);
    let mine = Uuid::new_v4();
    w.schema(mine, w.catalog, "mine", Some(w.boss)).await?;
    let mine = format!("schemas/{mine}");
    assert_eq!(w.write(w.boss, "DELETE", &mine, None, None).await?.0, 403);
    // An object holds nothing: `cascade` on it is a mistake, said as such.
    let object = format!("objects/{table}?cascade=true");
    assert_eq!(w.write(w.boss, "DELETE", &object, None, None).await?.0, 400);
    let (other, far) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(other, "other", "managed", None).await?;
    w.schema(far, other, "far", None).await?;
    // Its only schema goes with it.
    let catalog = format!("catalogs/{other}");
    assert_eq!(
        w.write(w.boss, "DELETE", &catalog, None, None).await?.0,
        409
    );
    let (status, _, body) = w
        .write(
            w.boss,
            "DELETE",
            &format!("{catalog}?cascade=true"),
            None,
            None,
        )
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["full_name"], "other");
    assert_eq!(w.get(w.boss, &format!("schemas/{far}")).await?.0, 404);
    assert_eq!(
        w.traces().await?,
        [
            "catalog.drop allowed",
            "schema.drop allowed",
            "object.dropped 2",
            "object.dropped 2",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_schema_is_created_with_the_create_right_and_a_taken_name_is_a_conflict() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    let path = format!("catalogs/{}/schemas", w.catalog);
    let body = json!({"name": "Ops", "comment": "runs"});
    assert_eq!(
        w.write(w.reader, "POST", &path, None, Some(&body)).await?.0,
        403
    );
    w.grant_create(w.reader, "schema", "catalog", w.catalog)
        .await?;
    let (status, _, made) = w.write(w.reader, "POST", &path, None, Some(&body)).await?;
    assert_eq!(status, 201, "{made}");
    assert_eq!(
        (
            &made["name"],
            &made["comment"],
            &made["owner"],
            &made["version"]
        ),
        (
            &json!("Ops"),
            &json!("runs"),
            &json!(w.reader.to_string()),
            &json!(1)
        )
    );
    let id = made["id"].as_str().ok_or("no id")?;
    assert_eq!(
        w.ok(w.reader, &format!("schemas/{id}")).await?["name"],
        "Ops"
    );
    let again = w
        .write(w.reader, "POST", &path, None, Some(&json!({"name": "ops"})))
        .await?;
    assert_eq!(again.0, 409, "{}", again.2);
    let bad = w
        .write(
            w.boss,
            "POST",
            &path,
            None,
            Some(&json!({"name": "x".repeat(300)})),
        )
        .await?;
    assert_eq!(bad.0, 400, "{}", bad.2);
    assert_eq!(
        w.traces().await?,
        [
            "schema.create allowed",
            "schema.create denied",
            "schema.created 1"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_volume_is_created_with_the_create_right_and_a_taken_name_is_a_conflict() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    let path = format!("schemas/{}/volumes", w.schema);
    let body = json!({"name": "Raw", "comment": "landing", "versions": true});
    assert_eq!(
        w.write(w.reader, "POST", &path, None, Some(&body)).await?.0,
        403
    );
    w.grant_create(w.reader, "volume", "schema", w.schema)
        .await?;
    let (status, _, made) = w.write(w.reader, "POST", &path, None, Some(&body)).await?;
    assert_eq!(status, 201, "{made}");
    assert_eq!(
        (&made["kind"], &made["full_name"], &made["comment"]),
        (
            &json!("volume"),
            &json!("main.sales.Raw"),
            &json!("landing")
        )
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (kind, location, versions): (String, String, bool) =
        sqlx::query_as("SELECT kind, location, versions FROM volumes")
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!((kind.as_str(), versions), ("managed", true));
    let prefix = format!("o/{}/w/{}/c/{}/v/", w.org, w.ws, w.catalog);
    assert!(
        location.starts_with(&prefix) && location.ends_with('/'),
        "{location}"
    );
    let again = w
        .write(w.reader, "POST", &path, None, Some(&json!({"name": "raw"})))
        .await?;
    assert_eq!(again.0, 409, "{}", again.2);
    let bad = w
        .write(
            w.boss,
            "POST",
            &path,
            None,
            Some(&json!({"name": "x".repeat(300)})),
        )
        .await?;
    assert_eq!(bad.0, 400, "{}", bad.2);
    assert_eq!(
        w.traces().await?,
        [
            "object.create allowed",
            "object.create denied",
            "object.created 1"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_catalogs_and_a_schemas_comment_change_by_version() -> TestResult {
    let w = world().await?;
    w.enter().await?;
    let note = json!({"comment": "kept"});
    for path in [
        format!("catalogs/{}", w.catalog),
        format!("schemas/{}", w.schema),
    ] {
        assert_eq!(
            w.write(w.reader, "PATCH", &path, None, Some(&note))
                .await?
                .0,
            403
        );
        let (status, tag, body) = w
            .write(w.boss, "PATCH", &path, Some("\"1\""), Some(&note))
            .await?;
        assert_eq!((status, tag.as_deref()), (200, Some("\"2\"")), "{body}");
        assert_eq!(body["comment"], "kept");
        let stale = w
            .write(w.boss, "PATCH", &path, Some("\"1\""), Some(&note))
            .await?;
        assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED.as_u16());
        let long = json!({"comment": "x".repeat(4_001)});
        assert_eq!(
            w.write(w.boss, "PATCH", &path, None, Some(&long)).await?.0,
            400
        );
    }
    assert_eq!(
        w.traces().await?,
        [
            "catalog.update allowed",
            "catalog.update denied",
            "schema.update allowed",
            "schema.update denied",
            "object.altered 2",
            "object.altered 2",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_rename_keeps_the_id_and_moves_only_within_the_catalog() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let (ops, other, far) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    w.schema(ops, w.catalog, "ops", None).await?;
    w.object(ops, "view", "relation", "Taken").await?;
    w.catalog(other, "other", "managed", None).await?;
    w.schema(far, other, "far", None).await?;
    let path = format!("objects/{table}:rename");
    let (status, _, body) = w
        .write(w.boss, "POST", &path, None, Some(&json!({"name": "Sales"})))
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["id"], &body["full_name"], &body["version"]),
        (
            &json!(table.to_string()),
            &json!("main.sales.Sales"),
            &json!(2)
        )
    );
    let taken = json!({"name": "taken", "schema_id": ops.to_string()});
    assert_eq!(
        w.write(w.boss, "POST", &path, None, Some(&taken)).await?.0,
        409
    );
    let away = json!({"name": "Sales", "schema_id": far.to_string()});
    assert_eq!(
        w.write(w.boss, "POST", &path, None, Some(&away)).await?.0,
        400
    );
    let moved = json!({"name": "Orders", "schema_id": ops.to_string()});
    let (status, _, body) = w
        .write(w.boss, "POST", &path, Some("\"2\""), Some(&moved))
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["schema_id"], &body["full_name"]),
        (&json!(ops.to_string()), &json!("main.ops.Orders"))
    );
    w.enter().await?;
    w.grant(w.reader, "READ", "table", table).await?;
    assert_eq!(
        w.write(w.reader, "POST", &path, None, Some(&moved))
            .await?
            .0,
        403
    );
    assert_eq!(
        w.traces().await?,
        [
            "object.rename allowed",
            "object.rename allowed",
            "object.rename denied",
            "object.renamed 2",
            "object.renamed 3"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn nobody_drops_or_creates_in_the_system_catalog() -> TestResult {
    let w = world().await?;
    let (system, access) = (Uuid::new_v4(), Uuid::new_v4());
    w.catalog(system, "system", "system", Some("system"))
        .await?;
    w.schema(access, system, "access", None).await?;
    let audit = w.object(access, "view", "relation", "audit").await?;
    for (method, path, body) in [
        ("DELETE", format!("objects/{audit}"), None),
        ("DELETE", format!("schemas/{access}?cascade=true"), None),
        ("DELETE", format!("catalogs/{system}?cascade=true"), None),
        (
            "POST",
            format!("catalogs/{system}/schemas"),
            Some(json!({"name": "mine"})),
        ),
        (
            "PATCH",
            format!("schemas/{access}"),
            Some(json!({"comment": "mine"})),
        ),
        (
            "POST",
            format!("objects/{audit}:rename"),
            Some(json!({"name": "mine"})),
        ),
    ] {
        let answer = w.write(w.boss, method, &path, None, body.as_ref()).await?;
        assert_eq!(answer.0, 403, "{method} {path}: {}", answer.2);
    }
    assert!(w.traces().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_catalog_is_created_by_who_may_create_one_and_a_taken_name_is_a_conflict() -> TestResult {
    let w = world().await?;
    let body = json!({"name": "Finance", "comment": "books"});
    assert_eq!(
        w.write(w.reader, "POST", "catalogs", None, Some(&body))
            .await?
            .0,
        403
    );
    w.grant_create(w.reader, "catalog", "workspace", w.ws)
        .await?;
    let (status, _, made) = w
        .write(w.reader, "POST", "catalogs", None, Some(&body))
        .await?;
    assert_eq!(status, 201, "{made}");
    assert_eq!(
        (
            &made["name"],
            &made["kind"],
            &made["comment"],
            &made["owner"]
        ),
        (
            &json!("Finance"),
            &json!("managed"),
            &json!("books"),
            &json!(w.reader.to_string())
        )
    );
    let id = made["id"].as_str().ok_or("no id")?;
    assert_eq!(
        w.ok(w.reader, &format!("catalogs/{id}")).await?["name"],
        "Finance"
    );
    let again = w
        .write(
            w.reader,
            "POST",
            "catalogs",
            None,
            Some(&json!({"name": "finance"})),
        )
        .await?;
    assert_eq!(again.0, 409, "{}", again.2);
    let bad = w
        .write(
            w.reader,
            "POST",
            "catalogs",
            None,
            Some(&json!({"name": ""})),
        )
        .await?;
    assert_eq!(bad.0, 400, "{}", bad.2);
    assert_eq!(
        w.traces().await?,
        [
            "catalog.create allowed",
            "catalog.create denied",
            "catalog.created 1"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_move_by_who_manages_the_source_schema_answers_the_moved_object() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let ops = Uuid::new_v4();
    w.schema(ops, w.catalog, "ops", None).await?;
    w.enter().await?;
    w.grant(w.reader, "MANAGE", "schema", w.schema).await?;
    w.grant(w.reader, "USE", "schema", ops).await?;
    let path = format!("objects/{table}:rename");
    let moved = json!({"name": "Orders", "schema_id": ops.to_string()});
    // Without the right to create there: refused, and recorded.
    assert_eq!(
        w.write(w.reader, "POST", &path, None, Some(&moved))
            .await?
            .0,
        403
    );
    w.grant_create(w.reader, "table", "schema", ops).await?;
    let stale = w
        .write(w.reader, "POST", &path, Some("\"9\""), Some(&moved))
        .await?;
    assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED.as_u16());
    // The right came from the source schema, so the moved table may be out of the caller's sight: still the answer.
    let (status, _, body) = w
        .write(w.reader, "POST", &path, Some("\"1\""), Some(&moved))
        .await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["full_name"], "main.ops.Orders");
    let nowhere = json!({"name": "Orders", "schema_id": Uuid::new_v4().to_string()});
    assert_eq!(
        w.write(w.boss, "POST", &path, None, Some(&nowhere))
            .await?
            .0,
        400
    );
    Ok(())
}

#[tokio::test]
async fn a_repeated_request_with_its_key_answers_the_first_answer_again() -> TestResult {
    let w = world().await?;
    let ws = WorkspaceId::from_uuid(w.ws);
    let send = |key: &str| -> Result<Request<Body>, Box<dyn Error>> {
        Ok(
            Request::post(format!("/api/v1/w/{ws}/catalogs/{}/schemas", w.catalog))
                .header("content-type", "application/json")
                .header("idempotency-key", key)
                .body(Body::from(json!({"name": "once"}).to_string()))?,
        )
    };
    let first = w.send(w.boss, send("k-1")?).await?;
    assert_eq!(first.0, 201, "{}", first.2);
    let again = w.send(w.boss, send("k-1")?).await?;
    assert_eq!((again.0, &again.2), (201, &first.2));
    // Another key is another request: the name is taken now.
    assert_eq!(w.send(w.boss, send("k-2")?).await?.0, 409);
    Ok(())
}
