// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a view reads, from the plan to the stored edges (LI-1e; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): names are
//! resolved when the edges are stored, a view is complete only when all it reads is known, and an answer for a view
//! that changed meanwhile is thrown away.

use std::error::Error;

use krishiv_platform_records::lineage::{LineageSource, coverage};
use krishiv_platform_records::view_lineage::{
    ClaimedView, DueView, Gap, Stored, ViewReads, claim, due, incomplete_views, register,
    running_computes, store_failure, store_no_compute, store_reads,
};
use krishiv_platform_testkit::TestDb;
use serde_json::json;
use sqlx::{AssertSqlSafe, Executor};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
}

const fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

const CATALOG: Uuid = id(0xc1);
const SCHEMA: Uuid = id(0x51);
const OTHER_SCHEMA: Uuid = id(0x52);
const TABLE: Uuid = id(0x71);
const OTHER_TABLE: Uuid = id(0x72);
/// Reads `main.sales.orders`.
const VIEW: Uuid = id(0xe1);
/// Reads the view `main.sales.v1`.
const READER: Uuid = id(0xe2);
/// Reads `main.other.items`.
const APART: Uuid = id(0xe3);

impl World {
    /// `main.sales` with the table `orders`, the view `v1` on it and the view `v2` on that; `main.other` with the table
    /// `items` and the view `v3` on it. Every view's lineage is known.
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Self {
            db: TestDb::new().await?,
            org: Uuid::new_v4(),
            ws: Uuid::new_v4(),
        };
        let mut tx = w.db.store.organization(w.org).await?;
        (&mut *tx)
            .execute(w.sql(
                "INSERT INTO organizations (id, name, name_key) VALUES ({org}, 'o', 'o'); \
                 INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w'); \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ({org}, {ws}, 'w', 'w', 'w', 'local')",
            ))
            .await?;
        tx.commit().await?;
        w.write(&format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ({{org}}, {{ws}}, '{CATALOG}', 'main', 'main', 'managed', {{ws}}, {{ws}}); \
             INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             SELECT {{org}}, {{ws}}, s.id, '{CATALOG}', s.name, s.name, {{ws}}, {{ws}} \
             FROM (VALUES ('{SCHEMA}'::uuid, 'sales'), ('{OTHER_SCHEMA}', 'other')) AS s (id, name)"
        ))
        .await?;
        w.table(TABLE, SCHEMA, "orders").await?;
        w.table(OTHER_TABLE, OTHER_SCHEMA, "items").await?;
        w.view(VIEW, SCHEMA, "v1").await?;
        w.view(READER, SCHEMA, "v2").await?;
        w.view(APART, OTHER_SCHEMA, "v3").await?;
        w.known().await?;
        Ok(w)
    }

    fn sql(&self, template: &str) -> AssertSqlSafe<String> {
        AssertSqlSafe(
            template
                .replace("{org}", &format!("'{}'", self.org))
                .replace("{ws}", &format!("'{}'", self.ws)),
        )
    }

    /// Runs the statements in one transaction of the app role.
    async fn write(&self, statements: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        (&mut *tx).execute(self.sql(statements)).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn object(&self, id: Uuid, schema: Uuid, kind: &str, name: &str) -> TestResult {
        self.write(&format!(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', '{schema}', '{kind}', 'relation', '{name}', '{name}', {{ws}}, {{ws}})"
        ))
        .await
    }

    async fn table(&self, id: Uuid, schema: Uuid, name: &str) -> TestResult {
        self.object(id, schema, "table", name).await?;
        self.write(&format!(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', 'iceberg', 's3://x/{id}', true, {{ws}})"
        ))
        .await
    }

    async fn view(&self, id: Uuid, schema: Uuid, name: &str) -> TestResult {
        self.object(id, schema, "view", name).await?;
        self.write(&format!(
            "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             VALUES ({{org}}, {{ws}}, '{id}', '{{\"spark\": \"SELECT 1\"}}', {{ws}})"
        ))
        .await
    }

    /// Writes the edges and state of an analysis that covered every view.
    async fn known(&self) -> TestResult {
        self.write(&format!(
            "DELETE FROM lineage_view_edges; \
             INSERT INTO lineage_view_edges (org_id, workspace_id, view_id, view_version, source_node, source_kind, \
                                             source_id, source_catalog, source_schema, source_object) \
             SELECT {{org}}, {{ws}}, e.view, 1, 'table:' || e.source, 'table', e.source, 'main', e.schema, e.name \
             FROM (VALUES ('{VIEW}'::uuid, '{TABLE}'::uuid, 'sales', 'orders'), ('{READER}', '{VIEW}', 'sales', 'v1'), \
                          ('{APART}', '{OTHER_TABLE}', 'other', 'items')) AS e (view, source, schema, name); \
             UPDATE lineage_views SET incomplete = false, reason = NULL, next_attempt_at = NULL, attempts = 3, \
                                      view_version = 1, analysed_at = now()"
        ))
        .await
    }

    /// The view as the loop takes it, though it need not be due.
    async fn claim(&self, view: Uuid) -> Result<ClaimedView, Box<dyn Error>> {
        self.write(&format!(
            "UPDATE lineage_views SET next_attempt_at = now() WHERE view_id = '{view}'"
        ))
        .await?;
        claim(&self.db.store, self.due_view(view))
            .await?
            .ok_or_else(|| "not claimed".into())
    }

    const fn due_view(&self, view_id: Uuid) -> DueView {
        DueView {
            org_id: self.org,
            workspace_id: self.ws,
            view_id,
        }
    }

    /// Changes the view, claims it and stores what `reads` names.
    async fn analyse(&self, view: Uuid, reads: &ViewReads) -> Result<Stored, Box<dyn Error>> {
        self.commit(view).await?;
        let claimed = self.claim(view).await?;
        Ok(store_reads(&self.db.store, &claimed, reads).await?)
    }

    async fn commit(&self, view: Uuid) -> TestResult {
        self.write(&format!(
            "UPDATE views SET dialects = jsonb_build_object('spark', 'SELECT ' || (version + 1)), \
                              version = version + 1 WHERE object_id = '{view}'"
        ))
        .await
    }

    /// `<reason or complete> <attempts> <seconds until the next attempt, rounded to minutes, or never>`.
    async fn state(&self, view: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT coalesce(reason, 'complete') || ' ' || attempts || ' ' || \
                    coalesce(round(extract(epoch FROM next_attempt_at - now()) / 60)::text, 'never') \
             FROM lineage_views WHERE view_id = $1",
        )
        .bind(view)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// The view's edges as `<node> <name it was resolved from>`, sorted.
    async fn edges(&self, view: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT source_node || coalesce(' ' || concat_ws('.', source_catalog, source_schema, source_object), '') \
             FROM lineage_view_edges WHERE view_id = $1 ORDER BY 1",
        )
        .bind(view)
        .fetch_all(&mut *tx)
        .await?)
    }

    async fn compute(&self, id: Uuid, state: &str) -> TestResult {
        let label = ["a", "b"][usize::from(state == "running")].repeat(26);
        self.write(&format!(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, spark_version, owner_principal, created_by, idle_timeout, desired_state) \
             VALUES ({{org}}, {{ws}}, '{id}', '{state}', '{state}', '{label}', 'shared', 'small', 'sql', 'local', \
                     '4.1', {{ws}}, {{ws}}, 1800, '{state}')"
        ))
        .await
    }
}

/// What the engine answers for a query over these objects.
fn reads(objects: &[(&str, &str)]) -> ViewReads {
    with(objects, &[])
}

#[expect(clippy::expect_used, reason = "tests")]
fn with(objects: &[(&str, &str)], warnings: &[&str]) -> ViewReads {
    let securables: Vec<_> = objects
        .iter()
        .map(|(kind, name)| {
            let parts: Vec<&str> = if *kind == "path" {
                vec![*name]
            } else {
                name.split('.').collect()
            };
            json!({"kind": kind, "name": parts})
        })
        .collect();
    let plan = json!({"schema_version": "krishiv.analyze.v1", "partial": false, "securables": securables,
                      "lineage": [], "filters": [], "warnings": warnings});
    ViewReads::from_plan(&plan.to_string()).expect("a plan")
}

const ORDERS: (&str, &str) = ("table", "Main.Sales.Orders");
const ITEMS: (&str, &str) = ("table", "main.other.items");
const V1: (&str, &str) = ("view", "main.sales.v1");

#[tokio::test]
async fn a_view_is_complete_when_all_it_reads_is_known() -> TestResult {
    let w = World::new().await?;
    let volume = id(0x91);
    w.write(&format!(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ({{org}}, {{ws}}, '{volume}', '{SCHEMA}', 'volume', 'volume', 'files', 'files', {{ws}}, {{ws}})"
    ))
    .await?;
    let all = reads(&[
        ORDERS,
        ITEMS,
        V1,
        ("path", "/Volumes/main/sales/files"),
        ("path", "s3://bucket/in"),
        ("function", "upper"),
    ]);
    assert_eq!(w.analyse(APART, &all).await?, Stored::Complete);
    assert_eq!(w.state(APART).await?, "complete 1 never");
    let edges = w.edges(APART).await?;
    assert_eq!(edges.len(), 5, "{edges:?}");
    assert!(edges[0].starts_with("path:"), "{edges:?}");
    assert_eq!(
        edges[1..],
        [
            format!("table:{TABLE} main.sales.orders"),
            format!("table:{OTHER_TABLE} main.other.items"),
            format!("table:{VIEW} main.sales.v1"),
            format!("volume:{volume} main.sales.files"),
        ]
    );
    // The next analysis replaces them.
    assert_eq!(w.analyse(APART, &reads(&[ITEMS])).await?, Stored::Complete);
    assert_eq!(
        w.edges(APART).await?,
        [format!("table:{OTHER_TABLE} main.other.items")]
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert!(incomplete_views(&mut tx, w.org, w.ws).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn what_is_not_known_is_stored_as_the_reason_beside_the_known_edges() -> TestResult {
    let w = World::new().await?;
    let known = [format!("table:{TABLE} main.sales.orders")];
    for (read, gap, reason) in [
        (
            reads(&[ORDERS, ("table", "main.sales.gone")]),
            Gap::Unresolved,
            "unresolved",
        ),
        (
            reads(&[ORDERS, ("table", V1.1)]),
            Gap::Unresolved,
            "unresolved",
        ),
        (
            reads(&[ORDERS, ("function", "main.sales.f")]),
            Gap::Function,
            "function",
        ),
        (
            with(&[ORDERS], &["VIEW_NOT_EXPANDED"]),
            Gap::Partial,
            "partial",
        ),
    ] {
        assert_eq!(w.analyse(APART, &read).await?, Stored::Incomplete(gap));
        assert_eq!(w.state(APART).await?, format!("{reason} 1 2"));
        if reason != "unresolved" {
            assert_eq!(w.edges(APART).await?, known, "{reason}");
        }
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        assert_eq!(incomplete_views(&mut tx, w.org, w.ws).await?, [APART]);
    }
    Ok(())
}

#[tokio::test]
async fn a_name_is_the_object_that_has_it_when_the_edges_are_stored() -> TestResult {
    let w = World::new().await?;
    // The table is dropped and made again: the same name, another object.
    w.write(&format!(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = '{TABLE}'"
    ))
    .await?;
    let claimed = w.claim(VIEW).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[ORDERS])).await?;
    assert_eq!(stored, Stored::Incomplete(Gap::Unresolved));
    w.table(id(0x73), SCHEMA, "orders").await?;
    let claimed = w.claim(VIEW).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[ORDERS])).await?;
    assert_eq!(stored, Stored::Complete);
    let node = |id: Uuid| [format!("table:{id} main.sales.orders")];
    assert_eq!(w.edges(VIEW).await?, node(id(0x73)));

    // Another table takes the name.
    w.table(id(0x74), SCHEMA, "next").await?;
    w.write(&format!(
        "UPDATE objects SET name = 'old', name_key = 'old' WHERE id = '{0}'; \
         UPDATE objects SET name = 'orders', name_key = 'orders' WHERE id = '{1}'",
        id(0x73),
        id(0x74)
    ))
    .await?;
    let claimed = w.claim(VIEW).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[ORDERS])).await?;
    assert_eq!(stored, Stored::Complete);
    assert_eq!(w.edges(VIEW).await?, node(id(0x74)));
    Ok(())
}

#[tokio::test]
async fn a_view_on_an_unknown_view_waits_for_it() -> TestResult {
    let w = World::new().await?;
    w.commit(VIEW).await?;
    let claimed = w.claim(READER).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[V1])).await?;
    assert_eq!(stored, Stored::Incomplete(Gap::SourceView));
    assert_eq!(w.state(READER).await?, "source_view 1 2");

    // The source becomes known: the reader is due at once.
    let claimed = w.claim(VIEW).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[ORDERS])).await?;
    assert_eq!(stored, Stored::Complete);
    assert!(w.state(READER).await?.ends_with(" 0"));
    let claimed = w.claim(READER).await?;
    let stored = store_reads(&w.db.store, &claimed, &reads(&[V1])).await?;
    assert_eq!(stored, Stored::Complete);
    Ok(())
}

#[tokio::test]
async fn an_answer_for_a_view_that_changed_meanwhile_is_thrown_away() -> TestResult {
    let w = World::new().await?;
    let before = w.edges(VIEW).await?;
    w.commit(VIEW).await?;
    let first = w.claim(VIEW).await?;
    w.commit(VIEW).await?;
    let stored = store_reads(&w.db.store, &first, &reads(&[ITEMS])).await?;
    assert_eq!(stored, Stored::Outdated);
    store_failure(&w.db.store, &first).await?;
    assert_eq!(w.state(VIEW).await?, "changed 0 0");

    // The same for a claim that another one followed, as after a lease that ran out.
    let late = w.claim(VIEW).await?;
    let next = w.claim(VIEW).await?;
    let stored = store_reads(&w.db.store, &late, &reads(&[ITEMS])).await?;
    assert_eq!(stored, Stored::Outdated);
    assert_eq!(w.edges(VIEW).await?, before);
    let stored = store_reads(&w.db.store, &next, &reads(&[ITEMS])).await?;
    assert_eq!(stored, Stored::Complete);
    Ok(())
}

#[tokio::test]
async fn a_failed_analysis_keeps_the_edges_and_is_tried_again_later() -> TestResult {
    let w = World::new().await?;
    let before = w.edges(VIEW).await?;
    w.commit(VIEW).await?;
    let claimed = w.claim(VIEW).await?;
    assert_eq!(w.state(VIEW).await?, "changed 1 5", "leased");
    assert!(claim(&w.db.store, w.due_view(VIEW)).await?.is_none());
    store_failure(&w.db.store, &claimed).await?;
    assert_eq!(w.state(VIEW).await?, "failed 1 2");
    store_failure(&w.db.store, &w.claim(VIEW).await?).await?;
    assert_eq!(w.state(VIEW).await?, "failed 2 4");
    assert_eq!(w.edges(VIEW).await?, before);
    Ok(())
}

#[tokio::test]
async fn a_view_without_a_compute_waits_and_the_attempt_is_not_counted() -> TestResult {
    let w = World::new().await?;
    let before = w.edges(VIEW).await?;
    w.commit(VIEW).await?;
    for _ in 0..2 {
        let claimed = w.claim(VIEW).await?;
        assert_eq!(w.state(VIEW).await?, "changed 1 5", "leased");
        store_no_compute(&w.db.store, &claimed).await?;
        assert_eq!(w.state(VIEW).await?, "changed 0 5");
    }
    assert_eq!(w.edges(VIEW).await?, before);

    // The view changed after the claim: the old claimant changes nothing.
    let claimed = w.claim(VIEW).await?;
    w.commit(VIEW).await?;
    let changed = w.state(VIEW).await?;
    store_no_compute(&w.db.store, &claimed).await?;
    assert_eq!(w.state(VIEW).await?, changed);
    Ok(())
}

#[tokio::test]
async fn only_a_live_view_with_a_query_for_the_engine_is_claimed() -> TestResult {
    let w = World::new().await?;
    w.write(&format!(
        "UPDATE views SET dialects = '{{\"trino\": \"SELECT 1\"}}', version = version + 1 WHERE object_id = '{VIEW}'"
    ))
    .await?;
    assert!(claim(&w.db.store, w.due_view(VIEW)).await?.is_none());
    assert_eq!(w.state(VIEW).await?, "dialect 1 never");

    w.commit(APART).await?;
    w.write(&format!(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = '{APART}'"
    ))
    .await?;
    w.write(&format!(
        "UPDATE lineage_views SET next_attempt_at = now() WHERE view_id = '{APART}'"
    ))
    .await?;
    assert!(claim(&w.db.store, w.due_view(APART)).await?.is_none());
    assert!(w.state(APART).await?.ends_with(" 1440"));

    // A view in the trash is not among the views to refuse for.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let incomplete = incomplete_views(&mut tx, w.org, w.ws).await?;
    assert!(incomplete.contains(&VIEW) && !incomplete.contains(&APART));
    Ok(())
}

#[tokio::test]
async fn views_are_due_only_where_a_compute_runs() -> TestResult {
    let w = World::new().await?;
    let store = &w.db.store;
    w.commit(APART).await?;
    w.compute(id(0xd1), "stopped").await?;
    assert!(due(store, 10).await?.is_empty());
    assert!(running_computes(store, w.org, w.ws).await?.is_empty());
    w.compute(id(0xd2), "running").await?;
    assert_eq!(due(store, 10).await?, [w.due_view(APART)]);
    assert!(due(store, 0).await?.is_empty());
    assert_eq!(running_computes(store, w.org, w.ws).await?, [id(0xd2)]);
    Ok(())
}

#[tokio::test]
async fn a_start_registers_the_source_and_a_later_one_keeps_its_time() -> TestResult {
    let w = World::new().await?;
    let mut since = Vec::new();
    for _ in 0..2 {
        register(&w.db.store).await?;
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let covered = coverage(&mut tx, w.org, w.ws).await?;
        since.extend(
            covered
                .recorded
                .iter()
                .filter(|c| c.source == LineageSource::View)
                .map(|c| c.since),
        );
    }
    assert_eq!(since.len(), 2);
    assert_eq!(since.first(), since.last());
    Ok(())
}
