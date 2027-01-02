// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The lineage graph and impact routes as `platformd` decides them (LI-1c): a node the reader may not see is in no
//! answer, a path through such nodes is drawn dashed, a dropped object is told to workspace admins only, a view's
//! definition edges to who may read the view, and copies only when asked for.

use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_records::lineage_graph::{lineage_entries, mount_lineage};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, WorkspaceId};
use platformd::lineage_sight::lineage_routes;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with `main.sales`, owned by `boss` (a workspace admin); `reader` is a plain member who may enter it.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    boss: Uuid,
    reader: Uuid,
    schema: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, boss, reader, catalog, schema] = std::array::from_fn(|_| Uuid::new_v4());
    let w = World {
        db,
        org,
        ws,
        boss,
        reader,
        schema,
    };
    let mut tx = w.db.store.organization(org).await?;
    for sql in [
        "INSERT INTO organizations (id, name, name_key) SELECT $1, 'o', 'o' WHERE $2::uuid IS NOT NULL",
        "INSERT INTO endpoint_labels (region, label) SELECT 'local', $2::text WHERE $1::uuid IS NOT NULL",
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(ws)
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
    for id in [boss, reader] {
        w.run(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
            id,
        )
        .await?;
    }
    w.run(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
        boss,
    )
    .await?;
    let mut tx = w.db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
         VALUES ($1, $2, $3, 'main', 'main', 'managed', 'workspace', $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog)
    .bind(boss)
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
    .bind(boss)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.grant("USE", "catalog", catalog).await?;
    w.grant("USE", "schema", schema).await?;
    Ok(w)
}

impl World {
    /// A statement on the organization `$1`, the workspace `$2` and `id` `$3`.
    async fn run(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql)
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `verb` for `reader` on the securable `id` of type `on`.
    async fn grant(&self, verb: &str, on: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $4, $3::uuid::text, $5, '', $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(on)
        .bind(verb)
        .bind(self.reader)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A live object of `boss` in `sales`.
    async fn object(&self, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let ns = if kind == "volume" {
            "volume"
        } else {
            "relation"
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8, $8)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.schema)
        .bind(kind)
        .bind(ns)
        .bind(name)
        .bind(self.boss)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A table the reader may or may not read.
    async fn table(&self, name: &str, read: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = self.object("table", name).await?;
        if read {
            self.grant("READ", "table", id).await?;
        }
        Ok(id)
    }

    /// A stored edge between two tables, as the sink leaves it; `original` when a run that is no copy recorded it.
    async fn edge(&self, from: Uuid, to: Uuid, original: bool) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, \
                 source_id, source_name, target_kind, target_id, target_name, first_seen_at, last_seen_at, \
                 event_count, last_event_id, last_principal_id, has_original) \
             VALUES ($1, $2, 'table:' || $3::uuid, 'table:' || $4::uuid, 'ingest', 'table', $3, \
                 'main.sales.was_' || $3::uuid, 'table', $4, 'main.sales.was_' || $4::uuid, now(), now(), 1, \
                 gen_random_uuid(), 'p', $5)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(from)
        .bind(to)
        .bind(original)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A view of `boss`, which its analysis has not reached yet.
    async fn view(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = self.object("view", name).await?;
        self.run(
            "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             SELECT $1, $2, $3, '{\"spark\": \"SELECT 1\"}', created_by FROM objects \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            id,
        )
        .await?;
        Ok(id)
    }

    /// The analysis of `view` found that it reads the `kind` with this id, at the node `source`.
    async fn reads(&self, view: Uuid, kind: &str, id: Uuid, source: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, \
                 source_kind, source_id, source_catalog, source_schema, source_object) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, 'main', 'sales', 'a')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(view)
        .bind(source)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.run(
            "UPDATE lineage_views SET incomplete = false, reason = NULL, view_version = 1, analysed_at = now(), \
                 next_attempt_at = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND view_id = $3",
            view,
        )
        .await
    }

    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(lineage_entries()).map_err(|p| format!("{p:?}"))?;
        let store = self.db.store.clone();
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(DecisionCheck::new(
                store.clone(),
                Arc::new(Cache::default()),
            )))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        Ok(mount_lineage(router, &lineage_routes(store))?.finish((), FrameConfig::default())?)
    }

    async fn get(&self, who: Uuid, what: &str) -> Result<(u16, Value), Box<dyn Error>> {
        self.get_in(self.ws, who, what).await
    }

    /// `get` under the workspace id `ws` instead of the caller's own.
    async fn get_in(
        &self,
        ws: Uuid,
        who: Uuid,
        what: &str,
    ) -> Result<(u16, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(ws);
        let request = Request::get(format!("/api/v1/w/{ws}/lineage/{what}")).body(Body::empty())?;
        let response = self.app(who)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn ok(&self, who: Uuid, what: &str) -> Result<Value, Box<dyn Error>> {
        let (status, body) = self.get(who, what).await?;
        assert_eq!(status, 200, "{what}: {body}");
        Ok(body)
    }
}

fn key(id: Uuid) -> String {
    format!("table:{id}")
}

/// An error answer without the id that is new on every request.
fn told((status, mut body): (u16, Value)) -> (u16, Value) {
    if let Some(error) = body["error"].as_object_mut() {
        error.remove("support_id");
    }
    (status, body)
}

/// The keys of an answer's nodes, sorted.
fn nodes(body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| node["id"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    ids
}

fn keys(ids: &[Uuid]) -> Vec<String> {
    let mut keys: Vec<String> = ids.iter().map(|id| key(*id)).collect();
    keys.sort();
    keys
}

fn edge(from: Uuid, to: Uuid) -> Value {
    json!({"source": key(from), "target": key(to)})
}

#[tokio::test]
async fn a_hidden_node_is_in_no_answer_and_the_way_through_it_is_dashed() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let secret = w.table("secret_pay", false).await?;
    let c = w.table("c", true).await?;
    w.edge(a, secret, true).await?;
    w.edge(secret, c, true).await?;

    for what in [
        format!("graph?node={}", key(a)),
        format!("graph?node={}&direction=up", key(c)),
        format!("impact?node={}&change=drop", key(a)),
    ] {
        let body = w.ok(w.reader, &what).await?;
        let text = body.to_string();
        assert!(!text.contains(&secret.to_string()), "{what}: {text}");
        assert!(!text.contains("secret_pay"), "{what}: {text}");
    }
    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a, c]));
    assert_eq!(body["edges"], json!([]));
    assert_eq!(body["through_hidden"], json!([edge(a, c)]));
    assert_eq!(
        body["nodes"][0]["name"]
            .as_str()
            .map(|n| n.starts_with("main.sales.")),
        Some(true)
    );
    // Who sees all of them sees the way itself.
    let body = w.ok(w.boss, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a, secret, c]));
    assert_eq!(body["through_hidden"], json!([]));

    // A hidden node asked about is one that does not exist.
    let unknown = w
        .get(w.reader, &format!("graph?node={}", key(Uuid::new_v4())))
        .await?;
    let hidden = w
        .get(w.reader, &format!("graph?node={}", key(secret)))
        .await?;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND.as_u16());
    assert_eq!(told(hidden), told(unknown));
    Ok(())
}

// An edge can outlive its object's row (a purged object), and then nothing says what the caller
// could see of it: it is treated as dropped.
#[tokio::test]
async fn an_object_with_no_row_is_told_to_workspace_admins_only() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let purged = Uuid::new_v4();
    w.edge(a, purged, true).await?;

    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a]));
    assert_eq!(
        w.get(w.reader, &format!("graph?node={}", key(purged)))
            .await?
            .0,
        404
    );

    let body = w.ok(w.boss, &format!("graph?node={}", key(purged))).await?;
    assert_eq!(nodes(&body), keys(&[a, purged]));
    let node = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| node["id"] == key(purged).as_str());
    assert_eq!(
        node.map(|node| (node["dropped"].clone(), node["name"].clone())),
        Some((json!(true), json!(format!("main.sales.was_{purged}"))))
    );
    Ok(())
}

#[tokio::test]
async fn a_dropped_object_is_told_to_workspace_admins_only() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let gone = w.table("gone", true).await?;
    w.edge(a, gone, true).await?;
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        gone,
    )
    .await?;

    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a]));
    let dropped = w
        .get(w.reader, &format!("graph?node={}", key(gone)))
        .await?;
    let unknown = w
        .get(w.reader, &format!("graph?node={}", key(Uuid::new_v4())))
        .await?;
    assert_eq!(dropped.0, 404);
    assert_eq!(told(dropped), told(unknown));

    let body = w.ok(w.boss, &format!("graph?node={}", key(gone))).await?;
    assert_eq!(nodes(&body), keys(&[a, gone]));
    let dropped = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| node["id"] == key(gone).as_str());
    assert_eq!(
        dropped.map(|node| (node["dropped"].clone(), node["name"].clone())),
        Some((json!(true), json!(format!("main.sales.was_{gone}"))))
    );
    // A walk that follows no edge of the dropped node still answers for it, with its name.
    let body = w
        .ok(w.boss, &format!("graph?node={}&direction=down", key(gone)))
        .await?;
    assert_eq!(nodes(&body), keys(&[gone]));
    assert_eq!(body["nodes"][0]["name"], format!("main.sales.was_{gone}"));
    // An edge further on recorded a later name: it is the one told, also when no walk reads that edge.
    let c = w.table("c", true).await?;
    w.edge(gone, c, true).await?;
    w.run(
        "UPDATE lineage_edges SET source_name = 'main.sales.renamed', last_seen_at = now() + interval '1 hour' \
         WHERE org_id = $1 AND workspace_id = $2 AND source_id = $3",
        gone,
    )
    .await?;
    let near = format!("graph?node={}&direction=down&depth=1", key(a));
    let body = w.ok(w.boss, &near).await?;
    assert_eq!(nodes(&body), keys(&[a, gone]));
    let dropped = body["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| node["id"] == key(gone).as_str());
    assert_eq!(
        dropped.map(|node| node["name"].clone()),
        Some(json!("main.sales.renamed"))
    );
    // An id that lineage never named is unknown to an admin too.
    assert_eq!(
        w.get(w.boss, &format!("graph?node={}", key(Uuid::new_v4())))
            .await?
            .0,
        404
    );
    Ok(())
}

#[tokio::test]
async fn a_views_definition_edge_takes_read_and_impact_follows_it_anyway() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let view = w.object("view", "v").await?;
    // `USE` shows the view and not its definition.
    w.grant("USE", "view", view).await?;
    // The row in `views` is what makes the `lineage_views` row the edge points at.
    w.run(
        "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
         SELECT $1, $2, $3, '{\"spark\": \"SELECT 1\"}', created_by FROM objects \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        view,
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind, \
             source_id, source_catalog, source_schema, source_object) \
         VALUES ($1, $2, $3, 1, 'table:' || $4::uuid, 'table', $4::uuid, 'main', 'sales', 'a')",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(view)
    .bind(a)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a]));
    let body = w
        .ok(w.reader, &format!("impact?node={}&change=drop", key(a)))
        .await?;
    assert_eq!(body["groups"][0]["kind"], "view");
    assert_eq!(body["groups"][0]["nodes"][0]["id"], key(view));

    w.grant("READ", "view", view).await?;
    let body = w.ok(w.reader, &format!("graph?node={}", key(view))).await?;
    assert_eq!(body["edges"], json!([edge(a, view)]));
    Ok(())
}

#[tokio::test]
async fn the_edge_of_a_copy_is_drawn_when_asked_for() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let copy = w.table("copy", true).await?;
    w.edge(a, copy, false).await?;

    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a]));
    let body = w
        .ok(w.reader, &format!("graph?node={}&copies=true", key(a)))
        .await?;
    assert_eq!(body["edges"], json!([edge(a, copy)]));
    // A change to the table reaches its copies too.
    let body = w
        .ok(w.reader, &format!("impact?node={}&change=rename", key(a)))
        .await?;
    assert_eq!(body["groups"][0]["nodes"][0]["id"], key(copy));
    Ok(())
}

#[tokio::test]
async fn the_lineage_of_another_workspace_or_organization_is_in_no_answer() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    for same_org in [true, false] {
        let org = if same_org { w.org } else { Uuid::new_v4() };
        let (ws, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = w.db.store.organization(org).await?;
        for sql in [
            "INSERT INTO organizations (id, name, name_key) SELECT $1, 'p', 'p' WHERE $2::uuid IS NOT NULL \
             ON CONFLICT (id) DO NOTHING",
            "INSERT INTO endpoint_labels (region, label) SELECT 'local', $2::text WHERE $1::uuid IS NOT NULL",
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'b', 'b', $2::text, 'local')",
        ] {
            sqlx::query(sql)
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // The same keys as here, joined over there.
        let mut tx = w.db.store.workspace(org, ws).await?;
        for (source, target) in [(a, other), (other, a)] {
            sqlx::query(
                "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, \
                     source_id, source_name, target_kind, target_id, target_name, first_seen_at, last_seen_at, \
                     event_count, last_event_id, last_principal_id) \
                 VALUES ($1, $2, 'table:' || $3::uuid, 'table:' || $4::uuid, 'ingest', 'table', $3, 'x.y.z', \
                     'table', $4, 'x.y.z', now(), now(), 1, gen_random_uuid(), 'p')",
            )
            .bind(org)
            .bind(ws)
            .bind(source)
            .bind(target)
            .execute(&mut *tx)
            .await?;
        }
        // And a view over there that reads this table, with its analysis done, and one without.
        let [person, catalog, schema, done, due] = std::array::from_fn(|_| Uuid::new_v4());
        for sql in [
            format!(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 SELECT $1, '{person}', 'person', 'p', '{person}', '{person}@example.com', '{person}@example.com' \
                 WHERE $2::uuid IS NOT NULL"
            ),
            format!(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
                 VALUES ($1, $2, '{catalog}', 'main', 'main', 'managed', 'workspace', '{person}', '{person}')"
            ),
            format!(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, '{schema}', '{catalog}', 'sales', 'sales', '{person}', '{person}')"
            ),
            format!(
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                      created_by) \
                 SELECT $1, $2, id, '{schema}', 'view', 'relation', id::text, id::text, '{person}', '{person}' \
                 FROM unnest('{{{done},{due}}}'::uuid[]) AS id"
            ),
            format!(
                "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
                 SELECT $1, $2, id, '{{\"spark\": \"SELECT 1\"}}', '{person}' \
                 FROM unnest('{{{done},{due}}}'::uuid[]) AS id"
            ),
            format!(
                "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, \
                     source_kind, source_id, source_catalog, source_schema, source_object) \
                 VALUES ($1, $2, '{done}', 1, 'table:{a}', 'table', '{a}', 'main', 'sales', 'a')"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;

        for who in [w.boss, w.reader] {
            let body = w.ok(who, &format!("graph?node={}", key(a))).await?;
            assert_eq!(nodes(&body), keys(&[a]), "same organization: {same_org}");
            assert_eq!(body["edges"], json!([]));
            assert_eq!(body["through_hidden"], json!([]));
            let body = w.ok(who, &format!("used-by?node={}", key(a))).await?;
            assert_eq!(body["items"], json!([]), "same organization: {same_org}");
            assert_eq!(body["coverage"]["incomplete_total"], 0);
            assert_eq!(
                w.get(who, &format!("graph?node={}", key(other))).await?.0,
                404
            );
            // The other workspace's id answers as one that does not exist.
            for what in [
                format!("graph?node={}", key(a)),
                format!("impact?node={}&change=drop", key(a)),
            ] {
                let theirs = w.get_in(ws, who, &what).await?;
                assert_eq!(theirs.0, 404, "{what}");
                assert_eq!(
                    told(theirs),
                    told(w.get_in(Uuid::new_v4(), who, &what).await?),
                    "{what}"
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_full_answer_counts_only_what_the_reader_may_see() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    // Ids without an object: dropped, so the admin's to see and nobody else's.
    w.run(
        "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, source_id, \
             source_name, target_kind, target_id, target_name, first_seen_at, last_seen_at, event_count, \
             last_event_id, last_principal_id) \
         SELECT $1, $2, 'table:' || $3::uuid, 'table:' || t.id, 'ingest', 'table', $3, 'main.sales.a', 'table', t.id, \
             'main.sales.gone', now(), now(), 1, gen_random_uuid(), 'p' \
         FROM (SELECT gen_random_uuid() AS id FROM generate_series(1, 1100)) AS t",
        a,
    )
    .await?;

    let body = w.ok(w.boss, &format!("graph?node={}", key(a))).await?;
    assert_eq!(
        (nodes(&body).len(), &body["truncated"]),
        (1_000, &json!(true))
    );
    let body = w.ok(w.reader, &format!("graph?node={}", key(a))).await?;
    assert_eq!(nodes(&body), keys(&[a]));
    assert_eq!(body["truncated"], false);
    Ok(())
}

/// The names of an answer's uses, in its order.
fn users(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect()
}

#[tokio::test]
async fn used_by_names_the_views_the_reader_may_see_and_counts_no_other() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    let (shown, hidden, gone) = (
        w.view("shown").await?,
        w.view("hidden").await?,
        w.view("gone").await?,
    );
    for view in [shown, hidden, gone] {
        w.reads(view, "table", a, &key(a)).await?;
    }
    for view in [shown, gone] {
        w.grant("READ", "view", view).await?;
    }
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        gone,
    )
    .await?;

    let what = format!("used-by?node={}", key(a));
    let body = w.ok(w.reader, &what).await?;
    assert_eq!(users(&body), ["main.sales.shown"], "{body}");
    let item = &body["items"][0];
    assert_eq!(
        (&item["kind"], &item["id"], &item["access"]),
        (&json!("view"), &json!(shown), &json!("read"))
    );
    assert!(item["analysed_at"].is_string(), "{item}");
    assert!(!body.to_string().contains(&hidden.to_string()));
    assert_eq!(body["coverage"]["incomplete_total"], 0);
    assert!(
        body["coverage"]["not_recorded"]
            .as_array()
            .is_some_and(|kinds| kinds.contains(&json!("jobs")))
    );

    let body = w.ok(w.boss, &what).await?;
    assert_eq!(users(&body), ["main.sales.hidden", "main.sales.shown"]);
    Ok(())
}

#[tokio::test]
async fn used_by_tells_a_hidden_node_from_a_missing_one_to_nobody() -> TestResult {
    let w = world().await?;
    let hidden = w.table("secret", false).await?;
    let view = w.view("v").await?;
    w.reads(view, "table", hidden, &key(hidden)).await?;
    w.grant("READ", "view", view).await?;
    let ask = async |id| w.get(w.reader, &format!("used-by?node={}", key(id))).await;
    let (hidden, missing) = (told(ask(hidden).await?), told(ask(Uuid::new_v4()).await?));
    assert_eq!(hidden.0, 404);
    assert_eq!(hidden, missing);
    Ok(())
}

#[tokio::test]
async fn used_by_refuses_another_spelling_of_a_key_instead_of_finding_no_use() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    w.reads(w.view("v").await?, "table", a, &key(a)).await?;
    let body = w.ok(w.boss, &format!("used-by?node={}", key(a))).await?;
    assert_eq!(users(&body), ["main.sales.v"]);
    assert_eq!(body["notice"], "There may be uses you cannot see.");

    let missing = told(
        w.get(w.boss, &format!("used-by?node={}", key(Uuid::new_v4())))
            .await?,
    );
    for spelled in [
        format!("table:{}", a.simple()),
        format!("table:{}", a.to_string().to_uppercase()),
        format!("table:{a}:x"),
    ] {
        let answer = told(w.get(w.boss, &format!("used-by?node={spelled}")).await?);
        assert_eq!(answer, missing, "{spelled}");
    }
    Ok(())
}

#[tokio::test]
async fn used_by_answers_admins_for_a_dropped_node_that_lineage_names() -> TestResult {
    let w = world().await?;
    let gone = w.table("gone", true).await?;
    w.reads(w.view("v").await?, "table", gone, &key(gone))
        .await?;
    w.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        gone,
    )
    .await?;

    let what = format!("used-by?node={}", key(gone));
    assert_eq!(users(&w.ok(w.boss, &what).await?), ["main.sales.v"]);
    assert_eq!(w.get(w.reader, &what).await?.0, 404);
    // An id that lineage never named is unknown to an admin too.
    let unknown = format!("used-by?node={}", key(Uuid::new_v4()));
    assert_eq!(w.get(w.boss, &unknown).await?.0, 404);
    Ok(())
}

#[tokio::test]
async fn used_by_goes_on_where_the_page_before_ended() -> TestResult {
    let w = world().await?;
    let a = w.table("a", true).await?;
    for name in ["v3", "v1", "v2"] {
        w.reads(w.view(name).await?, "table", a, &key(a)).await?;
    }
    let what = format!("used-by?node={}&page_size=2", key(a));
    let first = w.ok(w.boss, &what).await?;
    assert_eq!(users(&first), ["main.sales.v1", "main.sales.v2"]);
    let token = first["next_page_token"].as_str().ok_or("no next page")?;
    let last = w.ok(w.boss, &format!("{what}&page_token={token}")).await?;
    assert_eq!(users(&last), ["main.sales.v3"]);
    assert!(last["next_page_token"].is_null(), "{last}");

    // A token belongs to the node it was given for.
    let b = w.table("b", true).await?;
    let other = format!("used-by?node={}&page_size=2&page_token={token}", key(b));
    assert_eq!(w.get(w.boss, &other).await?.0, 400);
    Ok(())
}

#[tokio::test]
async fn used_by_says_which_definitions_it_does_not_know_to_those_who_may_read_them() -> TestResult
{
    let w = world().await?;
    let a = w.table("a", true).await?;
    let (read, used) = (w.view("read").await?, w.view("used").await?);
    w.grant("READ", "view", read).await?;
    // `USE` shows the view and not its definition.
    w.grant("USE", "view", used).await?;

    let what = format!("used-by?node={}", key(a));
    let body = w.ok(w.reader, &what).await?;
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["coverage"]["incomplete_total"], 1);
    assert_eq!(
        body["coverage"]["incomplete"],
        json!([{"kind": "view", "id": read, "name": "main.sales.read"}])
    );
    let body = w.ok(w.boss, &what).await?;
    assert_eq!(body["coverage"]["incomplete_total"], 2);
    Ok(())
}

#[tokio::test]
async fn a_view_of_a_path_uses_the_whole_volume() -> TestResult {
    let w = world().await?;
    let volume = w.object("volume", "files").await?;
    w.reads(
        w.view("v").await?,
        "volume",
        volume,
        &format!("volume:{volume}/in"),
    )
    .await?;
    let body = w
        .ok(w.boss, &format!("used-by?node=volume:{volume}"))
        .await?;
    assert_eq!(users(&body), ["main.sales.v"]);
    Ok(())
}

#[tokio::test]
async fn a_request_that_says_too_little_or_too_much_is_refused() -> TestResult {
    let w = world().await?;
    let node = key(w.table("a", true).await?);
    for what in [
        "graph".to_owned(),
        format!("graph?node={node}&depth=0"),
        format!("graph?node={node}&depth=11"),
        format!("graph?node={node}&direction=sideways"),
        format!("graph?node={node}&extra=1"),
        format!("impact?node={node}"),
        format!("impact?node={node}&change=drop_column"),
        format!("impact?node={node}&change=drop&column=x"),
        "used-by".to_owned(),
        format!("used-by?node={node}&page_size=0"),
        format!("used-by?node={node}&page_token=x"),
        format!("used-by?node={node}&extra=1"),
    ] {
        assert_eq!(w.get(w.reader, &what).await?.0, 400, "{what}");
    }
    Ok(())
}

/// The stated target: a graph at depth 3 answers within 300 ms at p99 with 100,000 stored edges. The walk has
/// 911 nodes (a tree of 10, then 9, then 9 children), one in five of them hidden from the reader; the other
/// edges are chains elsewhere in the workspace. Run by hand, on a quiet machine.
#[tokio::test]
#[ignore = "scale: 100,000 edges, run by hand"]
async fn a_graph_at_depth_three_meets_its_target_with_100_000_edges() -> TestResult {
    const EDGES: usize = 100_000;
    const TREE: usize = 1 + 10 + 90 + 810;
    let w = world().await?;
    let ids: Vec<Uuid> = (0..TREE).map(|_| Uuid::new_v4()).collect();
    let (mut sources, mut targets) = (Vec::new(), Vec::new());
    let mut next = 1;
    for (parent, &id) in ids.iter().enumerate().take(1 + 10 + 90) {
        for _ in 0..if parent == 0 { 10 } else { 9 } {
            sources.push(id);
            targets.push(ids[next]);
            next += 1;
        }
    }
    assert_eq!(next, TREE);
    let mut chain = Uuid::new_v4();
    while sources.len() < EDGES {
        let after = Uuid::new_v4();
        sources.push(chain);
        targets.push(after);
        chain = if sources.len() % 10 == 0 {
            Uuid::new_v4()
        } else {
            after
        };
    }
    let readable: Vec<Uuid> = ids
        .iter()
        .enumerate()
        .filter(|(n, _)| n % 5 != 1)
        .map(|(_, id)| *id)
        .collect();

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         SELECT $1, $2, id, $4, 'table', 'relation', 't' || n, 't' || n, $5, $5 \
         FROM unnest($3::uuid[]) WITH ORDINALITY AS t(id, n)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(&ids)
    .bind(w.schema)
    .bind(w.boss)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                             granted_by) \
         SELECT $1, $2, gen_random_uuid(), 'table', id::text, 'READ', '', $4, $4 \
         FROM unnest($3::uuid[]) AS t(id)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(&readable)
    .bind(w.reader)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, source_id, \
             source_name, target_kind, target_id, target_name, first_seen_at, last_seen_at, event_count, \
             last_event_id, last_principal_id, has_original) \
         SELECT $1, $2, 'table:' || s, 'table:' || t, 'ingest', 'table', s, 'main.sales.x', 'table', t, \
             'main.sales.y', now(), now(), 1, gen_random_uuid(), 'p', true \
         FROM unnest($3::uuid[], $4::uuid[]) AS e(s, t)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(&sources)
    .bind(&targets)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // A bulk load leaves the planner with no statistics until autovacuum runs, and without them
    // the edge lookups take hundreds of times longer. A running server has them.
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("ANALYZE").execute(&mut admin).await?;

    let what = format!("graph?node={}&direction=down&depth=3", key(ids[0]));
    let body = w.ok(w.reader, &what).await?;
    assert_eq!(body["truncated"], json!(false));
    assert!(nodes(&body).len() > 500, "{}", nodes(&body).len());
    let mut took = Vec::new();
    for _ in 0..200 {
        let start = std::time::Instant::now();
        w.ok(w.reader, &what).await?;
        took.push(start.elapsed());
    }
    took.sort();
    let (p50, p99) = (took[took.len() / 2], took[took.len() * 99 / 100]);
    println!("nodes {}, p50 {p50:?}, p99 {p99:?}", nodes(&body).len());
    assert!(p99 < std::time::Duration::from_millis(300), "p99 {p99:?}");
    Ok(())
}
