// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of zero-copy branches as `platformd` decides them (bundle C2): who creates, sees and discards one, its
//! life and number, and what a change leaves in the audit log, the outbox and the operations.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::branch_routes::{entries, mount_branches};
use krishiv_platform_catalog::branches::expiry::BranchExpiry;
use krishiv_platform_catalog::branches::store;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{BranchId, PlatformId, WorkspaceId};
use platformd::trash::branch_routes;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Answer = (u16, Value);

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

    async fn grant(&self, to: Uuid, verb: &str, on: &str, id: &str) -> TestResult {
        let (verb, kind) = verb.split_once(' ').unwrap_or((verb, ""));
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id)
        .bind(verb)
        .bind(kind)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `USE` for `to` on `main` and `sales`.
    async fn enter(&self, to: Uuid) -> TestResult {
        self.grant(to, "USE", "catalog", &self.catalog.to_string())
            .await?;
        self.grant(to, "USE", "schema", &self.schema.to_string())
            .await
    }

    /// The right `CREATE BRANCH` on the workspace for `to`.
    async fn may_branch(&self, to: Uuid) -> TestResult {
        self.grant(to, "CREATE branch", "workspace", &self.ws.to_string())
            .await
    }

    async fn admin(&self, who: Uuid) -> TestResult {
        self.role(who, "admin").await
    }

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

    /// The ids of the `branch.discard` operations.
    async fn operations(&self) -> Result<Vec<String>, Box<dyn Error>> {
        self.texts(
            "SELECT id::text FROM operations WHERE workspace_id = $1 AND kind = 'branch.discard'",
            self.ws,
        )
        .await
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
        Ok(mount_branches(router, &branch_routes(store))?.finish((), FrameConfig::default())?)
    }

    /// A request on `/branches{rest}`, with `key` its idempotency key.
    async fn send(
        &self,
        who: Uuid,
        method: Method,
        rest: &str,
        body: Option<&Value>,
        key: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/branches{rest}"));
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn get(&self, who: Uuid, rest: &str) -> Result<Answer, Box<dyn Error>> {
        self.send(who, Method::GET, rest, None, None).await
    }

    async fn create(&self, who: Uuid, body: &Value) -> Result<Answer, Box<dyn Error>> {
        self.send(who, Method::POST, "", Some(body), None).await
    }

    async fn discard(&self, who: Uuid, branch: &str) -> Result<Answer, Box<dyn Error>> {
        self.send(who, Method::DELETE, &format!("/{branch}"), None, None)
            .await
    }

    /// The names of the branches `who` sees with `query`.
    async fn names(&self, who: Uuid, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let (status, body) = self.get(who, query).await?;
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(body["next_page_token"], Value::Null, "{body}");
        Ok(body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["name"].as_str().map(str::to_owned))
            .collect())
    }

    /// Every branch's name and state, by name.
    async fn states(&self) -> Result<Vec<String>, Box<dyn Error>> {
        self.texts(
            "SELECT name || ' ' || state FROM branches WHERE workspace_id = $1 ORDER BY 1",
            self.ws,
        )
        .await
    }

    /// The only column of `sql`, whose `$1` is `id`, as texts.
    async fn texts(&self, sql: &str, id: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows)
    }
}

fn dev() -> Value {
    json!({"name": "dev", "scope": "workspace"})
}

fn of_table(name: &str, table: &str) -> Value {
    json!({"name": name, "scope": "table", "table": table})
}

/// The status and class of an answer.
fn class((status, body): &Answer) -> (u16, &str) {
    (*status, body["error"]["class"].as_str().unwrap_or_default())
}

#[tokio::test]
async fn a_workspace_branch_takes_create_branch_and_shows_to_every_member() -> TestResult {
    let w = world().await?;
    w.table("2.json").await?;
    let (status, body) = w.create(w.reader, &dev()).await?;
    assert_eq!(
        (status, &body["error"]["code"]),
        (403, &json!("permission_denied"))
    );
    w.may_branch(w.reader).await?;
    let (status, made) = w.create(w.reader, &dev()).await?;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["scope"], "workspace");
    assert_eq!(made["state"], "live");
    assert_eq!(made["warehouse"], "a@dev/workspace");
    assert_eq!(
        (&made["table_id"], &made["table_name"]),
        (&Value::Null, &Value::Null)
    );
    let at = |field: &str| {
        made[field]
            .as_str()
            .unwrap_or_default()
            .parse::<Timestamp>()
    };
    assert_eq!(
        at("expires_at")?.duration_since(at("created_at")?),
        SignedDuration::from_hours(14 * 24)
    );

    let id = made["id"].as_str().ok_or("no id")?;
    for key in [id, "dev", "DEV"] {
        assert_eq!(
            w.get(w.boss, &format!("/{key}")).await?,
            (200, made.clone()),
            "{key}"
        );
    }
    assert_eq!(w.names(w.boss, "").await?, ["dev"]);
    // The base was cut for the one table, and the refusal and the create are recorded.
    let uuid = id.parse::<BranchId>()?.as_uuid();
    let cut = w
        .texts(
            "SELECT base_metadata_location FROM branch_tables WHERE branch_id = $1",
            uuid,
        )
        .await?;
    assert_eq!(cut, ["s3://b/orders/metadata/2.json"]);
    let records = w
        .texts(
            "SELECT action || ' ' || outcome FROM audit_records WHERE workspace_id = $1 ORDER BY at, outcome DESC",
            w.ws,
        )
        .await?;
    assert_eq!(records, ["branch.create denied", "branch.create allowed"]);
    let events = w
        .texts(
            "SELECT type || ' ' || subject_type || ' ' || seq FROM outbox WHERE subject_id = $1",
            uuid,
        )
        .await?;
    assert_eq!(events, ["branch.created branch 1"]);
    Ok(())
}

#[tokio::test]
async fn an_admin_and_an_operator_hold_create_branch_by_role_and_a_viewer_does_not() -> TestResult {
    let w = world().await?;
    w.role(w.reader, "viewer").await?;
    let (status, refused) = w.create(w.reader, &dev()).await?;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (403, &json!("permission_denied"))
    );
    w.role(w.reader, "operator").await?;
    let (status, made) = w.create(w.reader, &dev()).await?;
    assert_eq!(status, 201, "{made}");
    w.admin(w.boss).await?;
    let mut other = dev();
    other["name"] = json!("dev-of-the-admin");
    let (status, made) = w.create(w.boss, &other).await?;
    assert_eq!(status, 201, "{made}");
    Ok(())
}

#[tokio::test]
async fn a_table_branch_takes_read_and_shows_to_who_sees_the_table() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    let by_name = of_table("fix", "main.sales.orders");
    // Hidden and absent alike.
    let (status, hidden) = w.create(w.reader, &by_name).await?;
    assert_eq!(status, 404, "{hidden}");
    let (status, _) = w
        .create(w.reader, &of_table("fix", "main.sales.none"))
        .await?;
    assert_eq!(status, 404);

    w.enter(w.reader).await?;
    w.grant(w.reader, "WRITE", "table", &table.to_string())
        .await?;
    let (status, _) = w.create(w.reader, &by_name).await?;
    assert_eq!(status, 403, "seen, not readable");
    w.grant(w.reader, "READ", "table", &table.to_string())
        .await?;
    let (status, made) = w.create(w.reader, &by_name).await?;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["table_id"], json!(table.to_string()));
    assert_eq!(made["table_name"], "main.sales.Orders");
    assert_eq!(made["warehouse"], "a@fix/main");
    let (status, _) = w
        .create(w.boss, &of_table("fix-2", &table.to_string()))
        .await?;
    assert_eq!(status, 201, "by id");
    w.may_branch(w.boss).await?;
    assert_eq!(w.create(w.boss, &dev()).await?.0, 201);

    assert_eq!(w.names(w.reader, "").await?, ["fix", "fix-2", "dev"]);
    assert_eq!(
        w.names(w.reader, "?table=main.sales.orders").await?,
        ["fix", "fix-2", "dev"]
    );
    // Without its rights on the table the reader has the workspace's branch only.
    w.run("DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 AND grantee_id = $3 AND object_type = 'table'", w.reader)
        .await?;
    assert_eq!(w.names(w.reader, "").await?, ["dev"]);
    assert_eq!(w.get(w.reader, "/fix").await?.0, 404);
    assert_eq!(w.discard(w.reader, "fix").await?.0, 404);
    assert_eq!(w.get(w.reader, "?table=main.sales.orders").await?.0, 404);
    Ok(())
}

#[tokio::test]
async fn a_branch_of_a_table_in_the_trash_is_its_creators_and_an_admins() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    w.enter(w.reader).await?;
    w.grant(w.reader, "READ", "table", &table.to_string())
        .await?;
    assert_eq!(
        w.create(w.reader, &of_table("mine", &table.to_string()))
            .await?
            .0,
        201
    );
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        table,
    )
    .await?;
    assert_eq!(w.names(w.reader, "").await?, ["mine"]);
    assert!(w.names(w.boss, "").await?.is_empty(), "the table's owner");
    w.admin(w.boss).await?;
    assert_eq!(w.names(w.boss, "").await?, ["mine"]);
    let (status, _) = w
        .create(w.reader, &of_table("more", &table.to_string()))
        .await?;
    assert_eq!(status, 404, "no branch of a dropped table");
    Ok(())
}

#[tokio::test]
async fn a_discard_is_the_creators_or_an_admins_and_answers_one_operation() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    let (_, made) = w.create(w.reader, &dev()).await?;
    let id = made["id"].as_str().ok_or("no id")?;
    let (status, refused) = w.discard(w.boss, "dev").await?;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (403, &json!("permission_denied"))
    );

    let (status, operation) = w.discard(w.reader, "dev").await?;
    assert_eq!(status, 202, "{operation}");
    assert_eq!(operation["kind"], "branch.discard");
    assert_eq!(operation["state"], "pending");
    assert_eq!(operation["target"], json!({"type": "branch", "id": id}));
    // By name it is gone and the name is free; by id it stays, and a second discard changes nothing.
    assert_eq!(w.get(w.reader, "/dev").await?.0, 404);
    let (_, old) = w.get(w.reader, &format!("/{id}")).await?;
    assert_eq!(old["state"], "discarding");
    assert_eq!(w.create(w.reader, &dev()).await?.0, 201);
    w.admin(w.boss).await?;
    let (status, again) = w.discard(w.boss, id).await?;
    assert_eq!((status, &again["id"]), (202, &operation["id"]));
    let events = w
        .texts(
            "SELECT type || ' ' || seq FROM outbox WHERE subject_id = $1 ORDER BY seq",
            id.parse::<BranchId>()?.as_uuid(),
        )
        .await?;
    assert_eq!(events, ["branch.created 1", "branch.discarded 2"]);
    Ok(())
}

#[tokio::test]
async fn a_create_is_refused_by_name_life_and_number() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    // Not managed, not Iceberg (so not managed either), and managed with no metadata file yet.
    let external = w.table("2.json").await?;
    let mut others = Vec::new();
    for (name, format, managed, metadata) in [
        ("delta", "delta", false, "'s3://b/d/_delta_log'"),
        ("empty", "iceberg", true, "NULL"),
    ] {
        let id = w.object(w.schema, "table", "relation", name).await?;
        w.run(
            &format!(
                "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
                                     stored_bytes, created_by) \
                 VALUES ($1, $2, $3, '{format}', 's3://b/{name}', {metadata}, {managed}, 0, $3)"
            ),
            id,
        )
        .await?;
        others.push(id.to_string());
    }
    w.run(
        "UPDATE tables SET managed = false WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
        external,
    )
    .await?;
    let far = (Timestamp::now() + SignedDuration::from_hours(91 * 24)).to_string();
    for (who, body) in [
        (w.reader, json!({"name": "1dev", "scope": "workspace"})),
        (
            w.reader,
            json!({"name": "dev", "scope": "workspace", "expires_at": far}),
        ),
        (
            w.reader,
            json!({"name": "dev", "scope": "workspace", "expires_at": "2020-01-01T00:00:00Z"}),
        ),
        (w.reader, json!({"name": "dev", "scope": "table"})),
        (
            w.reader,
            json!({"name": "dev", "scope": "workspace", "table": "a.b.c"}),
        ),
        (w.reader, of_table("dev", "a..c")),
        (w.boss, of_table("dev", &external.to_string())),
        (w.boss, of_table("dev", &others[0])),
        (w.boss, of_table("dev", &others[1])),
    ] {
        let (status, answer) = w.create(who, &body).await?;
        assert_eq!(
            (status, &answer["error"]["code"]),
            (400, &json!("invalid_request")),
            "{body}: {answer}"
        );
    }
    let reserved = w
        .create(w.reader, &json!({"name": "Main", "scope": "workspace"}))
        .await?;
    assert_eq!(class(&reserved), (400, "KRISHIV_NAME_RESERVED"));

    assert_eq!(w.create(w.reader, &dev()).await?.0, 201);
    let taken = w
        .create(w.reader, &json!({"name": "DEV", "scope": "workspace"}))
        .await?;
    assert_eq!(class(&taken), (409, "KRISHIV_BRANCH_EXISTS"));
    w.run(
        "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at) \
         SELECT $1, $2, gen_random_uuid(), 'b' || n, 'b' || n, 'workspace', $3, now() + interval '1 day' \
         FROM generate_series(2, 50) n",
        w.boss,
    )
    .await?;
    let many = w
        .create(w.reader, &json!({"name": "one-more", "scope": "workspace"}))
        .await?;
    assert_eq!(class(&many), (409, "KRISHIV_TOO_MANY_BRANCHES"));
    Ok(())
}

#[tokio::test]
async fn a_create_sent_again_with_its_key_answers_the_same_branch() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    let key = Some("5d0f6c1e-dev");
    let first = w
        .send(w.reader, Method::POST, "", Some(&dev()), key)
        .await?;
    assert_eq!(first.0, 201, "{}", first.1);
    let again = w
        .send(w.reader, Method::POST, "", Some(&dev()), key)
        .await?;
    assert_eq!(again, first);
    Ok(())
}

#[tokio::test]
async fn the_list_pages_and_a_full_page_tells_nothing_of_a_hidden_branch_behind_it() -> TestResult {
    let w = world().await?;
    let table = w.table("2.json").await?;
    w.may_branch(w.reader).await?;
    for name in ["a", "b"] {
        let body = json!({"name": name, "scope": "workspace"});
        assert_eq!(w.create(w.reader, &body).await?.0, 201);
    }
    let (_, first) = w.get(w.reader, "?page_size=1").await?;
    let token = first["next_page_token"].as_str().ok_or("no token")?;
    assert_eq!(first["items"][0]["name"], "a");
    let (_, second) = w
        .get(w.reader, &format!("?page_size=1&page_token={token}"))
        .await?;
    assert_eq!(second["items"][0]["name"], "b");
    assert_eq!(second["next_page_token"], Value::Null);

    let (_, before) = w.get(w.reader, "?page_size=2").await?;
    assert_eq!(
        w.create(w.boss, &of_table("hidden", &table.to_string()))
            .await?
            .0,
        201
    );
    let (_, after) = w.get(w.reader, "?page_size=2").await?;
    assert_eq!(after, before);
    let (status, _) = w
        .get(w.reader, &format!("?page_size=1&page_token={token}x"))
        .await?;
    assert_eq!(status, 400);
    Ok(())
}

/// The steps of the expiry sweep at `now`, each in a loop transaction, until it is done; how many it took.
async fn swept(w: &World, sweep: &BranchExpiry, now: Timestamp) -> Result<usize, Box<dyn Error>> {
    for steps in 1..=10 {
        let mut tx = w.db.store.cross_organization().await?;
        let step = sweep.run(&mut tx, now).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(steps);
        }
    }
    Err("the sweep does not end".into())
}

#[tokio::test]
async fn the_sweep_discards_the_branches_past_their_time_and_no_other() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    let table = w.table("1.json").await?;
    w.enter(w.reader).await?;
    w.grant(w.reader, "READ", "table", &table.to_string())
        .await?;
    let start = Timestamp::now();
    let soon = start + SignedDuration::from_hours(1);
    for (name, body) in [
        ("dev", dev()),
        ("fix", of_table("fix", "main.sales.orders")),
        ("later", json!({"name": "later", "scope": "workspace"})),
    ] {
        let mut body = body;
        if name != "later" {
            body["expires_at"] = json!(soon.to_string());
        }
        let (status, made) = w.create(w.reader, &body).await?;
        assert_eq!(status, 201, "{made}");
    }
    let sweep = BranchExpiry::new(w.db.store.clone()).with_batch(1);
    assert_eq!(sweep.name(), "catalog.branch_expiry");
    assert_eq!(sweep.period(), SignedDuration::from_mins(1));
    assert_eq!(swept(&w, &sweep, start).await?, 1);
    assert_eq!(w.states().await?, ["dev live", "fix live", "later live"]);

    // A commit through the branch holds its row: the sweep does not wait for it, the next run takes the branch.
    let mut commit = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("SELECT 1 FROM branches FOR SHARE")
        .execute(&mut *commit)
        .await?;
    let after = soon + SignedDuration::from_secs(1);
    assert_eq!(swept(&w, &sweep, after).await?, 1);
    assert_eq!(w.states().await?, ["dev live", "fix live", "later live"]);
    commit.rollback().await?;

    // One a step, then a step that finds none.
    assert_eq!(swept(&w, &sweep, after).await?, 3);
    assert_eq!(
        w.states().await?,
        ["dev discarding", "fix discarding", "later live"]
    );
    assert_eq!(swept(&w, &sweep, after).await?, 1);

    // What an asked discard leaves, with the sweep in the place of a principal and no operation.
    let events = w
        .texts(
            "SELECT (data::jsonb->>'name') || ' ' || seq || ' ' || (actor::jsonb->>'system') FROM outbox \
             WHERE type = 'branch.discarded' AND workspace_id = $1 ORDER BY 1",
            w.ws,
        )
        .await?;
    assert_eq!(
        events,
        ["dev 2 catalog.branch_expiry", "fix 2 catalog.branch_expiry"]
    );
    let records = w
        .texts(
            "SELECT object_name || ' ' || (details->>'actor') || ' ' || coalesce(principal_id, 'none') \
             FROM audit_records WHERE action = 'branch.discard' AND workspace_id = $1 ORDER BY 1",
            w.ws,
        )
        .await?;
    assert_eq!(
        records,
        [
            "dev catalog.branch_expiry none",
            "fix catalog.branch_expiry none"
        ]
    );
    assert_eq!(w.operations().await?, Vec::<String>::new());
    // The name is free again, and the discarded branch is still reached by its id.
    assert_eq!(w.create(w.reader, &dev()).await?.0, 201);
    Ok(())
}

#[tokio::test]
async fn a_sweep_past_its_budget_goes_on_after_the_last_branch() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    for name in ["dev", "later"] {
        let body = json!({"name": name, "scope": "workspace"});
        assert_eq!(w.create(w.reader, &body).await?.0, 201);
    }
    let sweep = BranchExpiry::new(w.db.store.clone()).with_budget(std::time::Duration::ZERO);
    let late = Timestamp::now() + SignedDuration::from_hours(15 * 24);
    // Commits hold both rows: one branch a step, each after the last, then a step that finds the end.
    let mut commit = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("SELECT 1 FROM branches FOR SHARE")
        .execute(&mut *commit)
        .await?;
    assert_eq!(swept(&w, &sweep, late).await?, 3);
    commit.rollback().await?;
    assert_eq!(w.states().await?, ["dev live", "later live"]);
    assert_eq!(swept(&w, &sweep, late).await?, 3);
    assert_eq!(w.states().await?, ["dev discarding", "later discarding"]);
    Ok(())
}

#[tokio::test]
async fn a_discard_of_a_branch_the_sweep_discarded_waits_for_its_row_and_makes_one_operation()
-> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    w.admin(w.boss).await?;
    let (_, made) = w.create(w.reader, &dev()).await?;
    let id = made["id"].as_str().ok_or("no id")?;
    let sweep = BranchExpiry::new(w.db.store.clone());
    let late = Timestamp::now() + SignedDuration::from_hours(15 * 24);
    swept(&w, &sweep, late).await?;
    assert_eq!(w.states().await?, ["dev discarding"]);
    assert_eq!(w.operations().await?, Vec::<String>::new());

    // Whoever works on the branch holds its row, and a discard waits for it though the branch is no longer live: it
    // gives up after its lock wait, with nothing written.
    let mut holder = w.db.store.workspace(w.org, w.ws).await?;
    assert!(store::lock(&mut holder, id.parse::<BranchId>()?.as_uuid()).await?);
    let (status, busy) = w.discard(w.reader, id).await?;
    assert_eq!(status, 503, "{busy}");
    assert_eq!(w.operations().await?, Vec::<String>::new());
    holder.rollback().await?;

    // The creator and an admin: the first makes the operation the sweep did not, the second answers it.
    let first = w.discard(w.reader, id).await?;
    let second = w.discard(w.boss, id).await?;
    assert_eq!((first.0, second.0), (202, 202), "{first:?} {second:?}");
    assert_eq!(first.1["state"], "pending");
    assert_eq!(first.1["id"], second.1["id"]);
    assert_eq!(w.operations().await?.len(), 1);
    // The sweep's record and event stay the only ones.
    let left = w
        .texts(
            "SELECT 'event ' || seq FROM outbox WHERE workspace_id = $1 AND type = 'branch.discarded' \
             UNION ALL SELECT 'record ' || (details->>'actor') FROM audit_records \
             WHERE workspace_id = $1 AND action = 'branch.discard' ORDER BY 1",
            w.ws,
        )
        .await?;
    assert_eq!(left, ["event 2", "record catalog.branch_expiry"]);
    Ok(())
}

#[tokio::test]
async fn a_branch_the_sweep_cannot_discard_keeps_none_of_the_others() -> TestResult {
    let w = world().await?;
    w.may_branch(w.reader).await?;
    let start = Timestamp::now();
    let mut first = None;
    for (hours, name) in [(1, "a"), (2, "b"), (3, "c")] {
        let ends = (start + SignedDuration::from_hours(hours)).to_string();
        let body = json!({"name": name, "scope": "workspace", "expires_at": ends});
        let (status, made) = w.create(w.reader, &body).await?;
        assert_eq!(status, 201, "{made}");
        let id = made["id"].as_str().ok_or("no id")?.parse::<BranchId>()?;
        first.get_or_insert(id.as_uuid());
    }
    let first = first.ok_or("no branch")?;
    // The event the discard of `a` writes has this key already, so its transaction fails.
    w.run(
        "INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema) \
         VALUES ($1, gen_random_uuid(), $2, 'branch.planted', 'branch', $3, 2, '{}', '{}', 1)",
        first,
    )
    .await?;
    // One at a time: the failing branch is the oldest, and the step reads on past it.
    let sweep = BranchExpiry::new(w.db.store.clone()).with_batch(1);
    let late = start + SignedDuration::from_hours(4);
    let failed = swept(&w, &sweep, late).await;
    let told = failed.err().ok_or("the failure is not told")?.to_string();
    assert!(told.contains("outbox_subject_seq"), "{told}");
    assert_eq!(
        w.states().await?,
        ["a live", "b discarding", "c discarding"]
    );
    let left = w
        .texts(
            "SELECT 'event ' || (data::jsonb->>'name') FROM outbox \
             WHERE workspace_id = $1 AND type = 'branch.discarded' \
             UNION ALL SELECT 'record ' || object_name FROM audit_records \
             WHERE workspace_id = $1 AND action = 'branch.discard' ORDER BY 1",
            w.ws,
        )
        .await?;
    assert_eq!(left, ["event b", "event c", "record b", "record c"]);
    Ok(())
}

/// The tables of the workspace the done criterion is measured on, and the bytes each one says it holds: 3 GiB.
const TABLES: i32 = 1000;
const TABLE_BYTES: i64 = 3 << 30;

/// Done criterion of zero-copy branches: creating a branch answers `201` in under 5 s whatever the tables hold.
/// The router is built with no object store, so create cannot read or copy a data or metadata file: its work grows
/// with the number of tables in scope, one row each, and not with their size.
#[tokio::test]
async fn done_branch_create_under_5_s_on_a_workspace_of_multi_gb_tables() -> TestResult {
    let w = world().await?;
    w.run(
        &format!(
            "WITH o AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                                            owner_id, created_by) \
                        SELECT $1, $2, gen_random_uuid(), $3, 'table', 'relation', 't' || n, 't' || n, '{boss}', \
                               '{boss}' FROM generate_series(1, {TABLES}) n RETURNING id) \
             INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
                                 stored_bytes, created_by) \
             SELECT $1, $2, o.id, 'iceberg', 's3://b/' || o.id, 's3://b/' || o.id || '/metadata/1.json', true, \
                    {TABLE_BYTES}, '{boss}' FROM o",
            boss = w.boss
        ),
        w.schema,
    )
    .await?;
    w.may_branch(w.reader).await?;

    let start = Instant::now();
    let (status, answer) = w.create(w.reader, &dev()).await?;
    let took = start.elapsed();
    assert_eq!(status, 201, "{answer}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    let taken = w
        .texts(
            "SELECT count(*)::text FROM branch_tables WHERE workspace_id = $1",
            w.ws,
        )
        .await?;
    assert_eq!(taken, [TABLES.to_string()]);
    println!("branch create over {TABLES} tables of {TABLE_BYTES} bytes each took {took:?}");
    Ok(())
}
