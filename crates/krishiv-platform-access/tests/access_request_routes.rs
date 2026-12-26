// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `/api/v1/w/{ws}/access-requests` through the frame with `DecisionCheck`, against a test database: who may ask and
//! for what, the one open request per person and object, approving and declining with the grant, records and events,
//! the refusals that leave a request open, who sees which requests, and the `403` that names an object to ask for.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::access_request_routes::mount_access_requests;
use krishiv_platform_access::access_requests::{MESSAGE_MAX, asks, entries};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::{DecisionCheck, Resolve, ResolveFuture, workspace_node};
use krishiv_platform_access::decision::{Kind, Node, Verb};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, workspace_named,
};
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, FrameConfig, Listener, Method, RouteEntry, RouteTable,
};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Answer = Result<(StatusCode, Value), Box<dyn Error>>;

/// A route on one job, behind `RUN`: the `403` that names the job comes from the access check.
static JOB_RUN: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs-x/{job}",
    Credential::Needs {
        verb: "run",
        resource_kind: "job",
    },
    Audit::ReadNotRecorded,
);

/// One minute, taken once, so a case's denials never split across two minutes' counters.
fn denial_clock() -> Arc<dyn krishiv_platform_types::clock::Clock> {
    static START: OnceLock<jiff::Timestamp> = OnceLock::new();
    Arc::new(ManualClock::at(*START.get_or_init(jiff::Timestamp::now)))
}

/// The one object `thing` of a kind, owned by `owner`, until `gone`.
#[derive(Clone)]
struct Thing {
    kind: Kind,
    id: Uuid,
    owner: Uuid,
    gone: Arc<AtomicBool>,
}

impl Thing {
    fn node(&self) -> Node {
        Node {
            kind: self.kind,
            id: self.id.to_string(),
            owner: Some(self.owner),
        }
    }

    fn is(&self, id: &str) -> bool {
        id.parse::<Uuid>().ok() == Some(self.id) && !self.gone.load(Ordering::SeqCst)
    }
}

impl ObjectPath for Thing {
    fn path<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            Ok(self.is(id).then(|| {
                vec![
                    workspace_named(workspace),
                    Named {
                        node: self.node(),
                        wire: self.id.to_string(),
                    },
                ]
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                let path = self.path(store, org, workspace, id).await?;
                out.push(path.map(|path| Listed {
                    path,
                    name: "Nightly".to_owned(),
                }));
            }
            Ok(out)
        })
    }
}

impl Resolve for Thing {
    fn resolve<'a>(
        &'a self,
        _store: &'a Store,
        _org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            Ok(params
                .iter()
                .any(|(name, value)| name == "job" && self.is(value))
                .then(|| vec![workspace_node(workspace), self.node()]))
        })
    }
}

/// One organization with the workspaces `ws` and `other_ws`. `admin` has the role in both; `asker`, `manager`, `owner`
/// (of the objects), `sp` and `agent` are members of both without a role; `stranger` is a member of neither.
struct World {
    db: Arc<TestDb>,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    admin: Uuid,
    asker: Uuid,
    manager: Uuid,
    owner: Uuid,
    sp: Uuid,
    agent: Uuid,
    stranger: Uuid,
    /// The id every kind's object has.
    thing: Uuid,
    gone: Arc<AtomicBool>,
}

async fn world() -> Result<World, Box<dyn Error>> {
    seed(Arc::new(TestDb::new().await?)).await
}

async fn seed(db: Arc<TestDb>) -> Result<World, Box<dyn Error>> {
    let w = World {
        db,
        org: Uuid::new_v4(),
        ws: Uuid::new_v4(),
        other_ws: Uuid::new_v4(),
        admin: Uuid::new_v4(),
        asker: Uuid::new_v4(),
        manager: Uuid::new_v4(),
        owner: Uuid::new_v4(),
        sp: Uuid::new_v4(),
        agent: Uuid::new_v4(),
        stranger: Uuid::new_v4(),
        thing: Uuid::new_v4(),
        gone: Arc::default(),
    };
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    for (ws, name) in [(w.ws, "a"), (w.other_ws, "b")] {
        let label = format!("l{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'local')",
        )
        .bind(w.org)
        .bind(ws)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    }
    for (id, kind, name) in [
        (w.admin, "person", "admin"),
        (w.asker, "person", "asker"),
        (w.manager, "person", "manager"),
        (w.owner, "person", "owner"),
        (w.stranger, "person", "stranger"),
        (w.sp, "service", "sp"),
        (w.agent, "agent", "agent"),
    ] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             SELECT $1, $2, $3, $4, $4, e, e \
             FROM (SELECT CASE WHEN $3 = 'person' THEN $4 || '@example.com' END AS e) AS email",
        )
        .bind(w.org)
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    for ws in [w.ws, w.other_ws] {
        for member in [w.admin, w.asker, w.manager, w.owner, w.sp, w.agent] {
            w.exec_in(
                ws,
                "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
                 VALUES ($1, $2, $3, $3)",
                &[w.org, ws, member],
            )
            .await?;
        }
        w.exec_in(
            ws,
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $3)",
            &[w.org, ws, w.admin],
        )
        .await?;
    }
    // A live row for each kind whose rows an ask or a grant locks. They share the one id, which is all the lock reads.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for sql in [
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $3, 's', 's', $4, $4)",
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, $3, $3, 'table', 'relation', 't', 't', $4, $4)",
        "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, allowed_values, owner_id, created_by) \
         VALUES ($1, $2, $3, 'pii', 'pii', '{email,phone}', $4, $4)",
    ] {
        sqlx::query(sql)
            .bind(w.org)
            .bind(w.ws)
            .bind(w.thing)
            .bind(w.owner)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(w)
}

impl World {
    async fn exec_in(&self, ws: Uuid, sql: &'static str, binds: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        let mut query = sqlx::query(sql);
        for b in binds {
            query = query.bind(*b);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Gives `who` `verb` on the object of `kind`, past the routes.
    async fn give(&self, who: Uuid, kind: Kind, verb: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(kind.word())
        .bind(self.thing.to_string())
        .bind(verb)
        .bind(who)
        .bind(self.admin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The verbs `who` holds by a row on the object of `kind`.
    async fn held(&self, who: Uuid, kind: Kind) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT verb FROM grants WHERE grantee_id = $1 AND object_type = $2 AND object_id = $3",
        )
        .bind(who)
        .bind(kind.word())
        .bind(self.thing.to_string())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let held: BTreeSet<String> = rows.iter().cloned().collect();
        assert_eq!(held.len(), rows.len(), "a verb was granted twice");
        Ok(held)
    }

    /// `(state, verbs, message, version)` of every request of the workspace, oldest first.
    async fn rows(&self) -> Result<Vec<(String, Vec<String>, String, i64)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT state, verbs, message, version FROM access_requests ORDER BY created_at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// `(action, outcome, the whole record as text)` of the workspace's records, oldest first.
    async fn records(&self) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, audit_records::text FROM audit_records ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// How many `access_request` events the organization's outbox has.
    async fn events(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n =
            sqlx::query_scalar("SELECT count(*) FROM outbox WHERE subject_type = 'access_request'")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(n)
    }

    /// `(person, kind, subject kind, subject id)` of every notice, sorted.
    async fn told(&self) -> Result<Vec<(Uuid, String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let mut rows: Vec<_> =
            sqlx::query_as("SELECT principal_id, kind, subject_kind, subject_id FROM notices")
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        rows.sort();
        Ok(rows)
    }

    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let thing = |kind| Thing {
            kind,
            id: self.thing,
            owner: self.owner,
            gone: Arc::clone(&self.gone),
        };
        let mut routes = GrantRoutes::new(self.db.store.clone()).with_clock(denial_clock());
        for kind in Kind::ALL {
            if kind != Kind::Workspace {
                routes = routes.with(kind, Arc::new(thing(kind)));
            }
        }
        let mut table = entries();
        table.push(&JOB_RUN);
        let table = RouteTable::new(table).map_err(|p| format!("{p:?}"))?;
        let check = DecisionCheck::new(self.db.store.clone(), Arc::new(Cache::default()))
            .with("job", Arc::new(thing(Kind::Job)))
            .with_requests(routes.clone());
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(check))
            .denials(Denials::new(self.db.store.clone(), denial_clock()))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        let router = mount_access_requests(router, &routes)?
            .mount(&JOB_RUN, || async { StatusCode::NO_CONTENT })?;
        Ok(router.finish((), FrameConfig::default())?)
    }

    async fn send(&self, who: Uuid, method: &str, uri: &str, body: Option<Value>) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("user-agent", "access-request-routes-test/1");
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
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    fn uri(ws: Uuid) -> String {
        format!("/api/v1/w/{}/access-requests", WorkspaceId::from_uuid(ws))
    }

    fn object(&self, kind: Kind) -> String {
        format!("{}/{}", kind.word(), self.thing)
    }

    async fn ask(&self, who: Uuid, kind: Kind, verbs: &[&str]) -> Answer {
        let body =
            json!({"object": self.object(kind), "verbs": verbs, "message": "for the report"});
        self.send(who, "POST", &Self::uri(self.ws), Some(body))
            .await
    }

    async fn approve(&self, who: Uuid, request: &str, verbs: &[&str]) -> Answer {
        let uri = format!("{}/{request}:approve", Self::uri(self.ws));
        self.send(who, "POST", &uri, Some(json!({"verbs": verbs})))
            .await
    }

    async fn decline(&self, who: Uuid, request: &str) -> Answer {
        let uri = format!("{}/{request}:decline", Self::uri(self.ws));
        self.send(who, "POST", &uri, None).await
    }

    /// The ids of the requests `who` is shown in `ws`.
    async fn list(&self, who: Uuid, ws: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let (status, body) = self.send(who, "GET", &Self::uri(ws), None).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body["items"].as_array().ok_or("no items")?;
        Ok(items.iter().map(id_of).collect())
    }

    /// `asker` with `READ` on the job and an open request for `WRITE`.
    async fn asked(&self) -> Result<String, Box<dyn Error>> {
        self.give(self.asker, Kind::Job, "READ").await?;
        let (status, body) = self.ask(self.asker, Kind::Job, &["WRITE"]).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(id_of(&body))
    }

    /// The one request is still open and `asker` has no more than the `READ` they had.
    async fn still_open(&self) -> TestResult {
        let rows = self.rows().await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "open");
        assert_eq!(
            self.held(self.asker, Kind::Job).await?,
            BTreeSet::from(["READ".to_owned()])
        );
        Ok(())
    }
}

fn id_of(request: &Value) -> String {
    request["id"].as_str().unwrap_or_default().to_owned()
}

/// `body` without the parts that differ from one request to the next.
fn told(body: &Value, id: &str) -> String {
    let mut error = body["error"].clone();
    if let Some(error) = error.as_object_mut() {
        error.remove("support_id");
    }
    error.to_string().replace(id, "ID")
}

#[tokio::test]
async fn a_hidden_object_and_an_absent_one_are_the_same_404_and_a_visible_one_is_named()
-> TestResult {
    let w = world().await?;
    let absent = Uuid::new_v4();
    let open = |id: Uuid| format!("/api/v1/w/{}/jobs-x/{id}", WorkspaceId::from_uuid(w.ws));
    let post = |id: Uuid| json!({"object": format!("job/{id}"), "verbs": ["RUN"]});
    let uri = World::uri(w.ws);

    let hidden = w.send(w.asker, "GET", &open(w.thing), None).await?;
    let missing = w.send(w.asker, "GET", &open(absent), None).await?;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(
        told(&hidden.1, &w.thing.to_string()),
        told(&missing.1, &absent.to_string())
    );
    assert!(!hidden.1.to_string().contains("access_request"));
    assert!(!hidden.1.to_string().contains("Nightly"));

    let hidden = w.send(w.asker, "POST", &uri, Some(post(w.thing))).await?;
    let missing = w.send(w.asker, "POST", &uri, Some(post(absent))).await?;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(
        told(&hidden.1, &w.thing.to_string()),
        told(&missing.1, &absent.to_string())
    );
    assert_eq!(w.rows().await?.len(), 0);

    w.give(w.asker, Kind::Job, "READ").await?;
    let (status, body) = w.send(w.asker, "GET", &open(w.thing), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["details"]["access_request"],
        json!({
            "object": w.object(Kind::Job),
            "name": "Nightly",
            "owner": {"id": PersonId::from_uuid(w.owner).to_string(), "name": "owner"},
        }),
        "{body}"
    );
    let (status, _) = w.ask(w.asker, Kind::Job, &["RUN"]).await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn only_an_active_person_is_offered_a_request_or_can_make_one() -> TestResult {
    let w = world().await?;
    let open = format!(
        "/api/v1/w/{}/jobs-x/{}",
        WorkspaceId::from_uuid(w.ws),
        w.thing
    );
    for who in [w.sp, w.agent, w.asker] {
        w.give(who, Kind::Job, "READ").await?;
    }
    w.exec_in(
        w.ws,
        "UPDATE principals SET state = 'deactivated' WHERE id = $1",
        &[w.asker],
    )
    .await?;
    for who in [w.sp, w.agent, w.asker] {
        let (status, body) = w.send(who, "GET", &open, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!body.to_string().contains("access_request"), "{body}");
        let (status, body) = w.ask(who, Kind::Job, &["RUN"]).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let (status, _) = w.ask(w.stranger, Kind::Job, &["RUN"]).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.rows().await?.len(), 0);
    Ok(())
}

const WORDS: [(&str, Verb); 6] = [
    ("USE", Verb::Use),
    ("READ", Verb::Read),
    ("WRITE", Verb::Write),
    ("RUN", Verb::Run),
    ("RUN CODE", Verb::RunCode),
    ("MANAGE", Verb::Manage),
];

#[tokio::test]
async fn a_request_takes_exactly_the_verbs_its_kind_offers() -> TestResult {
    let w = world().await?;
    for kind in Kind::ALL {
        if kind == Kind::Workspace {
            continue;
        }
        w.give(w.asker, kind, "READ").await?;
        for (word, verb) in WORDS {
            let (status, body) = w.ask(w.asker, kind, &[word]).await?;
            let case = format!("{word} on {}: {body}", kind.word());
            let held = body.to_string().contains("already have this access");
            if !asks(kind, verb) {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{case}");
                assert!(!held, "{case}");
            } else if verb == Verb::Read {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{case}");
                assert!(held, "{case}");
            } else {
                assert_eq!(status, StatusCode::OK, "{case}");
                assert_eq!(body["verbs"], json!([word]), "{case}");
            }
        }
        for verbs in [vec![], vec!["WRITE", "WRITE"], vec!["CREATE"], vec!["x"]] {
            let (status, body) = w.ask(w.asker, kind, &verbs).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{verbs:?}: {body}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_approval_takes_exactly_the_verbs_its_kind_offers() -> TestResult {
    let w = world().await?;
    for kind in Kind::ALL {
        if !WORDS.iter().any(|(_, verb)| asks(kind, *verb)) {
            continue;
        }
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
             VALUES ($1, $2, $3, $4, $5, $6, ARRAY['READ'])",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .bind(w.asker)
        .bind(kind.word())
        .bind(w.thing.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let request = krishiv_platform_types::AccessRequestId::from_uuid(id).to_string();
        let (good, bad): (Vec<_>, Vec<_>) = WORDS.iter().partition(|(_, verb)| asks(kind, *verb));
        for (word, _) in bad {
            let (status, body) = w.approve(w.admin, &request, &[word]).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{word}: {body}");
        }
        for verbs in [vec![], vec!["READ", "READ"]] {
            let (status, body) = w.approve(w.admin, &request, &verbs).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{verbs:?}: {body}");
        }
        assert_eq!(w.held(w.asker, kind).await?.len(), 0);
        let good: Vec<&str> = good.iter().map(|(word, _)| *word).collect();
        let (status, body) = w.approve(w.admin, &request, &good).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "approved");
        let want: BTreeSet<String> = good.iter().map(|word| (*word).to_owned()).collect();
        assert_eq!(w.held(w.asker, kind).await?, want, "{}", kind.word());
    }
    Ok(())
}

/// The path still names the object, as one read before the drop does: the lock sees the trash.
#[tokio::test]
async fn an_object_dropped_since_its_path_was_read_is_absent() -> TestResult {
    let w = world().await?;
    w.give(w.asker, Kind::Table, "READ").await?;
    w.exec_in(
        w.ws,
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        &[w.thing],
    )
    .await?;
    let (status, body) = w.ask(w.asker, Kind::Table, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(w.rows().await?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn asking_again_updates_the_open_request_and_two_at_once_make_one() -> TestResult {
    let w = world().await?;
    let first = w.asked().await?;
    let body = json!({"object": w.object(Kind::Job), "verbs": ["RUN", "WRITE"], "message": "both"});
    let (status, body) = w
        .send(w.asker, "POST", &World::uri(w.ws), Some(body))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(id_of(&body), first);
    assert_eq!(body["version"], 2);
    let rows = w.rows().await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.len(), 2);
    assert_eq!(rows[0].2, "both");

    w.give(w.asker, Kind::Alert, "READ").await?;
    let (one, two) = tokio::join!(
        w.ask(w.asker, Kind::Alert, &["WRITE"]),
        w.ask(w.asker, Kind::Alert, &["WRITE"])
    );
    let (one, two) = (one?, two?);
    assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK));
    assert_eq!(id_of(&one.1), id_of(&two.1));
    assert_eq!(w.rows().await?.len(), 2);

    // A decided request is history: the next one is new.
    let (status, _) = w.decline(w.owner, &first).await?;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = w.ask(w.asker, Kind::Job, &["WRITE"]).await?;
    assert_ne!(id_of(&body), first);
    assert_eq!(w.rows().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn the_owner_is_told_of_a_new_request_and_the_requester_of_the_decision() -> TestResult {
    let w = world().await?;
    let notice = |person, kind: &str, id: &str| {
        let subject = "access_request".to_owned();
        (person, kind.to_owned(), subject, id.to_owned())
    };
    let first = w.asked().await?;
    let mut want = vec![notice(w.owner, "access_request.received", &first)];
    assert_eq!(w.told().await?, want);

    // Asking again changes the open request; a refused decision changes nothing.
    let (status, _) = w.ask(w.asker, Kind::Job, &["RUN"]).await?;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = w.approve(w.asker, &first, &["RUN"]).await?;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(w.told().await?, want);

    let (status, body) = w.decline(w.owner, &first).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    want.push(notice(w.asker, "access_request.declined", &first));
    want.sort();
    assert_eq!(w.told().await?, want);

    // An approval is a share too.
    let (_, body) = w.ask(w.asker, Kind::Job, &["WRITE"]).await?;
    let second = id_of(&body);
    let (status, body) = w.approve(w.owner, &second, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    want.push(notice(w.owner, "access_request.received", &second));
    want.push(notice(w.asker, "access_request.approved", &second));
    let (share, job) = ("share.received".to_owned(), "job".to_owned());
    want.push((w.asker, share, job, w.thing.to_string()));
    want.sort();
    assert_eq!(w.told().await?, want);

    // Nobody who has left the workspace is told.
    let (_, body) = w.ask(w.asker, Kind::Job, &["RUN"]).await?;
    let third = id_of(&body);
    w.exec_in(
        w.ws,
        "DELETE FROM workspace_members WHERE principal_id = $1",
        &[w.asker],
    )
    .await?;
    let (status, body) = w.decline(w.owner, &third).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    want.push(notice(w.owner, "access_request.received", &third));
    want.sort();
    assert_eq!(w.told().await?, want);
    Ok(())
}

#[tokio::test]
async fn a_long_message_and_the_hundred_and_first_request_are_refused() -> TestResult {
    let w = world().await?;
    w.give(w.asker, Kind::Job, "READ").await?;
    for (message, want) in [
        ("é".repeat(MESSAGE_MAX), StatusCode::OK),
        ("é".repeat(MESSAGE_MAX + 1), StatusCode::BAD_REQUEST),
        ("a\0b".to_owned(), StatusCode::BAD_REQUEST),
    ] {
        let body = json!({"object": w.object(Kind::Job), "verbs": ["RUN"], "message": message});
        let (status, body) = w
            .send(w.asker, "POST", &World::uri(w.ws), Some(body))
            .await?;
        assert_eq!(status, want, "{body}");
    }
    w.exec_in(
        w.ws,
        "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
         SELECT $1, $2, gen_random_uuid(), $3, 'job', 'j' || n, ARRAY['RUN'] FROM generate_series(1, 99) AS n",
        &[w.org, w.ws, w.asker],
    )
    .await?;
    // The hundredth exists already and is updated; a new one is the hundred and first.
    let (status, _) = w.ask(w.asker, Kind::Job, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::OK);
    w.give(w.asker, Kind::Alert, "READ").await?;
    let (_, body) = w.ask(w.asker, Kind::Alert, &["WRITE"]).await?;
    assert_eq!(body["error"]["code"], "quota_exceeded", "{body}");
    assert_eq!(w.rows().await?.len(), 100);
    Ok(())
}

#[tokio::test]
async fn two_approvals_at_once_grant_once() -> TestResult {
    let w = world().await?;
    let request = w.asked().await?;
    let events = w.events().await?;
    let (one, two) = tokio::join!(
        w.approve(w.admin, &request, &["WRITE"]),
        w.approve(w.owner, &request, &["WRITE"])
    );
    let mut statuses = [one?.0, two?.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        w.held(w.asker, Kind::Job).await?,
        BTreeSet::from(["READ".to_owned(), "WRITE".to_owned()])
    );
    assert_eq!(w.events().await?, events + 1);
    let (status, _) = w.decline(w.admin, &request).await?;
    assert_eq!(status, StatusCode::CONFLICT);

    let records = w.records().await?;
    let of = |action: &str| {
        records
            .iter()
            .filter(|r| r.0 == action && r.1 == "allowed")
            .count()
    };
    assert_eq!(of("access_request.create"), 1, "{records:?}");
    assert_eq!(of("access_request.approve"), 1, "{records:?}");
    // A service principal that decided may be deleted later: the request is still listed.
    let gone = Uuid::now_v7();
    w.exec_in(w.ws, "UPDATE access_requests SET decided_by = $1", &[gone])
        .await?;
    assert_eq!(w.list(w.asker, w.ws).await?, vec![request.clone()]);
    // The message is the requester's prose: it is in no record.
    assert!(records.iter().all(|r| !r.2.contains("for the report")));
    Ok(())
}

/// A purge deletes the object's row and then its requests. An approval that starts in between waits for the object
/// before it takes the request, so the two never wait for each other, and it finds no request afterwards.
#[tokio::test]
async fn an_approval_during_a_purge_waits_and_grants_nothing() -> TestResult {
    let w = world().await?;
    w.give(w.asker, Kind::Table, "READ").await?;
    let (status, body) = w.ask(w.asker, Kind::Table, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = id_of(&body);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(w.thing)
        .execute(&mut *tx)
        .await?;
    let purge = async {
        let mut tx = tx;
        let started = std::time::Instant::now();
        loop {
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks \
                 WHERE NOT granted AND pg_backend_pid() = ANY (pg_blocking_pids(pid)))",
            )
            .fetch_one(&mut *tx)
            .await?;
            if waits {
                break;
            }
            if started.elapsed().as_secs() > 30 {
                return Err("the approval did not wait for the purge".into());
            }
        }
        purge_grants(&mut tx, w.org, w.ws, w.thing).await?;
        tx.commit().await?;
        TestResult::Ok(())
    };
    let (approved, purged) = tokio::join!(w.approve(w.admin, &request, &["WRITE"]), purge);
    purged?;
    let (status, body) = approved?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(w.rows().await?.len(), 0);
    assert_eq!(w.held(w.asker, Kind::Table).await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_decision_needs_manage_and_is_never_the_requesters_own() -> TestResult {
    let w = world().await?;
    let request = w.asked().await?;
    w.give(w.manager, Kind::Job, "MANAGE").await?;
    assert_eq!(w.list(w.manager, w.ws).await?, vec![request.clone()]);

    // MANAGE goes, READ stays: the object is still there for them, the decision is not.
    w.exec_in(
        w.ws,
        "UPDATE grants SET verb = 'READ' WHERE grantee_id = $1",
        &[w.manager],
    )
    .await?;
    assert_eq!(w.list(w.manager, w.ws).await?, Vec::<String>::new());
    for (status, body) in [
        w.approve(w.manager, &request, &["WRITE"]).await?,
        w.decline(w.manager, &request).await?,
        w.approve(w.asker, &request, &["WRITE"]).await?,
        w.decline(w.asker, &request).await?,
    ] {
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    w.still_open().await?;
    let refused = w.records().await?;
    let refused = refused
        .iter()
        .filter(|r| r.1 != "allowed" && r.0.starts_with("access_request."))
        .count();
    assert_eq!(refused, 4, "each decision's refusals are recorded");

    // Without any verb the request is not there at all.
    w.exec_in(
        w.ws,
        "DELETE FROM grants WHERE grantee_id = $1",
        &[w.manager],
    )
    .await?;
    let (status, _) = w.approve(w.manager, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Holding MANAGE does not let the requester decide their own.
    w.give(w.asker, Kind::Job, "MANAGE").await?;
    let (status, body) = w.approve(w.asker, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_requester_who_left_or_an_object_in_the_trash_leaves_the_request_open() -> TestResult {
    let w = world().await?;
    let request = w.asked().await?;

    w.gone.store(true, Ordering::SeqCst);
    let (status, _) = w.approve(w.admin, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w.decline(w.admin, &request).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.list(w.admin, w.ws).await?, Vec::<String>::new());
    w.gone.store(false, Ordering::SeqCst);
    w.still_open().await?;

    w.exec_in(
        w.ws,
        "DELETE FROM workspace_members WHERE principal_id = $1",
        &[w.asker],
    )
    .await?;
    let (status, body) = w.approve(w.admin, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    w.still_open().await?;
    w.exec_in(
        w.ws,
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, w.ws, w.asker],
    )
    .await?;

    w.exec_in(
        w.ws,
        "UPDATE principals SET state = 'deactivated' WHERE id = $1",
        &[w.asker],
    )
    .await?;
    let (status, body) = w.approve(w.admin, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    w.still_open().await?;
    // A request nobody can grant any more can still be closed.
    let (status, body) = w.decline(w.admin, &request).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "declined");
    Ok(())
}

#[tokio::test]
async fn a_request_is_seen_by_its_requester_and_its_managers_in_its_workspace_only() -> TestResult {
    let w = world().await?;
    let request = w.asked().await?;
    for who in [w.asker, w.owner, w.admin] {
        assert_eq!(w.list(who, w.ws).await?, vec![request.clone()]);
        assert_eq!(w.list(who, w.other_ws).await?, Vec::<String>::new());
    }
    assert_eq!(w.list(w.manager, w.ws).await?, Vec::<String>::new());
    for verb in ["approve", "decline"] {
        let uri = format!("{}/{request}:{verb}", World::uri(w.other_ws));
        let body = (verb == "approve").then(|| json!({"verbs": ["WRITE"]}));
        let (status, _) = w.send(w.admin, "POST", &uri, body).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    let theirs = seed(Arc::clone(&w.db)).await?;
    assert_eq!(
        theirs.list(theirs.admin, theirs.ws).await?,
        Vec::<String>::new()
    );
    let (status, _) = theirs.approve(theirs.admin, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Another organization's workspace is not there.
    let (status, _) = theirs
        .send(theirs.admin, "GET", &World::uri(w.ws), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    w.still_open().await?;

    // A decided one stays with its requester and leaves the managers' list.
    let (status, _) = w.approve(w.owner, &request, &["WRITE"]).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(w.list(w.asker, w.ws).await?, vec![request]);
    assert_eq!(w.list(w.owner, w.ws).await?, Vec::<String>::new());
    Ok(())
}
