// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /dropped`, `:undrop` and `:purge` as `platformd` serves them (`catalog.md` section 10): the rights of the
//! caller's real grants, the answers, and what each change leaves in the audit log and the outbox.
//!
//! Journey J17 "Recover and copy", its recover half (the copy half is branches'). Where each step is tested:
//! 1. the soft drops: the catalog crate's `tests/trash.rs`, and over Iceberg REST its `tests/iceberg_store.rs` (who
//!    dropped it, the period);
//! 2. "Recently deleted", 3. `:undrop` with its grants, rights, name rules and limits and the grants routes over a
//!    securable in the trash, 4. `:purge` with its rights, its safety stop and the one lock order: here; a purge of the
//!    subtree and a half-done one: the catalog crate's `tests/trash.rs`;
//! 5. the records and events of `:undrop` and `:purge`: here; those of the drops and the other writes over Iceberg
//!    REST: the catalog crate's `tests/iceberg_routes.rs`;
//! 6. the sweeper's period and margin: the catalog crate's `tests/trash.rs`, and with the grants `trash.rs` beside this
//!    file.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::grants;
use krishiv_platform_access::read::lock_permissions;
use krishiv_platform_access::shared::mount_shared;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, CallerToken, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::trash_routes::{entries, mount_trash};
use krishiv_platform_catalog::{Limits, TrashError};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PersonId, PlatformId, TokenId, WorkspaceId};
use platformd::catalog_objects::with_catalog_objects;
use platformd::trash::{trash, trash_routes};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const WEEK: SignedDuration = SignedDuration::from_hours(7 * 24);

/// A workspace with a catalog and a schema of `boss`, who holds no role; `admin` is the workspace's admin, the
/// others are plain members.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    admin: Uuid,
    owner: Uuid,
    other: Uuid,
    catalog: Uuid,
    schema: Uuid,
    /// The bearer token every request is sent with; `None` for a session.
    token: Option<CallerToken>,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, admin, owner, other] = std::array::from_fn(|_| Uuid::new_v4());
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
        (owner, "owner"),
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
    for id in [boss, admin, owner, other] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    let catalog: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'main', 'main', 'managed', $3, $3) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(boss)
    .fetch_one(&mut *tx)
    .await?;
    let schema: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'sales', 'sales', $4, $4) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(boss)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        boss,
        admin,
        owner,
        other,
        catalog,
        schema,
        token: None,
    })
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let mut served = entries();
        served.extend([
            &grants::GRANTS,
            &grants::GRANT_ADD,
            &grants::GRANT_REMOVE,
            &grants::EXPLAIN,
            &grants::SHARED,
        ]);
        let table = RouteTable::new(served).map_err(|p| format!("{p:?}"))?;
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
        let objects = with_catalog_objects(GrantRoutes::new(store.clone()));
        let router = mount_shared(
            mount_explain(mount_grants(router, &objects)?, &objects)?,
            &objects,
        )?;
        let app = mount_trash(router, &trash_routes(store))?.finish((), FrameConfig::default())?;
        Ok(match self.token {
            Some(token) => app.layer(Extension(token)),
            None => app,
        })
    }

    /// `POST /{what}` with `body`, under an idempotency key when there is one.
    async fn post(
        &self,
        who: Uuid,
        what: &str,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/w/{ws}/{what}"));
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// `GET /dropped?{query}`.
    async fn dropped(&self, who: Uuid, query: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let request = Request::get(format!("/api/v1/w/{ws}/dropped?{query}")).body(Body::empty())?;
        let response = self.app(who)?.oneshot(request).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// The names `GET /dropped?{query}` lists, in its order.
    async fn listed(&self, who: Uuid, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let (status, body) = self.dropped(who, query).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(names(&body))
    }

    async fn undrop(&self, who: Uuid, what: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.post(who, &format!("{what}:undrop"), None, Some(json!({})))
            .await
    }

    async fn purge(&self, who: Uuid, what: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.post(who, &format!("{what}:purge"), None, None).await
    }

    /// A live object of `kind`; a table gets its own row.
    async fn object(&self, kind: &str, name: &str, owner: Uuid) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $6, $7, $7) RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.schema)
        .bind(kind)
        .bind(match kind {
            "registered_model" => "model",
            "volume" => "volume",
            _ => "relation",
        })
        .bind(name)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn drop_object(&self, id: Uuid, by: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        trash()
            .drop_object(&mut tx, id, by, Timestamp::now(), WEEK)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn drop_schema(&self, by: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        trash()
            .drop_schema(&mut tx, self.schema, true, by, Timestamp::now(), WEEK)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn grant(&self, to: Uuid, verb: &str, of: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $7)",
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

    /// `method` on `…/grants` for `READ` of `to` on `object`, answered to `who`.
    async fn change_grant(
        &self,
        method: &str,
        who: Uuid,
        object: &str,
        to: Uuid,
    ) -> Result<u16, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let body = json!({
            "object": object, "verbs": ["READ"], "grantee": PersonId::from_uuid(to).to_string(),
        });
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/grants"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        Ok(self.app(who)?.oneshot(request).await?.status().as_u16())
    }

    /// `GET /{what}` as `who`.
    async fn read(&self, who: Uuid, what: &str) -> Result<(u16, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let request = Request::get(format!("/api/v1/w/{ws}/{what}")).body(Body::empty())?;
        let response = self.app(who)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// How many grants are on `id` itself.
    async fn grants_on(&self, id: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let n = sqlx::query_scalar("SELECT count(*) FROM grants WHERE object_id = $1")
            .bind(id.to_string())
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// `USE` on the catalog and the schema, so what lies in them can be seen.
    async fn enter(&self, who: Uuid) -> TestResult {
        self.grant(who, "USE", "", "catalog", self.catalog).await?;
        self.grant(who, "USE", "", "schema", self.schema).await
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

    /// `action outcome` of every audit record and `kind seq` of every event, each sorted.
    async fn traces(&self) -> Result<(Vec<String>, Vec<String>), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut records: Vec<String> =
            sqlx::query_scalar("SELECT action || ' ' || outcome FROM audit_records")
                .fetch_all(&mut *tx)
                .await?;
        let mut events: Vec<String> = sqlx::query_scalar("SELECT type || ' ' || seq FROM outbox")
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        records.sort();
        events.sort();
        Ok((records, events))
    }

    /// The `reason_class` of every `failed` record, sorted.
    async fn reasons(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let reasons = sqlx::query_scalar(
            "SELECT reason_class FROM audit_records WHERE outcome = 'failed' ORDER BY 1",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(reasons)
    }
}

/// The `name` of each item of a list's answer.
fn names(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str().map(str::to_owned))
        .collect()
}

fn code(answer: &(StatusCode, Value)) -> (u16, &str) {
    (
        answer.0.as_u16(),
        answer.1["error"]["code"].as_str().unwrap_or_default(),
    )
}

#[tokio::test]
async fn an_owner_undrops_with_the_create_right_and_a_stranger_learns_nothing() -> TestResult {
    let w = world().await?;
    let table = w.object("table", "or ders", w.owner).await?;
    w.grant(w.other, "READ", "", "table", table).await?;
    w.enter(w.owner).await?;
    w.enter(w.other).await?;
    w.drop_object(table, w.boss).await?;
    let what = format!("objects/{table}");

    // One who may read it, and one who asks for an id that does not exist, get one answer.
    for path in [
        what.clone(),
        format!("objects/{}", Uuid::new_v4()),
        "objects/x".to_owned(),
    ] {
        for answer in [
            w.undrop(w.other, &path).await?,
            w.purge(w.other, &path).await?,
        ] {
            assert_eq!(code(&answer), (404, "not_found"), "{path}");
        }
    }
    assert_eq!(w.traces().await?, (vec![], vec![]));

    let refused = w.undrop(w.owner, &what).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    assert_eq!(w.traces().await?.0, ["object.undrop denied"]);

    w.grant(w.owner, "CREATE", "table", "schema", w.schema)
        .await?;
    let (status, body) = w.undrop(w.owner, &what).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "id": table.to_string(), "kind": "table", "full_name": "main.sales.`or ders`",
            "restored_children": 0, "expired_children": 0, "grants": 1, "version": body["version"],
        })
    );
    assert_eq!(
        w.traces().await?,
        (
            vec![
                "object.undrop allowed".to_owned(),
                "object.undrop denied".to_owned()
            ],
            vec![format!("object.undropped {}", body["version"])],
        )
    );
    // It is live, so it is not in the trash.
    assert_eq!(code(&w.undrop(w.owner, &what).await?), (404, "not_found"));
    Ok(())
}

#[tokio::test]
async fn the_one_who_dropped_it_sees_it_only_while_they_may_drop_it() -> TestResult {
    let w = world().await?;
    w.enter(w.other).await?;
    let table = w.object("table", "t", w.owner).await?;
    w.grant(w.other, "MANAGE", "", "table", table).await?;
    // The access model has no word for a registered model: the right to drop one is MANAGE on its schema.
    let model = w.object("registered_model", "m", w.owner).await?;
    w.drop_object(table, w.other).await?;
    w.drop_object(model, w.other).await?;
    let (table, model) = (format!("objects/{table}"), format!("objects/{model}"));
    assert_eq!(code(&w.undrop(w.other, &table).await?).0, 403);
    assert_eq!(code(&w.undrop(w.other, &model).await?).0, 404);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("DELETE FROM grants WHERE verb = 'MANAGE'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(code(&w.undrop(w.other, &table).await?).0, 404);

    w.grant(w.other, "MANAGE", "", "schema", w.schema).await?;
    assert_eq!(w.undrop(w.other, &model).await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_schema_comes_back_before_what_lies_in_it_and_a_taken_name_needs_another() -> TestResult {
    let w = world().await?;
    let alone = w.object("view", "v", w.owner).await?;
    w.drop_object(alone, w.owner).await?;
    w.object("view", "v", w.owner).await?;
    w.drop_schema(w.boss).await?;
    let (object, schema) = (format!("objects/{alone}"), format!("schemas/{}", w.schema));
    assert_eq!(code(&w.undrop(w.admin, &object).await?), (409, "not_ready"));

    let (status, body) = w.undrop(w.admin, &schema).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (
            &body["kind"],
            &body["full_name"],
            &body["restored_children"]
        ),
        (&json!("schema"), &json!("main.sales"), &json!(1))
    );
    assert_eq!(code(&w.undrop(w.admin, &object).await?), (409, "conflict"));
    // Both were allowed and then refused: each leaves a `failed` record, its code as the reason.
    assert_eq!(w.reasons().await?, ["conflict", "not_ready"]);
    let path = format!("{object}:undrop");
    for bad in ["", "__x", &"n".repeat(256)] {
        let answer = w
            .post(w.admin, &path, None, Some(json!({ "as_name": bad })))
            .await?;
        assert_eq!(code(&answer), (400, "invalid_request"), "{bad}");
    }
    // The same key answers the same, and changes nothing twice.
    let body = json!({ "as_name": "v_old" });
    let first = w
        .post(w.admin, &path, Some("k1"), Some(body.clone()))
        .await?;
    assert_eq!(
        (first.0, &first.1["full_name"]),
        (StatusCode::OK, &json!("main.sales.v_old"))
    );
    assert_eq!(w.post(w.admin, &path, Some("k1"), Some(body)).await?, first);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    trash()
        .drop_catalog(&mut tx, w.catalog, true, w.boss, Timestamp::now(), WEEK)
        .await?;
    tx.commit().await?;
    assert_eq!(code(&w.undrop(w.admin, &schema).await?), (409, "not_ready"));
    let catalog = format!("catalogs/{}", w.catalog);
    let (status, body) = w.undrop(w.admin, &catalog).await?;
    assert_eq!(
        (status, &body["restored_children"]),
        (StatusCode::OK, &json!(2))
    );
    Ok(())
}

#[tokio::test]
async fn files_are_an_admins_to_purge_and_a_purged_row_is_gone_at_once() -> TestResult {
    let w = world().await?;
    let table = w.object("table", "t", w.owner).await?;
    let view = w.object("view", "v", w.owner).await?;
    for id in [table, view] {
        w.drop_object(id, w.owner).await?;
    }
    let (table, view) = (format!("objects/{table}"), format!("objects/{view}"));
    assert_eq!(
        code(&w.purge(w.owner, &table).await?),
        (403, "permission_denied")
    );
    let (status, body) = w.purge(w.owner, &view).await?;
    assert_eq!(
        (status, &body["purged_rows"]),
        (StatusCode::ACCEPTED, &json!(1))
    );
    assert_eq!(code(&w.undrop(w.owner, &view).await?).0, 404);
    assert_eq!(code(&w.purge(w.owner, &view).await?).0, 404);

    // Its schema's owner purges neither: another principal owns a row under it.
    w.drop_schema(w.boss).await?;
    let schema = format!("schemas/{}", w.schema);
    assert_eq!(code(&w.purge(w.boss, &schema).await?).0, 403);
    let (status, body) = w.purge(w.admin, &schema).await?;
    assert_eq!(
        (status, &body["purged_rows"]),
        (StatusCode::ACCEPTED, &json!(3))
    );
    assert_eq!(code(&w.undrop(w.admin, &table).await?).0, 404);
    let (records, events) = w.traces().await?;
    assert_eq!(
        records,
        [
            "object.purge allowed",
            "object.purge denied",
            "schema.purge allowed",
            "schema.purge denied"
        ]
    );
    assert_eq!(events.len(), 2, "{events:?}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let data: String = sqlx::query_scalar(
        "SELECT data::text FROM outbox WHERE type = 'object.purged' AND subject_id = $1",
    )
    .bind(w.schema)
    .fetch_one(&mut *tx)
    .await?;
    let data: Value = serde_json::from_str(&data)?;
    assert_eq!(
        (&data["kind"], &data["full_name"], &data["purged_rows"]),
        (&json!("schema"), &json!("main.sales"), &json!(3))
    );
    Ok(())
}

/// Rule 9: a `write` token may undrop and purge, and the record says which token did.
#[tokio::test]
async fn a_record_names_the_token_the_change_was_sent_with() -> TestResult {
    let mut w = world().await?;
    let view = w.object("view", "v", w.owner).await?;
    let table = w.object("table", "t", w.owner).await?;
    for id in [view, table] {
        w.drop_object(id, w.owner).await?;
    }
    let (view, table) = (format!("objects/{view}"), format!("objects/{table}"));
    let token = TokenId::from_uuid(Uuid::new_v4());
    w.token = Some(CallerToken(token));
    assert_eq!(code(&w.undrop(w.owner, &view).await?).0, 403);
    assert_eq!(code(&w.undrop(w.admin, &view).await?).0, 200);
    assert_eq!(code(&w.purge(w.owner, &table).await?).0, 403);
    w.token = None;
    assert_eq!(code(&w.purge(w.admin, &table).await?).0, 202);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT action || ' ' || outcome, token_id, support_id IS NOT NULL FROM audit_records \
         ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    let named = Some(token.to_string());
    assert_eq!(
        records,
        [
            ("object.purge allowed".to_owned(), None, true),
            ("object.purge denied".to_owned(), named.clone(), true),
            ("object.undrop allowed".to_owned(), named.clone(), true),
            ("object.undrop denied".to_owned(), named, true),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_purge_above_the_safety_stop_says_by_how_much() -> TestResult {
    let w = world().await?;
    for n in 0..51 {
        w.object("table", &format!("t{n}"), w.owner).await?;
    }
    w.drop_schema(w.boss).await?;
    let answer = w.purge(w.admin, &format!("schemas/{}", w.schema)).await?;
    assert_eq!(code(&answer), (409, "conflict"));
    let error = answer.1["error"].to_string();
    assert!(error.contains("KRISHIV_PURGE_TOO_LARGE"), "{error}");
    assert!(
        error.contains("\"objects\":51") && error.contains("\"limit_objects\":50"),
        "{error}"
    );
    // Allowed and then refused: the purge is taken back and leaves one `failed` record, and no event.
    assert_eq!(
        w.traces().await?,
        (vec!["schema.purge failed".to_owned()], vec![])
    );
    assert_eq!(w.reasons().await?, ["KRISHIV_PURGE_TOO_LARGE"]);
    Ok(())
}

#[tokio::test]
async fn a_row_another_change_holds_or_wrote_answers_unavailable() -> TestResult {
    let w = world().await?;
    let view = w.object("view", "v", w.owner).await?;
    w.drop_object(view, w.owner).await?;
    let what = format!("objects/{view}");
    let hold = async || -> Result<_, Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query("UPDATE objects SET version = version + 1 WHERE id = $1")
            .bind(view)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    };
    let held = hold().await?;
    assert_eq!(code(&w.undrop(w.admin, &what).await?), (503, "unavailable"));
    held.rollback().await?;

    // Written between the decision and the lock: the undrop waits, then sees another version than it decided on.
    let held = hold().await?;
    let (answer, waits) = tokio::join!(w.undrop(w.admin, &what), async {
        let waits = w.until_one_waits().await;
        let _ = held.commit().await;
        waits
    });
    waits?;
    assert_eq!(code(&answer?), (503, "unavailable"));
    // Each one was allowed and then failed: taken back, with its `failed` record.
    assert_eq!(
        w.traces().await?,
        (vec!["object.undrop failed".to_owned(); 2], vec![])
    );
    assert_eq!(w.undrop(w.admin, &what).await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn recently_deleted_lists_what_each_caller_may_see_with_its_counts() -> TestResult {
    let w = world().await?;
    let old = w.object("view", "v", w.owner).await?;
    w.drop_object(old, w.owner).await?;
    let table = w.object("table", "or ders", w.owner).await?;
    w.object("view", "v2", w.boss).await?;
    w.grant(w.other, "READ", "", "table", table).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, stored_bytes, created_by) \
         VALUES ($1, $2, $3, 'iceberg', 's3://b/t', true, 42, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(table)
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.drop_schema(w.boss).await?;
    let (schema, catalog) = (w.schema, w.catalog);

    // The roots, newest first: the schema, and the view that was dropped alone before it.
    let (status, body) = w.dropped(w.admin, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["main.sales", "main.sales.v"]);
    assert_eq!(
        (&body["next_page_token"], &body["retention_days"]),
        (&Value::Null, &json!(7))
    );
    let item = &body["items"][0];
    assert_eq!(
        *item,
        json!({
            "id": schema.to_string(), "kind": "schema", "name": "main.sales",
            "parent_id": catalog.to_string(), "parent_dropped": false,
            "dropped_at": item["dropped_at"], "dropped_by": w.boss.to_string(), "dropped_by_name": "boss",
            "purge_after": item["purge_after"], "within": null,
            "children": 2, "purge_rows": 4, "purge_bytes": 42, "grants": 0, "name_taken": false,
        })
    );
    let at = |v: &Value| v.as_str().unwrap_or_default().parse::<Timestamp>();
    assert_eq!(
        at(&item["purge_after"])?.duration_since(at(&item["dropped_at"])?),
        WEEK
    );
    let alone = &body["items"][1];
    assert_eq!(
        (
            &alone["within"],
            &alone["parent_dropped"],
            &alone["children"]
        ),
        (&Value::Null, &json!(true), &json!(0))
    );

    // Who owns or dropped a row sees it; one who could read it does not.
    assert_eq!(w.listed(w.boss, "").await?, ["main.sales"]);
    assert_eq!(w.listed(w.owner, "").await?, ["main.sales.v"]);
    for query in ["", &format!("within={schema}"), "name=or%20ders"] {
        assert_eq!(w.listed(w.other, query).await?, [""; 0], "{query}");
    }

    // The filters.
    let within = format!("within={schema}");
    let mut went = w.listed(w.admin, &within).await?;
    went.sort();
    assert_eq!(went, ["main.sales.`or ders`", "main.sales.v2"]);
    assert_eq!(w.listed(w.owner, &within).await?, ["main.sales.`or ders`"]);
    let parent = format!("parent={schema}");
    assert_eq!(w.listed(w.admin, &parent).await?.len(), 3);
    let (_, body) = w.dropped(w.admin, &format!("kind=table&{parent}")).await?;
    let item = &body["items"][0];
    assert_eq!(
        (
            &item["id"],
            &item["within"],
            &item["grants"],
            &item["purge_bytes"],
            &item["purge_rows"]
        ),
        (
            &json!(table.to_string()),
            &json!(schema.to_string()),
            &json!(1),
            &json!(42),
            &json!(1)
        )
    );
    assert_eq!(w.listed(w.admin, "kind=view").await?, ["main.sales.v"]);
    assert_eq!(w.listed(w.admin, "name=V2").await?, ["main.sales.v2"]);
    assert_eq!(w.listed(w.admin, "name=%00").await?, [""; 0]);
    let nobody = format!("within={}", Uuid::new_v4());
    assert_eq!(w.listed(w.admin, &nobody).await?, [""; 0]);
    for bad in [
        "kind=secret",
        "within=x",
        "parent=main",
        "page_token=zz",
        "page_size=0",
    ] {
        assert_eq!(
            code(&w.dropped(w.admin, bad).await?),
            (400, "invalid_request"),
            "{bad}"
        );
    }
    assert_eq!(w.traces().await?, (vec![], vec![]));
    Ok(())
}

#[tokio::test]
async fn a_dropped_catalog_is_the_root_of_both_levels_and_a_reused_name_is_taken() -> TestResult {
    let w = world().await?;
    let first = w.object("view", "v", w.owner).await?;
    w.drop_object(first, w.owner).await?;
    let second = w.object("view", "v", w.owner).await?;
    let taken = async || -> Result<Vec<(Value, Value)>, Box<dyn Error>> {
        let (_, body) = w.dropped(w.admin, "name=V").await?;
        let items = body["items"].as_array().cloned().unwrap_or_default();
        Ok(items
            .into_iter()
            .map(|i| (i["id"].clone(), i["name_taken"].clone()))
            .collect())
    };
    let [first, second] = [first, second].map(|id| (id, json!(id.to_string())));
    assert_eq!(taken().await?, [(first.1.clone(), json!(true))]);
    w.drop_object(second.0, w.owner).await?;
    assert_eq!(
        taken().await?,
        [(second.1, json!(false)), (first.1.clone(), json!(false))]
    );
    let third = w.object("view", "v", w.owner).await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    trash()
        .drop_catalog(&mut tx, w.catalog, true, w.boss, Timestamp::now(), WEEK)
        .await?;
    tx.commit().await?;
    let (_, body) = w.dropped(w.admin, &format!("within={}", w.catalog)).await?;
    let mut found = names(&body);
    found.sort();
    assert_eq!(found, ["main.sales", "main.sales.v"]);
    for item in body["items"].as_array().into_iter().flatten() {
        assert_eq!(item["within"], json!(w.catalog.to_string()), "{item}");
        assert_eq!(item["parent_dropped"], json!(true), "{item}");
    }
    assert!(body.to_string().contains(&third.to_string()));
    let (_, body) = w.dropped(w.admin, "kind=catalog").await?;
    let item = &body["items"][0];
    assert_eq!(
        (
            &item["name"],
            &item["parent_id"],
            &item["children"],
            &item["purge_rows"]
        ),
        (&json!("main"), &Value::Null, &json!(1), &json!(5))
    );
    // A purge takes its rows out of the list at once.
    assert_eq!(
        w.purge(w.admin, &format!("catalogs/{}", w.catalog))
            .await?
            .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(w.listed(w.admin, "").await?, [""; 0]);
    Ok(())
}

#[tokio::test]
async fn the_list_pages_without_a_gap_also_past_rows_the_caller_lost() -> TestResult {
    let w = world().await?;
    // 1,100 views `other` dropped in two drops' times, and may no longer drop; then two older ones of their own, and
    // one more they may no longer drop.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by, deleted_at, purge_after, deleted_by) \
         SELECT $1, $2, gen_random_uuid(), $3, 'view', 'relation', 'v' || n, 'v' || n, \
                CASE WHEN n IN (1101, 1102) THEN $5 ELSE $4 END, $4, \
                now() - CASE WHEN n = 1103 THEN interval '3 hours' WHEN n > 1100 THEN interval '2 hours' ELSE (n % 2) * interval '1 hour' END, \
                now() + interval '1 day', $5 \
         FROM generate_series(1, 1103) n",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.schema)
    .bind(w.owner)
    .bind(w.other)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let pages = async |who: Uuid, size: usize| -> Result<Vec<Vec<String>>, Box<dyn Error>> {
        let mut pages = Vec::new();
        let mut query = format!("kind=view&page_size={size}");
        loop {
            let (status, body) = w.dropped(who, &query).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            pages.push(names(&body));
            let Some(token) = body["next_page_token"].as_str() else {
                return Ok(pages);
            };
            query = format!("kind=view&page_size={size}&page_token={token}");
        }
    };
    let all = pages(w.admin, 200).await?;
    assert_eq!(
        all.iter().map(Vec::len).collect::<Vec<_>>(),
        [200, 200, 200, 200, 200, 103]
    );
    let mut every: Vec<String> = all.into_iter().flatten().collect();
    every.sort();
    every.dedup();
    assert_eq!(every.len(), 1103);

    // The first page reads its 1,000 rows and shows none; the token goes on to the caller's own.
    let mut own = pages(w.other, 200).await?;
    own.iter_mut().for_each(|page| page.sort());
    assert_eq!(own, [vec![], vec!["main.sales.v1101", "main.sales.v1102"]]);
    // The last page is full: no token to an empty one, nor for the hidden row behind it.
    assert_eq!(
        pages(w.other, 1)
            .await?
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>(),
        [0, 1, 1]
    );

    let (_, body) = w.dropped(w.admin, "kind=view&page_size=1").await?;
    let token = body["next_page_token"].as_str().unwrap_or_default();
    let other = w.dropped(w.admin, &format!("page_token={token}")).await?;
    assert_eq!(code(&other), (400, "invalid_request"));
    Ok(())
}

#[tokio::test]
async fn a_live_securable_takes_grants_and_one_in_the_trash_is_absent_to_all_but_a_revoke()
-> TestResult {
    let w = world().await?;
    let table = w.object("table", "t", w.owner).await?;
    w.enter(w.owner).await?;
    w.enter(w.other).await?;
    let object = format!("table/{table}");
    let get = format!("grants?object={object}");

    // Live: the owner grants, the grantee sees the object, and it is listed as shared. An id under another kind's
    // word, of no row, or that is no id, is absent.
    assert_eq!(
        w.change_grant("POST", w.owner, &object, w.other).await?,
        200
    );
    assert_eq!(w.read(w.other, &get).await?.0, 200);
    let shared = "shared?direction=with_me&kind=table";
    assert_eq!(w.read(w.other, shared).await?.1["items"][0]["name"], "t");
    for absent in [
        format!("view/{table}"),
        format!("table/{}", Uuid::new_v4()),
        "table/x".to_owned(),
    ] {
        for method in ["POST", "DELETE"] {
            assert_eq!(
                w.change_grant(method, w.admin, &absent, w.other).await?,
                404,
                "{method} {absent}"
            );
        }
    }
    // A managed catalog is no foreign one.
    let foreign = format!("grants?object=foreign_catalog/{}", w.catalog);
    assert_eq!(w.read(w.admin, &foreign).await?.0, 404);
    for (kind, id) in [("catalog", w.catalog), ("schema", w.schema)] {
        let (status, body) = w
            .read(w.admin, &format!("grants?object={kind}/{id}"))
            .await?;
        assert_eq!(status, 200, "{kind}: {body}");
    }

    // In the trash: no one reads or adds a grant on it, and the grant that was there stays.
    w.drop_object(table, w.owner).await?;
    for who in [w.admin, w.owner, w.other] {
        assert_eq!(w.read(who, &get).await?.0, 404);
        assert_eq!(w.change_grant("POST", who, &object, w.boss).await?, 404);
    }
    let items = w.read(w.other, shared).await?.1["items"].clone();
    assert_eq!(items, json!([]));
    assert_eq!(w.grants_on(table).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_revoke_in_the_trash_is_for_who_sees_it_there_and_stays_after_the_undrop() -> TestResult {
    let w = world().await?;
    let table = w.object("table", "t", w.owner).await?;
    let view = w.object("view", "v", w.owner).await?;
    for who in [w.owner, w.other] {
        w.enter(who).await?;
    }
    for id in [table, view] {
        let kind = if id == table { "table" } else { "view" };
        w.grant(w.boss, "READ", "", kind, id).await?;
        w.grant(w.other, "READ", "", kind, id).await?;
    }
    // `other` manages the table, but neither owns it nor dropped it.
    w.grant(w.other, "MANAGE", "", "table", table).await?;
    w.drop_object(table, w.owner).await?;
    w.drop_object(view, w.owner).await?;
    let (on_table, on_view) = (format!("table/{table}"), format!("view/{view}"));

    // A manager of it and a reader of it do not see it in the trash: `404`, no record, and the grants stay.
    for object in [&on_table, &on_view] {
        assert_eq!(
            w.change_grant("DELETE", w.other, object, w.boss).await?,
            404
        );
    }
    assert_eq!(
        (w.grants_on(table).await?, w.grants_on(view).await?),
        (3, 2)
    );
    assert_eq!(w.traces().await?.0, Vec::<String>::new());

    // Its owner and an admin revoke there, each with its record, and the trash counts one less.
    assert_eq!(
        w.change_grant("DELETE", w.owner, &on_table, w.other)
            .await?,
        204
    );
    assert_eq!(
        w.change_grant("DELETE", w.admin, &on_table, w.boss).await?,
        204
    );
    assert_eq!(w.traces().await?.0, ["grant.delete allowed"; 2]);
    let body = w.dropped(w.admin, "kind=table").await?.1;
    assert_eq!(body["items"][0]["grants"], 1);

    // The undrop brings the rest back, not what was revoked: `boss` manages it through the schema, so `other` shows.
    assert_eq!(w.undrop(w.admin, &format!("objects/{table}")).await?.0, 200);
    assert_eq!(w.grants_on(table).await?, 1);

    // The one who dropped it revokes while they still manage it.
    w.drop_object(table, w.other).await?;
    w.grant(w.boss, "READ", "", "table", table).await?;
    assert_eq!(
        w.change_grant("DELETE", w.other, &on_table, w.boss).await?,
        204
    );
    assert_eq!(w.grants_on(table).await?, 1);

    // The organization admin role alone does not see the trash.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(w.org)
    .bind(w.boss)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let own = w.object("view", "v2", w.owner).await?;
    w.grant(w.other, "READ", "", "view", own).await?;
    w.drop_object(own, w.owner).await?;
    give_parents(&w, w.admin).await?;
    let object = format!("view/{own}");
    assert_eq!(
        w.change_grant("DELETE", w.boss, &object, w.other).await?,
        404
    );
    assert_eq!(w.grants_on(own).await?, 1);
    Ok(())
}

/// An agent manages nothing, what it owns included (rule 8), so the trash is as absent to
/// it as to a stranger.
#[tokio::test]
async fn an_agent_neither_sees_nor_changes_what_it_owns_in_the_trash() -> TestResult {
    let w = world().await?;
    w.enter(w.owner).await?;
    // Rows alone, which an owner who is a person may purge.
    let view = w.object("view", "v", w.owner).await?;
    w.grant(w.other, "READ", "", "view", view).await?;
    w.grant(w.owner, "CREATE", "view", "schema", w.schema)
        .await?;
    w.drop_object(view, w.admin).await?;
    assert_eq!(w.listed(w.owner, "").await?, ["main.sales.v"]);

    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE principals SET kind = 'agent', email = NULL, email_key = NULL WHERE id = $1",
    )
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    assert_eq!(w.listed(w.owner, "").await?, Vec::<String>::new());
    let object = format!("view/{view}");
    assert_eq!(
        w.change_grant("DELETE", w.owner, &object, w.other).await?,
        404
    );
    let what = format!("objects/{view}");
    for answer in [
        w.undrop(w.owner, &what).await?,
        w.purge(w.owner, &what).await?,
    ] {
        assert_eq!(code(&answer), (404, "not_found"));
    }
    assert_eq!(w.grants_on(view).await?, 1);
    assert_eq!(w.traces().await?, (vec![], vec![]));
    Ok(())
}

/// Gives the catalog and the schema to `to`, so `boss` owns nothing above an object.
async fn give_parents(w: &World, to: Uuid) -> TestResult {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE catalogs SET owner_id = $1")
        .bind(to)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE schemas SET owner_id = $1")
        .bind(to)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_undrop_brings_the_grants_back_as_they_were() -> TestResult {
    let w = world().await?;
    let table = w.object("table", "t", w.owner).await?;
    w.enter(w.owner).await?;
    w.enter(w.other).await?;
    let object = format!("table/{table}");
    let get = format!("grants?object={object}");
    assert_eq!(
        w.change_grant("POST", w.owner, &object, w.other).await?,
        200
    );
    let stored = async || -> Result<(String, i64), Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let rows = sqlx::query_as(
            "SELECT (SELECT jsonb_agg(to_jsonb(g) ORDER BY g.id)::text FROM grants g WHERE g.object_id = v.object_id), \
                    v.version FROM grant_versions v WHERE v.object_id = $1",
        )
        .bind(table.to_string())
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    };
    let before = stored().await?;
    assert_eq!(before.1, 1);
    assert_eq!(w.read(w.other, &get).await?.0, 200);

    // With its schema, so the undrop of the parent is what restores them.
    w.drop_schema(w.boss).await?;
    assert_eq!(w.read(w.other, &get).await?.0, 404);
    let schema = format!("schemas/{}", w.schema);
    let (status, body) = w.undrop(w.admin, &schema).await?;
    assert_eq!(
        (status, &body["restored_children"]),
        (StatusCode::OK, &json!(1))
    );
    assert_eq!(w.read(w.other, &get).await?.0, 200);
    assert_eq!(stored().await?, before);
    Ok(())
}

#[tokio::test]
async fn an_undrop_past_the_objects_a_schema_holds_is_refused_and_restores_nothing() -> TestResult {
    let w = world().await?;
    let view = w.object("view", "v", w.owner).await?;
    w.drop_object(view, w.owner).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         SELECT $1, $2, gen_random_uuid(), $3, 'view', 'relation', 'n' || i, 'n' || i, $4, $4 \
         FROM generate_series(1, $5::bigint) i",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.schema)
    .bind(w.owner)
    .bind(Limits::default().objects)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let what = format!("objects/{view}");
    assert_eq!(
        code(&w.undrop(w.admin, &what).await?),
        (403, "quota_exceeded")
    );
    assert_eq!(w.listed(w.admin, "").await?, ["main.sales.v"]);
    assert_eq!(w.traces().await?.1, Vec::<String>::new());
    Ok(())
}

/// Drops of every level, undrops, purges and the sweeper, all at once over one tree, 100 times: they take their locks
/// in one order, so the database never has to break a deadlock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drops_undrops_purges_and_the_sweeper_never_deadlock() -> TestResult {
    let mut w = world().await?;
    let (org, ws) = (w.org, w.ws);
    for round in 0..100 {
        // A tree of its own: a live schema and one in the trash, a view in each.
        let mut tx = w.db.store.workspace(org, ws).await?;
        w.catalog = sqlx::query_scalar(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $4, $4, 'managed', $3, $3) RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(w.boss)
        .bind(format!("c{round}"))
        .fetch_one(&mut *tx)
        .await?;
        let mut schemas = Vec::new();
        for name in ["dropped", "live"] {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), $3, $5, $5, $4, $4) RETURNING id",
            )
            .bind(org)
            .bind(ws)
            .bind(w.catalog)
            .bind(w.boss)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            schemas.push(id);
        }
        tx.commit().await?;
        let mut views = Vec::new();
        for schema in &schemas {
            w.schema = *schema;
            let view = w.object("view", "v", w.owner).await?;
            w.grant(w.other, "READ", "", "view", view).await?;
            views.push(view);
        }
        w.schema = schemas[0];
        w.drop_schema(w.boss).await?;
        let in_trash = round % 2 == 1;
        if in_trash {
            let mut tx = w.db.store.workspace(org, ws).await?;
            trash()
                .drop_catalog(&mut tx, w.catalog, true, w.boss, Timestamp::now(), WEEK)
                .await?;
            tx.commit().await?;
        }

        let catalog = format!("catalogs/{}", w.catalog);
        let schema = format!("schemas/{}", schemas[0]);
        let view = format!("view/{}", views[0]);
        let catalog_change = async {
            if in_trash {
                return w.purge(w.admin, &catalog).await.map(|a| code(&a).0);
            }
            let mut tx = w.db.store.workspace(org, ws).await?;
            lock_permissions(&mut tx, ws).await?;
            trash()
                .drop_catalog(&mut tx, w.catalog, true, w.boss, Timestamp::now(), WEEK)
                .await?;
            tx.commit().await?;
            Ok(200)
        };
        let object_drop = async {
            let mut tx = w.db.store.workspace(org, ws).await?;
            lock_permissions(&mut tx, ws).await?;
            let dropped = trash()
                .drop_object(&mut tx, views[1], w.owner, Timestamp::now(), WEEK)
                .await;
            match dropped {
                // The catalog's drop came first.
                Err(TrashError::NotFound) | Ok(_) => Ok::<_, Box<dyn Error>>(tx.commit().await?),
                Err(e) => Err(e.into()),
            }
        };
        let sweep = async {
            let work = trash().purge_work();
            loop {
                let mut tx = w.db.store.cross_organization().await?;
                let step = work.run(&mut tx, Timestamp::now()).await?;
                tx.commit().await?;
                if step == Step::Done {
                    return Ok::<_, Box<dyn Error>>(());
                }
            }
        };
        let (changed, undropped, purged, revoked, dropped, swept) = tokio::join!(
            catalog_change,
            w.undrop(w.admin, &schema),
            w.purge(w.admin, &schema),
            w.change_grant("DELETE", w.admin, &view, w.other),
            object_drop,
            sweep,
        );
        dropped?;
        swept?;
        for status in [changed?, code(&undropped?).0, code(&purged?).0, revoked?] {
            assert!(
                [200, 202, 204, 404, 409, 503].contains(&status),
                "round {round}: {status}"
            );
        }
    }
    // A session may hold its counts back for seconds; one that ends reports them.
    let mut admin = w.db.connect_admin().await?;
    // The answer is `false` for one that ended by itself meanwhile, so what counts is that none is left.
    sqlx::query(
        "SELECT pg_terminate_backend(pid, 10000) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'",
    )
    .execute(&mut admin)
    .await?;
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(left, 0);
    let deadlocks: i64 = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(deadlocks, 0);
    Ok(())
}

#[tokio::test]
async fn a_folder_of_a_volume_takes_grants_under_its_normalised_prefix() -> TestResult {
    let w = world().await?;
    let volume = w.object("volume", "v", w.owner).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
         VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(volume)
    .bind(w.owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.enter(w.owner).await?;
    w.enter(w.other).await?;
    let folder = format!("volume_path/{volume}/in/a");

    // With and without the last `/`, one folder.
    for object in [folder.clone(), format!("{folder}/")] {
        assert_eq!(
            w.change_grant("POST", w.owner, &object, w.other).await?,
            200,
            "{object}"
        );
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT object_type, object_id FROM grants WHERE object_type = 'volume_path'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        rows,
        [("volume_path".to_owned(), format!("{volume}/in/a/"))]
    );
    let (status, shared) = w.read(w.other, "shared?direction=with_me").await?;
    assert_eq!(status, 200);
    assert!(shared.to_string().contains("v/in/a/"), "{shared}");

    for (bad, class) in [
        ("", "KRISHIV_FILE_PATH_INVALID"),
        ("in//a", "KRISHIV_FILE_PATH_INVALID"),
        (&"a".repeat(513), "KRISHIV_FILE_PATH_INVALID"),
        ("in/../a", "KRISHIV_NAME_RESERVED"),
        (".versions/x", "KRISHIV_NAME_RESERVED"),
        (".staging/", "KRISHIV_NAME_RESERVED"),
    ] {
        let object = format!("volume_path/{volume}/{bad}");
        let (status, body) = w.read(w.owner, &format!("grants?object={object}")).await?;
        assert_eq!(status, 400, "{bad:?}: {body}");
        assert!(body.to_string().contains(class), "{bad:?}: {body}");
    }
    for absent in [
        format!("volume_path/{}/in/", Uuid::new_v4()),
        "volume_path/v/in/".to_owned(),
        format!("volume_path/{}/in/", w.catalog),
    ] {
        assert_eq!(
            w.change_grant("POST", w.owner, &absent, w.other).await?,
            404,
            "{absent}"
        );
    }

    let (status, listed) = w.read(w.owner, &format!("grants?object={folder}")).await?;
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed
            .to_string()
            .contains(&PersonId::from_uuid(w.other).to_string()),
        "{listed}"
    );

    // Paths are compared byte for byte: a composed and a decomposed `é` are two folders.
    for accent in ["\u{e9}", "e\u{301}"] {
        let object = format!("volume_path/{volume}/{accent}");
        assert_eq!(
            w.change_grant("POST", w.owner, &object, w.other).await?,
            200
        );
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let folders: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT object_id) FROM grants WHERE object_type = 'volume_path'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(folders, 3);

    // In the trash it is absent, but for a revoke.
    w.drop_object(volume, w.owner).await?;
    assert_eq!(
        w.change_grant("POST", w.owner, &folder, w.other).await?,
        404
    );
    assert_eq!(
        w.change_grant("DELETE", w.owner, &folder, w.other).await?,
        204
    );
    Ok(())
}
