// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries, dashboards and alerts as objects of a project: the problems a file's check names, the rights a
//! change needs, and on a real Postgres that a live object reads in the form the check gives.

use std::error::Error;

use krishiv_platform_api::project_kind::{KindAction, ManagedFields, ProjectKind};
use krishiv_platform_dashboards::alert::Alert;
use krishiv_platform_dashboards::alert_store::{self, Saved};
use krishiv_platform_dashboards::document::Dashboard;
use krishiv_platform_dashboards::kinds::{AlertKind, DocumentKind};
use krishiv_platform_dashboards::saved_query::SavedQuery;
use krishiv_platform_dashboards::store;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const QUERIES: DocumentKind<SavedQuery> = DocumentKind::new();
const DASHBOARDS: DocumentKind<Dashboard> = DocumentKind::new();

fn orders() -> Value {
    json!({"version": 1, "title": "Orders", "sql": "SELECT 1 AS n"})
}

fn sales() -> Value {
    json!({
        "version": 1,
        "title": "Sales",
        "panels": [{
            "id": "orders", "title": "Orders", "grid": {"x": 0, "y": 0, "w": 6, "h": 4},
            "source": {"type": "saved_query", "name": "orders"},
            "viz": {"type": "line", "x": "day", "y": ["n"]}
        }]
    })
}

fn late() -> Value {
    json!({
        "version": 1,
        "title": "Late orders",
        "saved_query": "orders",
        "condition": {
            "type": "threshold", "column": "n", "reduce": "first", "operator": "gt", "threshold": 100.0
        },
        "every_minutes": 5
    })
}

fn with(mut document: Value, field: &str, value: Value) -> Value {
    document[field] = value;
    document
}

/// The fields the check names, with their problems.
fn problems(kind: &dyn ProjectKind, name: &str, spec: &Value) -> Vec<(String, String)> {
    kind.check(name, spec)
        .err()
        .unwrap_or_default()
        .into_iter()
        .map(|problem| (problem.field, problem.problem))
        .collect()
}

fn fields(kind: &dyn ProjectKind, name: &str, spec: &Value) -> Vec<String> {
    problems(kind, name, spec)
        .into_iter()
        .map(|(field, _)| field)
        .collect()
}

fn checked(
    kind: &dyn ProjectKind,
    name: &str,
    spec: &Value,
) -> Result<ManagedFields, Box<dyn Error>> {
    kind.check(name, spec)
        .map_err(|problems| format!("{name}: {problems:?}").into())
}

#[test]
fn the_kinds_have_the_words_of_the_addresses() {
    assert_eq!(QUERIES.kind(), "saved_query");
    assert_eq!(DASHBOARDS.kind(), "dashboard");
    assert_eq!(AlertKind.kind(), "alert");
}

#[test]
fn a_default_left_out_and_the_same_default_written_are_one_form() -> TestResult {
    for (kind, name, spec) in [
        (&QUERIES as &dyn ProjectKind, "orders", orders()),
        (&DASHBOARDS, "sales", sales()),
        (&AlertKind, "late", late()),
    ] {
        let managed = checked(kind, name, &spec)?;
        let written = serde_json::to_value(&managed)?;
        assert_eq!(checked(kind, name, &written)?, managed, "{name}");
    }
    Ok(())
}

#[test]
fn every_field_that_does_not_read_is_named_at_once() {
    let mut spec = orders();
    spec["version"] = json!("one");
    spec["colour"] = json!("red");
    spec["sql"] = json!(["SELECT 1"]);
    let mut found = fields(&QUERIES, "Orders!", &spec);
    found.sort();
    assert_eq!(found, ["colour", "name", "sql", "version"]);
}

#[test]
fn a_missing_field_is_named_and_one_that_does_not_read_is_not_missing_too() {
    let no_sql = json!({"version": 1, "title": "Orders"});
    assert_eq!(
        problems(&QUERIES, "orders", &no_sql),
        [("sql".to_owned(), "is missing".to_owned())]
    );
    let bad_sql = with(orders(), "sql", json!(7));
    assert_eq!(fields(&QUERIES, "orders", &bad_sql), ["sql"]);
}

#[test]
fn two_fields_with_the_same_mistake_are_both_named() {
    let mut spec = orders();
    spec["title"] = json!(7);
    spec["sql"] = json!(7);
    let mut found = fields(&QUERIES, "orders", &spec);
    found.sort();
    assert_eq!(found, ["sql", "title"]);
}

#[test]
fn a_spec_that_is_no_mapping_is_one_problem() {
    for spec in [json!(null), json!("SELECT 1"), json!([orders()])] {
        assert_eq!(fields(&QUERIES, "orders", &spec), ["document"], "{spec}");
    }
}

#[test]
fn a_problem_never_quotes_the_value() {
    let secret = "hunter2";
    for (kind, spec) in [
        (
            &QUERIES as &dyn ProjectKind,
            with(orders(), "version", json!(secret)),
        ),
        (&DASHBOARDS, with(sales(), "panels", json!(secret))),
        (
            &DASHBOARDS,
            with(sales(), "variables", json!([{"type": secret}])),
        ),
        (
            &AlertKind,
            with(late(), "condition", json!({"type": secret})),
        ),
        (&AlertKind, with(late(), "every_minutes", json!(secret))),
    ] {
        let found = problems(kind, "orders", &spec);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!found[0].1.contains(secret), "{found:?}");
    }
}

#[test]
fn a_rule_the_document_breaks_is_on_its_field() {
    let mut apart = sales();
    apart["panels"][0]["grid"]["w"] = json!(99);
    for (kind, spec, field) in [
        (
            &QUERIES as &dyn ProjectKind,
            with(orders(), "version", json!(9)),
            "version",
        ),
        (&QUERIES, with(orders(), "title", json!("")), "title"),
        (&QUERIES, with(orders(), "sql", json!("")), "sql"),
        (&DASHBOARDS, with(sales(), "title", json!("")), "title"),
        (&DASHBOARDS, apart, "panels"),
        (&AlertKind, with(late(), "title", json!("")), "title"),
    ] {
        assert_eq!(fields(kind, "orders", &spec), [field], "{spec}");
    }
}

#[test]
fn who_an_alert_runs_as_and_whether_it_is_on_are_not_the_projects() {
    for field in ["run_as", "enabled"] {
        assert_eq!(
            problems(&AlertKind, "late", &with(late(), field, json!(true))),
            [(
                field.to_owned(),
                "is not a field of this kind of object".to_owned()
            )]
        );
    }
}

#[test]
fn a_change_needs_the_verb_of_the_route_that_makes_it() {
    for kind in [&QUERIES as &dyn ProjectKind, &DASHBOARDS, &AlertKind] {
        for (action, verb) in [
            (KindAction::Create, "create"),
            (KindAction::Update, "write"),
            (KindAction::Delete, "manage"),
        ] {
            let rights = kind.rights("ws_1", action, "orders");
            assert_eq!(rights.len(), 1);
            assert_eq!(rights[0].verb, verb);
            assert_eq!(rights[0].resource_kind, kind.kind());
            assert_eq!(rights[0].params, [("ws".to_owned(), "ws_1".to_owned())]);
        }
    }
}

/// Two workspaces of one organization and a person; the first workspace has one object of each kind.
struct Live {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    ids: [Uuid; 3],
}

impl Live {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, other_ws, ana) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        for id in [ws, other_ws] {
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
                 VALUES ($1, $2, $3, $3, $3, 'local', 'active')",
            )
            .bind(org)
            .bind(id)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'ana', 'ana', 'ana@example.com', 'ana@example.com')",
        )
        .bind(org)
        .bind(ana)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let at = (org, ws);
        let query: SavedQuery = serde_json::from_value(orders())?;
        let board: Dashboard = serde_json::from_value(sales())?;
        let alert: Alert = serde_json::from_value(late())?;
        let mut tx = db.store.workspace(org, ws).await?;
        let query = store::create(&mut tx, at, "orders", &query, ana, None).await?;
        let board = store::create(&mut tx, at, "sales", &board, ana, None).await?;
        let saved = Saved {
            document: &alert,
            query_version: 1,
            note: None,
        };
        let alert = alert_store::create(&mut tx, at, "late", saved, ana).await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            other_ws,
            ids: [query.id, board.id, alert],
        })
    }
}

#[tokio::test]
async fn a_live_object_reads_as_its_file_is_checked() -> TestResult {
    let live = Live::new().await?;
    let mut tx = live.db.store.workspace(live.org, live.ws).await?;
    for (kind, name, spec, id) in [
        (
            &QUERIES as &dyn ProjectKind,
            "orders",
            orders(),
            live.ids[0],
        ),
        (&DASHBOARDS, "sales", sales(), live.ids[1]),
        (&AlertKind, "late", late(), live.ids[2]),
    ] {
        assert_eq!(kind.named(&mut tx, name).await?, Some(id), "{name}");
        assert_eq!(kind.named(&mut tx, "absent").await?, None);
        let object = kind.read(&mut tx, id).await?.ok_or("no live object")?;
        assert_eq!(object.fields, checked(kind, name, &spec)?, "{name}");
        assert!(kind.read(&mut tx, Uuid::new_v4()).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn another_workspaces_objects_are_absent() -> TestResult {
    let live = Live::new().await?;
    let mut tx = live.db.store.workspace(live.org, live.other_ws).await?;
    for (kind, name, id) in [
        (&QUERIES as &dyn ProjectKind, "orders", live.ids[0]),
        (&DASHBOARDS, "sales", live.ids[1]),
        (&AlertKind, "late", live.ids[2]),
    ] {
        assert_eq!(kind.named(&mut tx, name).await?, None, "{name}");
        assert!(kind.read(&mut tx, id).await?.is_none(), "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn the_version_moves_with_the_document_and_a_deleted_object_is_gone() -> TestResult {
    let live = Live::new().await?;
    let mut tx = live.db.store.workspace(live.org, live.ws).await?;
    let id = live.ids[0];
    let first = QUERIES.read(&mut tx, id).await?.ok_or("no live object")?;
    for (title, moves) in [("Orders", false), ("All orders", true)] {
        sqlx::query("UPDATE saved_queries SET document = jsonb_set(document, '{title}', to_jsonb($2::text)), version = version + 1 WHERE id = $1")
            .bind(id)
            .bind(title)
            .execute(&mut *tx)
            .await?;
        let now = QUERIES.read(&mut tx, id).await?.ok_or("no live object")?;
        assert_eq!(now.version != first.version, moves, "{title}");
    }
    sqlx::query("UPDATE saved_queries SET deleted_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    assert!(QUERIES.read(&mut tx, id).await?.is_none());
    assert_eq!(QUERIES.named(&mut tx, "orders").await?, None);
    Ok(())
}

#[tokio::test]
async fn a_project_can_own_each_kind() -> TestResult {
    let live = Live::new().await?;
    let mut tx = live.db.store.workspace(live.org, live.ws).await?;
    let allowed: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'managed_objects_object_kind_check'",
    )
    .fetch_one(&mut *tx)
    .await?;
    for kind in ["job", "saved_query", "dashboard", "alert"] {
        assert!(allowed.contains(&format!("'{kind}'")), "{allowed}");
    }
    Ok(())
}
