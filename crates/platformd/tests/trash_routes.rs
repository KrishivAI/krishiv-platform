// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `:undrop` and `:purge` as `platformd` serves them (`catalog.md` section 10): the rights of the caller's real
//! grants, the answers, and what each change leaves in the audit log and the outbox.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::api::trash_routes::{entries, mount_trash};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId, WorkspaceId};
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
    })
}

impl World {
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
        Ok(mount_trash(router, &trash_routes(store))?.finish((), FrameConfig::default())?)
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
        .bind(if kind == "registered_model" { "model" } else { "relation" })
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

    /// `USE` on the catalog and the schema, so what lies in them can be seen.
    async fn enter(&self, who: Uuid) -> TestResult {
        self.grant(who, "USE", "", "catalog", self.catalog).await?;
        self.grant(who, "USE", "", "schema", self.schema).await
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
    assert_eq!(w.traces().await?, (vec![], vec![]));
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
    let (answer, ()) = tokio::join!(w.undrop(w.admin, &what), async {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let _ = held.commit().await;
    });
    assert_eq!(code(&answer?), (503, "unavailable"));
    assert_eq!(w.traces().await?, (vec![], vec![]));
    assert_eq!(w.undrop(w.admin, &what).await?.0, StatusCode::OK);
    Ok(())
}
