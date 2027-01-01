// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `/connections` as `platformd` serves them: the rights of the caller's real grants, what each caller sees, when a
//! change needs `READ` on the secret, and a delete against the foreign catalogs that read through the connection.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::{Extension, Router};
use base64::Engine as _;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::grants;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::browse::{self, mount_browse};
use krishiv_platform_catalog::connections::Connections;
use krishiv_platform_catalog::connections::listing::Listings;
use krishiv_platform_catalog::connections::routes::{entries, mount_connections};
use krishiv_platform_catalog::iceberg::commit::route::{CommitFacts, Commits, TableFiles};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_store::{TenantTx, owned};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ConnectionId, PersonId, PlatformId, WorkspaceId};
use platformd::catalog_objects::with_catalog_objects;
use platformd::connection_access::{ConnectionGrants, with_connections};
use platformd::trash::browse_routes;
use platformd::volume_access::PublicCheck;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[path = "connection_routes/test_route.rs"]
mod test_route;

#[path = "connection_routes/foreign.rs"]
mod foreign;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with the secret `main.sales.pg` of `boss`, who holds no role; `admin` is the workspace's admin, the
/// others are plain members.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    admin: Uuid,
    maker: Uuid,
    other: Uuid,
    catalog: Uuid,
    schema: Uuid,
    secret: Uuid,
    /// Shared by every [`World::app`], as by all requests of one process.
    listings: Listings,
}

/// No table of this suite has a metadata file, so the browse routes ask for none.
struct NoFiles;

impl Commits for NoFiles {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        unreachable!("nothing is committed")
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        unreachable!("nothing is committed")
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        unreachable!("no table has a file")
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        unreachable!("no table is made")
    }
}

/// An answer: its status, its `ETag` and its body.
struct Answer {
    status: u16,
    tag: Option<String>,
    body: Value,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, admin, maker, other, catalog, schema] =
        std::array::from_fn(|_| Uuid::new_v4());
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
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    for (id, name) in [
        (boss, "boss"),
        (admin, "admin"),
        (maker, "maker"),
        (other, "other"),
    ] {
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
    let mut tx = db.store.workspace(org, ws).await?;
    for id in [boss, admin, maker, other] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    for sql in [
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         SELECT $1, $2, id, 'admin', id FROM principals WHERE name = 'admin' AND $3::uuid IS NOT NULL \
                AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL",
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         SELECT $1, $2, $4, 'main', 'main', 'managed', $3, $3 WHERE $5::uuid IS NOT NULL",
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $5, $4, 'sales', 'sales', $3, $3)",
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(ws)
            .bind(boss)
            .bind(catalog)
            .bind(schema)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let mut w = World {
        listings: Listings::new(db.store.clone()),
        db,
        org,
        ws,
        boss,
        admin,
        maker,
        other,
        catalog,
        schema,
        secret: Uuid::nil(),
    };
    w.secret = w.new_secret("pg").await?;
    Ok(w)
}

fn postgres(host: &str) -> Value {
    json!({"host": host, "database": "shop", "user": "reader"})
}

fn code(answer: &Answer) -> (u16, &str) {
    let code = answer.body["error"]["code"].as_str().unwrap_or_default();
    (answer.status, code)
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let mut served = entries();
        served.extend(browse::entries());
        served.extend([&grants::GRANTS, &grants::GRANT_ADD, &grants::GRANT_REMOVE]);
        let table = RouteTable::new(served).map_err(|p| format!("{p:?}"))?;
        let store = self.db.store.clone();
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(PublicCheck::new(&store)))
            .denials(Denials::new(store.clone(), Arc::new(SystemClock)))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }))
            .idempotency(Idempotency::new(store.clone(), Arc::new(SystemClock)));
        let objects = with_connections(with_catalog_objects(GrantRoutes::new(store.clone())));
        let browse =
            browse_routes(store.clone(), Arc::new(NoFiles)).with_listings(self.listings.clone());
        let connections = Connections::new(store, Arc::new(ConnectionGrants));
        let router = mount_browse(router, &browse)?;
        Ok(
            mount_connections(mount_grants(router, &objects)?, &connections)?
                .finish((), FrameConfig::default())?,
        )
    }

    /// Returns once a transaction of this test's database waits for a lock another one holds.
    async fn until_one_waits(&self) -> TestResult {
        for _ in 0..3_000 {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                                WHERE NOT l.granted AND a.datname = current_database())",
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            if waits {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("no transaction waited for a lock".into())
    }

    async fn send(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        tag: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        if let Some(tag) = tag {
            request = request.header("if-match", tag);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status().as_u16();
        let tag = response
            .headers()
            .get("etag")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer { status, tag, body })
    }

    async fn get(&self, who: Uuid, path: &str) -> Result<Answer, Box<dyn Error>> {
        self.send(who, "GET", path, None, None).await
    }

    async fn create(
        &self,
        who: Uuid,
        name: &str,
        secret_ref: &str,
    ) -> Result<Answer, Box<dyn Error>> {
        let body = json!({
            "name": name, "kind": "postgres", "options": postgres("db.example.com"),
            "secret_refs": {"password": secret_ref},
        });
        self.send(who, "POST", "connections", None, Some(body))
            .await
    }

    /// The path of a new connection of `maker`, who may create it and read its secret.
    async fn made(&self) -> Result<String, Box<dyn Error>> {
        self.let_create().await?;
        let answer = self.create(self.maker, "shop", "main.sales.pg").await?;
        assert_eq!(answer.status, 201, "{}", answer.body);
        path_of(&answer.body)
    }

    /// `maker` gets `CREATE CONNECTION` and `READ` on the secret.
    async fn let_create(&self) -> TestResult {
        self.grant(self.maker, "CREATE", "connection", "workspace", self.ws)
            .await?;
        self.let_read(self.maker, self.secret).await
    }

    async fn let_read(&self, who: Uuid, secret: Uuid) -> TestResult {
        self.see_schema(who).await?;
        self.grant(who, "READ", "", "secret", secret).await
    }

    async fn see_schema(&self, who: Uuid) -> TestResult {
        self.grant(who, "USE", "", "catalog", self.catalog).await?;
        self.grant(who, "USE", "", "schema", self.schema).await
    }

    /// `PATCH` with the connection's current version.
    async fn patch(&self, who: Uuid, path: &str, body: Value) -> Result<Answer, Box<dyn Error>> {
        let tag = self.get(self.admin, path).await?.tag.ok_or("no ETag")?;
        self.send(who, "PATCH", path, Some(&tag), Some(body)).await
    }

    /// `DELETE` with the connection's current version.
    async fn delete(&self, who: Uuid, path: &str) -> Result<Answer, Box<dyn Error>> {
        let tag = self.get(self.admin, path).await?.tag.ok_or("no ETag")?;
        self.send(who, "DELETE", path, Some(&tag), None).await
    }

    async fn new_secret(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'secret', 'secret', $4, $4, $5, $5) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.schema)
        .bind(name)
        .bind(self.boss)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
             VALUES ($1, $2, $3, 'generic', 1, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn grant(&self, to: Uuid, verb: &str, of: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $7) ON CONFLICT DO NOTHING",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(on)
        .bind(id.to_string())
        .bind(verb)
        .bind(of)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The number that `sql` counts, with `$1` = `text`.
    async fn count(&self, sql: &str, text: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let n = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(text)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// The audit records of `action`: how each ended, in order.
    async fn outcomes(&self, action: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_scalar(
            "SELECT outcome FROM audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

/// A foreign catalog of `owner` over `connection`, as its creators must make it: the connection's row held first.
async fn add_foreign_catalog(
    tx: &mut krishiv_platform_store::TenantTx,
    (org, ws): (Uuid, Uuid),
    connection: Uuid,
    name: &str,
    owner: Uuid,
) -> TestResult {
    sqlx::query("SELECT 1 FROM connections WHERE id = $1 FOR KEY SHARE")
        .bind(connection)
        .fetch_one(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by, \
                               options) \
         VALUES ($1, $2, gen_random_uuid(), $3, $3, 'foreign', $4, $5, $5, '{\"database\": \"db\"}'::jsonb)",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .bind(connection)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn path_of(connection: &Value) -> Result<String, Box<dyn Error>> {
    let id = connection["id"].as_str().ok_or("no id")?;
    Ok(format!("connections/{id}"))
}

fn uuid_of(path: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = path.rsplit('/').next().ok_or("no id")?;
    Ok(id.parse::<ConnectionId>()?.as_uuid())
}

#[tokio::test]
async fn creating_needs_create_connection_and_read_on_the_secret() -> TestResult {
    let w = world().await?;
    let refused = w.create(w.maker, "shop", "main.sales.pg").await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    w.grant(w.maker, "CREATE", "connection", "workspace", w.ws)
        .await?;

    // A secret that the caller does not see answers as one that does not exist, and the text is not repeated.
    let hidden = w.create(w.maker, "shop", "main.sales.pg").await?;
    let absent = w.create(w.maker, "shop", "main.sales.nothing").await?;
    for answer in [&hidden, &absent] {
        assert_eq!(answer.status, 400, "{}", answer.body);
        let text = answer.body.to_string();
        assert!(text.contains("secret_refs.password"), "{text}");
        assert!(!text.contains("main.sales"), "{text}");
    }
    assert_eq!(
        hidden.body["error"]["message"],
        absent.body["error"]["message"]
    );

    w.let_read(w.maker, w.secret).await?;
    let made = w.create(w.maker, "shop", "main.sales.pg").await?;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(
        made.body["secret_refs"],
        json!({"password": "main.sales.pg"})
    );
    assert_eq!(made.body["options"]["port"], 5432);
    assert_eq!(made.body["options"]["tls"], "verify-full");
    assert_eq!(
        made.body["owner"],
        PersonId::from_uuid(w.maker).to_string(),
        "the creator owns it"
    );
    let read = w.get(w.maker, &path_of(&made.body)?).await?;
    assert_eq!((read.status, &read.tag), (200, &made.tag));
    assert_eq!(read.body, made.body);

    let again = w.create(w.maker, "SHOP", "main.sales.pg").await?;
    assert_eq!(again.status, 409, "{}", again.body);
    let kept = w.count(
        "SELECT count(*) FROM connections WHERE name_key = $1",
        "shop",
    );
    assert_eq!(kept.await?, 1);
    let outcomes = w.outcomes("connection.create").await?;
    assert_eq!(outcomes.iter().filter(|o| *o == "allowed").count(), 1);
    assert_eq!(
        outcomes,
        ["denied", "failed", "failed", "allowed", "failed"]
    );
    Ok(())
}

#[tokio::test]
async fn a_password_in_the_options_is_refused_and_not_repeated() -> TestResult {
    let w = world().await?;
    w.let_create().await?;
    let mut options = postgres("db.example.com");
    options["password"] = "hunter2".into();
    let body = json!({
        "name": "shop", "kind": "postgres", "options": options,
        "secret_refs": {"password": "main.sales.pg"},
    });
    let mut bodies = vec![body];
    // Nor where the names of the secrets go, in whatever form it is sent.
    for secret_refs in [
        json!("hunter2"),
        json!(["hunter2"]),
        json!({"password": "hunter2"}),
        json!({"password": {"value": "hunter2"}}),
        json!({"password": "main.sales.pg", "hunter2": "main.sales.pg"}),
        json!({"password": "main.sales.pg", "token": "hunter2"}),
    ] {
        bodies.push(json!({
            "name": "shop", "kind": "postgres", "options": postgres("db.example.com"),
            "secret_refs": secret_refs,
        }));
    }
    // Nor as a connection string in place of the options.
    let strings = [
        json!("postgres://reader:hunter2@db.example.com/shop"),
        json!(["postgres://reader:hunter2@db.example.com/shop"]),
    ];
    for options in &strings {
        bodies.push(json!({
            "name": "shop", "kind": "postgres", "options": options,
            "secret_refs": {"password": "main.sales.pg"},
        }));
    }
    for body in bodies {
        let answer = w
            .send(w.maker, "POST", "connections", None, Some(body.clone()))
            .await?;
        assert_eq!(answer.status, 400, "{body}: {}", answer.body);
        let text = answer.body.to_string();
        assert!(!text.contains("hunter2"), "{text}");
    }
    let path = w.made().await?;
    for options in strings {
        let answer = w
            .patch(w.maker, &path, json!({ "options": options }))
            .await?;
        assert_eq!(answer.status, 400, "{}", answer.body);
        let text = answer.body.to_string();
        assert!(!text.contains("hunter2"), "{text}");
    }
    let recorded = w.count(
        "SELECT count(*) FROM audit_records r WHERE r::text LIKE '%' || $1 || '%'",
        "hunter2",
    );
    assert_eq!(recorded.await?, 0);
    Ok(())
}

#[tokio::test]
async fn each_caller_sees_what_their_grants_allow() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let list = |body: &Value| body["items"].as_array().map(Vec::len);

    // Without a right on it, it is absent.
    assert_eq!(w.get(w.other, &path).await?.status, 404);
    let page = w.get(w.other, "connections").await?;
    assert_eq!((page.status, list(&page.body)), (200, Some(0)));
    let tag = w.get(w.maker, &path).await?.tag.ok_or("no ETag")?;
    for (method, body) in [("PATCH", Some(json!({"name": "x"}))), ("DELETE", None)] {
        let answer = w.send(w.other, method, &path, Some(&tag), body).await?;
        assert_eq!(answer.status, 404, "{method}: {}", answer.body);
    }

    // `USE` shows where it goes, and neither the user nor the secret, also to one who may read the secret.
    w.grant(w.other, "USE", "", "connection", uuid_of(&path)?)
        .await?;
    w.let_read(w.other, w.secret).await?;
    let used = w.get(w.other, &path).await?;
    assert_eq!(
        used.body["options"],
        json!({"host": "db.example.com", "port": 5432, "database": "shop"})
    );
    assert_eq!(used.body["secret_refs"], json!({}));
    let page = w.get(w.other, "connections").await?;
    assert_eq!(page.body["items"][0], used.body);
    let refused = w.patch(w.other, &path, json!({"name": "x"})).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    assert_eq!(w.delete(w.other, &path).await?.status, 403);

    let managed = w.get(w.admin, &path).await?;
    assert_eq!(managed.body["options"]["user"], "reader");
    Ok(())
}

/// The text of a certificate, as far as the routes read it: the two outer lengths of its DER form.
fn authority() -> String {
    let mut der = vec![0x30, 0x81, 0x92, 0x30, 0x81, 0x8f];
    der.resize(149, 1);
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = text
        .as_bytes()
        .chunks(64)
        .filter_map(|line| std::str::from_utf8(line).ok())
        .collect();
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        lines.join("\n")
    )
}

#[tokio::test]
async fn sending_the_password_elsewhere_needs_read_on_the_secret() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    w.grant(w.other, "MANAGE", "", "connection", uuid_of(&path)?)
        .await?;

    // `MANAGE` is enough for what leaves the password where it is.
    let renamed = w.patch(w.other, &path, json!({"name": "store"})).await?;
    assert_eq!(renamed.status, 200, "{}", renamed.body);
    assert_eq!(renamed.body["name"], "store");
    let capped = json!({"options": {"read.max_sessions": 2}});
    assert_eq!(w.patch(w.other, &path, capped).await?.status, 200);

    let moves = [
        json!({"options": {"host": "elsewhere.example.com"}}),
        json!({"options": {"port": 6432}}),
        json!({"options": {"tls": "verify-ca", "tls_ca": authority()}}),
        json!({"options": {"read.replica_host": "elsewhere.example.com"}}),
    ];
    // Without `READ` it is refused, for a secret the caller does not see and for one they do.
    for sees in [false, true] {
        if sees {
            w.see_schema(w.other).await?;
        }
        for body in &moves {
            let refused = w.patch(w.other, &path, body.clone()).await?;
            assert_eq!(code(&refused), (403, "permission_denied"), "{body}");
            assert!(!refused.body.to_string().contains("main.sales"));
        }
    }
    let host = "SELECT count(*) FROM connections WHERE options ->> 'host' = $1";
    assert_eq!(w.count(host, "db.example.com").await?, 1);

    // With another secret that they may read it is allowed: the old password goes nowhere.
    let own = w.new_secret("own").await?;
    w.let_read(w.other, own).await?;
    let body = json!({
        "options": {"host": "elsewhere.example.com"},
        "secret_refs": {"password": "main.sales.own"},
    });
    let moved = w.patch(w.other, &path, body).await?;
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(
        moved.body["secret_refs"],
        json!({"password": "main.sales.own"})
    );
    // And with `READ` on the one it has.
    for body in moves {
        let moved = w.patch(w.other, &path, body.clone()).await?;
        assert_eq!(moved.status, 200, "{body}: {}", moved.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_move_needs_read_on_every_secret_that_stays() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let replication = w.new_secret("replication").await?;
    w.let_read(w.maker, replication).await?;
    let both = json!({"secret_refs": {"replication_password": "main.sales.replication"}});
    let set = w.patch(w.maker, &path, both).await?;
    assert_eq!(set.status, 200, "{}", set.body);
    assert_eq!(
        set.body["secret_refs"],
        json!({"password": "main.sales.pg", "replication_password": "main.sales.replication"}),
        "a slot that the request leaves out keeps its secret"
    );

    // Another password alone does not take the replication password along.
    w.grant(w.other, "MANAGE", "", "connection", uuid_of(&path)?)
        .await?;
    let own = w.new_secret("own").await?;
    w.let_read(w.other, own).await?;
    let moved =
        |refs: Value| json!({"options": {"host": "elsewhere.example.com"}, "secret_refs": refs});
    let one = moved(json!({"password": "main.sales.own"}));
    let refused = w.patch(w.other, &path, one).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    let host = "SELECT count(*) FROM connections WHERE options ->> 'host' = $1";
    assert_eq!(w.count(host, "db.example.com").await?, 1);

    // Emptied, it goes nowhere. The password cannot be left out so.
    let none = moved(json!({"password": null, "replication_password": null}));
    assert_eq!(w.patch(w.other, &path, none).await?.status, 400);
    let emptied = moved(json!({"password": "main.sales.own", "replication_password": null}));
    let answer = w.patch(w.other, &path, emptied).await?;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(
        answer.body["secret_refs"],
        json!({"password": "main.sales.own"})
    );
    Ok(())
}

#[tokio::test]
async fn the_kinds_and_their_manifests_are_shown() -> TestResult {
    let w = world().await?;
    let kinds = w.get(w.other, "connectors").await?;
    assert_eq!(kinds.status, 200, "{}", kinds.body);
    let items = kinds.body["items"].as_array().ok_or("no items")?;
    let postgres = items
        .iter()
        .find(|kind| kind["kind"] == "postgres")
        .ok_or("no postgres")?;
    let shown = w.get(w.other, "connectors/postgres/manifest").await?;
    assert_eq!(shown.status, 200, "{}", shown.body);
    for same in ["kind", "manifest_version", "modes"] {
        assert_eq!(shown.body[same], postgres[same], "{same}");
    }
    assert_eq!(shown.body["secrets"][0]["name"], "password");

    let lake = w.get(w.other, "connectors/iceberg_rest/manifest").await?;
    assert_eq!(lake.status, 200, "{}", lake.body);
    assert!(items.iter().any(|kind| kind["kind"] == "iceberg_rest"));
    assert_eq!(lake.body["modes"], json!([]));
    assert_eq!(lake.body["secrets"][0]["name"], "credential");

    let absent = w.get(w.other, "connectors/oracle/manifest").await?;
    assert_eq!(absent.status, 404, "{}", absent.body);
    Ok(())
}

#[tokio::test]
async fn a_change_is_of_the_version_that_was_read() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let first = w.get(w.maker, &path).await?.tag.ok_or("no ETag")?;
    let name = |name: &str| Some(json!({ "name": name }));

    let same = w
        .send(w.maker, "PATCH", &path, Some(&first), name("shop"))
        .await?;
    assert_eq!((same.status, same.tag.as_ref()), (200, Some(&first)));
    let changed = w
        .send(w.maker, "PATCH", &path, Some(&first), name("a"))
        .await?;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_ne!(changed.tag.as_ref(), Some(&first));
    for (method, body) in [("PATCH", name("b")), ("DELETE", None)] {
        let stale = w.send(w.maker, method, &path, Some(&first), body).await?;
        assert_eq!(stale.status, 412, "{method}: {}", stale.body);
    }
    let updates = w.outcomes("connection.update").await?;
    assert_eq!(updates.iter().filter(|o| *o == "allowed").count(), 1);
    // As on every route, a call without the header compares nothing.
    let bare = w.send(w.maker, "PATCH", &path, None, name("c")).await?;
    assert_eq!((bare.status, &bare.body["name"]), (200, &json!("c")));
    Ok(())
}

#[tokio::test]
async fn a_connection_with_foreign_catalogs_is_not_deleted() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let id = uuid_of(&path)?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    add_foreign_catalog(&mut tx, (w.org, w.ws), id, "mine", w.maker).await?;
    add_foreign_catalog(&mut tx, (w.org, w.ws), id, "theirs", w.boss).await?;
    tx.commit().await?;

    let refused = w.delete(w.maker, &path).await?;
    assert_eq!(refused.status, 409, "{}", refused.body);
    let text = refused.body.to_string();
    assert!(text.contains("KRISHIV_FOREIGN_CATALOG_IN_USE"), "{text}");
    assert!(text.contains(r#""catalogs":["mine"]"#), "{text}");
    assert!(text.contains(r#""others":true"#), "{text}");
    assert!(
        !text.contains("theirs"),
        "a catalog the caller does not see: {text}"
    );
    assert_eq!(w.get(w.maker, &path).await?.status, 200);
    Ok(())
}

#[tokio::test]
async fn a_delete_waits_for_a_catalog_being_made_over_the_connection() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let tag = w.get(w.maker, &path).await?.tag.ok_or("no ETag")?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    add_foreign_catalog(&mut tx, (w.org, w.ws), uuid_of(&path)?, "crm", w.maker).await?;

    let mut deleting = std::pin::pin!(w.send(w.maker, "DELETE", &path, Some(&tag), None));
    tokio::select! {
        early = &mut deleting => {
            return Err(format!("the delete did not wait: {}", early?.status).into());
        }
        waited = w.until_one_waits() => waited?,
    }
    tx.commit().await?;
    let refused = deleting.await?;
    assert_eq!(refused.status, 409, "{}", refused.body);
    let orphans = w.count(
        "SELECT count(*) FROM catalogs c WHERE c.name = $1 \
         AND NOT EXISTS (SELECT 1 FROM connections WHERE id = c.connection_id)",
        "crm",
    );
    assert_eq!(orphans.await?, 0);
    Ok(())
}

#[tokio::test]
async fn grants_on_a_connection_work_and_go_with_it() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let id = uuid_of(&path)?;
    let body = json!({
        "object": format!("connection/{}", ConnectionId::from_uuid(id)),
        "verbs": ["USE"],
        "grantee": PersonId::from_uuid(w.other).to_string(),
    });
    let refused = w
        .send(w.other, "POST", "grants", None, Some(body.clone()))
        .await?;
    assert_eq!(refused.status, 404, "{}", refused.body);
    let granted = w.send(w.maker, "POST", "grants", None, Some(body)).await?;
    assert!(granted.status < 300, "{}", granted.body);
    assert_eq!(w.get(w.other, &path).await?.status, 200);

    let on = "SELECT count(*) FROM grants WHERE object_type = 'connection' AND object_id = $1";
    assert_eq!(w.count(on, &id.to_string()).await?, 1);
    let deleted = w.delete(w.maker, &path).await?;
    assert_eq!((deleted.status, deleted.body), (204, Value::Null));
    assert_eq!(w.count(on, &id.to_string()).await?, 0);
    assert_eq!(w.get(w.maker, &path).await?.status, 404);
    assert_eq!(w.outcomes("connection.delete").await?, ["allowed"]);
    // The name is free again.
    let again = w.create(w.maker, "shop", "main.sales.pg").await?;
    assert_eq!(again.status, 201, "{}", again.body);
    Ok(())
}

/// A person who leaves hands their connections over: `/org/people/{p}/owned` and `:deactivate` read and move the kinds
/// that the catalog registers.
#[tokio::test]
async fn a_connection_moves_to_the_new_owner_of_a_persons_objects() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let id = uuid_of(&path)?;
    let kinds: Vec<_> = krishiv_platform_catalog::OWNED_KINDS
        .iter()
        .filter(|k| k.table == "connections")
        .copied()
        .collect();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let held = owned::owned(&mut tx, &kinds, w.org, w.ws, w.maker).await?;
    let [one] = held.as_slice() else {
        return Err(format!("the maker owns {held:?}").into());
    };
    assert_eq!((one.kind.as_str(), one.id), ("connection", id));
    let moved = owned::reassign(&mut tx, &kinds, w.org, w.ws, w.maker, w.other).await?;
    assert_eq!(moved, held);
    assert!(
        owned::owned(&mut tx, &kinds, w.org, w.ws, w.maker)
            .await?
            .is_empty()
    );
    tx.commit().await?;
    let seen = w.get(w.other, &path).await?;
    assert_eq!(seen.status, 200, "the new owner reads it: {}", seen.body);
    assert_eq!(seen.tag.as_deref(), Some("\"2\""), "a new version");
    Ok(())
}

#[tokio::test]
async fn a_slot_made_elsewhere_is_watched_and_never_dropped() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let slots = format!("{path}/slots");
    let body = || Some(json!({"slot_name": "debezium"}));

    let hidden = w.send(w.other, "POST", &slots, None, body()).await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    let bad = w
        .send(
            w.maker,
            "POST",
            &slots,
            None,
            Some(json!({"slot_name": "A-b"})),
        )
        .await?;
    assert_eq!(code(&bad), (400, "invalid_request"), "{}", bad.body);

    let made = w.send(w.maker, "POST", &slots, None, body()).await?;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.body["origin"], "watched");
    assert_eq!(made.body["state"], "created");
    let id = made.body["id"].as_str().ok_or("no id")?.to_owned();
    assert!(id.starts_with("slot_"), "{id}");
    let again = w.send(w.maker, "POST", &slots, None, body()).await?;
    assert_eq!(again.status, 409, "{}", again.body);

    let listed = w.get(w.maker, "cdc/slots").await?;
    assert_eq!(
        listed.body["items"][0]["id"],
        id.as_str(),
        "{}",
        listed.body
    );
    let unseen = w.get(w.other, "cdc/slots").await?;
    assert_eq!(unseen.body["items"], json!([]), "{}", unseen.body);

    let kept = w.delete(w.maker, &path).await?;
    assert_eq!(kept.status, 409, "a connection with a slot: {}", kept.body);

    let other_shop = w.create(w.maker, "another", "main.sales.pg").await?;
    assert_eq!(other_shop.status, 201, "{}", other_shop.body);
    let wrong = format!("{}/slots/{id}", path_of(&other_shop.body)?);
    let not_there = w.send(w.maker, "DELETE", &wrong, None, None).await?;
    assert_eq!(not_there.status, 404, "{}", not_there.body);
    let one = format!("{slots}/{id}");
    let hidden = w.send(w.other, "DELETE", &one, None, None).await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    let gone = w.send(w.maker, "DELETE", &one, None, None).await?;
    assert_eq!(gone.status, 204, "{}", gone.body);
    assert_eq!(w.delete(w.maker, &path).await?.status, 204);

    let watched = w.outcomes("cdc_slot.watch").await?;
    assert_eq!(
        watched.iter().filter(|o| *o == "allowed").count(),
        1,
        "{watched:?}"
    );
    assert!(!w.outcomes("cdc_slot.unwatch").await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_change_stream_script_is_written_for_who_manages_the_connection() -> TestResult {
    let w = world().await?;
    let path = format!("{}:cdc-script", w.made().await?);
    let body = |role: &str| {
        Some(json!({
            "role": role,
            "publication_name": "shop",
            "tables": [{"schema": "public", "table": "orders"}],
        }))
    };

    let written = w
        .send(w.maker, "POST", &path, None, body("krishiv_cdc"))
        .await?;
    assert_eq!(written.status, 200, "{}", written.body);
    let script = written.body["script"].as_str().ok_or("no script")?;
    assert!(script.contains(r#"CREATE PUBLICATION "shop""#), "{script}");

    let query_role = w.send(w.maker, "POST", &path, None, body("reader")).await?;
    assert_eq!(code(&query_role), (400, "invalid_request"));
    let hidden = w
        .send(w.other, "POST", &path, None, body("krishiv_cdc"))
        .await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    Ok(())
}
