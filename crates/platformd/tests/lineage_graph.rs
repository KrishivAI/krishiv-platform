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
    w.run(
        &format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, $3, 'main', 'main', 'managed', 'workspace', '{boss}', '{boss}')"
        ),
        catalog,
    )
    .await?;
    w.run(
        &format!(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, '{catalog}', 'sales', 'sales', '{boss}', '{boss}')"
        ),
        schema,
    )
    .await?;
    w.grant("USE", "catalog", catalog).await?;
    w.grant("USE", "schema", schema).await?;
    Ok(w)
}

impl World {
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

    /// `verb` for `reader` on the securable `id` of type `on`.
    async fn grant(&self, verb: &str, on: &str, id: Uuid) -> TestResult {
        self.run(
            &format!(
                "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                     granted_by) \
                 VALUES ($1, $2, gen_random_uuid(), '{on}', $3::uuid::text, '{verb}', '', '{0}', '{0}')",
                self.reader
            ),
            id,
        )
        .await
    }

    /// A live object of `boss` in `sales`.
    async fn object(&self, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let ns = if kind == "volume" {
            "volume"
        } else {
            "relation"
        };
        self.run(
            &format!(
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                      created_by) \
                 VALUES ($1, $2, $3, '{0}', '{kind}', '{ns}', '{name}', '{name}', '{1}', '{1}')",
                self.schema, self.boss
            ),
            id,
        )
        .await?;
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
        self.run(
            &format!(
                "INSERT INTO lineage_edges (org_id, workspace_id, source_node, target_node, kind, source_kind, \
                     source_id, source_name, target_kind, target_id, target_name, first_seen_at, last_seen_at, \
                     event_count, last_event_id, last_principal_id, has_original) \
                 VALUES ($1, $2, 'table:{from}', 'table:' || $3::uuid, 'ingest', 'table', '{from}', \
                     'main.sales.was_{from}', 'table', $3, 'main.sales.was_' || $3::uuid, now(), now(), 1, \
                     gen_random_uuid(), 'p', {original})"
            ),
            to,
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
        let ws = WorkspaceId::from_uuid(self.ws);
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
    assert_eq!(
        (hidden.0, &hidden.1["code"]),
        (unknown.0, &unknown.1["code"])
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
    assert_eq!(
        w.get(w.reader, &format!("graph?node={}", key(gone)))
            .await?
            .0,
        404
    );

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
    w.run(
        &format!(
            "INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind, \
                 source_id, source_catalog, source_schema, source_object) \
             VALUES ($1, $2, $3, 1, 'table:{a}', 'table', '{a}', 'main', 'sales', 'a')"
        ),
        view,
    )
    .await?;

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
    ] {
        assert_eq!(w.get(w.reader, &what).await?.0, 400, "{what}");
    }
    Ok(())
}
