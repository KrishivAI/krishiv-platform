// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries and dashboards on a real Postgres: create, read, save under `If-Match`, the kept versions, soft
//! delete, row security.

use std::error::Error;

use http::HeaderValue;
use krishiv_platform_dashboards::document::{
    DOCUMENT_VERSION, Dashboard, DocumentError, GridPos, Panel, PanelSource, Refresh, Variable,
    VariableKind, Viz,
};
use krishiv_platform_dashboards::saved_query::SavedQuery;
use krishiv_platform_dashboards::store::{self, Kind, StoreError};
use krishiv_platform_http::IfMatch;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
}

impl Ws {
    fn ids(&self) -> (Uuid, Uuid) {
        (self.org, self.ws)
    }
}

async fn workspace() -> Result<Ws, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    add_workspace(&db, org, ws, true).await?;
    Ok(Ws { db, org, ws })
}

async fn add_workspace(db: &TestDb, org: Uuid, ws: Uuid, new_org: bool) -> TestResult {
    let mut tx = db.store.organization(org).await?;
    if new_org {
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, $3, $3, $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn query(sql: &str) -> SavedQuery {
    SavedQuery {
        version: DOCUMENT_VERSION,
        title: "Orders".to_owned(),
        description: String::new(),
        sql: sql.to_owned(),
        compute: None,
        parameters: Vec::new(),
    }
}

fn if_match(tag: &'static str) -> Result<IfMatch, Box<dyn Error>> {
    IfMatch::parse(Some(&HeaderValue::from_static(tag))).map_err(|e| format!("{e:?}").into())
}

/// Sets when every kept version of `id` was first written to `seconds` from now. A time ahead keeps the author's
/// row replaceable however long the test takes; a time well behind closes it.
async fn start_versions(w: &Ws, id: Uuid, seconds: i32) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "UPDATE object_versions SET started_at = statement_timestamp() + make_interval(secs => $2) \
         WHERE object_id = $1 AND org_id = $3 AND workspace_id = $4",
    )
    .bind(id)
    .bind(f64::from(seconds))
    .bind(w.org)
    .bind(w.ws)
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn create_then_read_a_saved_query() -> TestResult {
    let w = workspace().await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(
        &mut tx,
        w.ids(),
        "orders",
        &query("SELECT 1"),
        person,
        Some("first"),
    )
    .await?;
    assert_eq!((made.name.as_str(), made.version), ("orders", 1));
    let read = store::get::<SavedQuery>(&mut tx, w.ids(), made.id).await?;
    assert_eq!(read, Some(made.clone()));
    // A dashboard is another table: the saved query's id is not one.
    assert_eq!(
        store::get::<Dashboard>(&mut tx, w.ids(), made.id).await?,
        None
    );
    let versions = store::versions(&mut tx, w.ids(), made.id, None, 10).await?;
    assert_eq!(versions.len(), 1);
    assert_eq!((versions[0].n, versions[0].author), (1, person));
    assert_eq!(versions[0].note.as_deref(), Some("first"));
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_invalid_document_or_name_writes_nothing() -> TestResult {
    let w = workspace().await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let bad = store::create(&mut tx, w.ids(), "orders", &query(" "), person, None).await;
    assert!(
        matches!(bad, Err(StoreError::Invalid(DocumentError::Sql))),
        "{bad:?}"
    );
    let bad = store::create(&mut tx, w.ids(), "Orders", &query("SELECT 1"), person, None).await;
    assert!(matches!(bad, Err(StoreError::Name(_))), "{bad:?}");
    let long = "x".repeat(501);
    let bad = store::create(
        &mut tx,
        w.ids(),
        "orders",
        &query("SELECT 1"),
        person,
        Some(&long),
    )
    .await;
    assert!(matches!(bad, Err(StoreError::Note)), "{bad:?}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM saved_queries")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(count, 0);
    // A valid one saves; an invalid save of it is refused and leaves version 1.
    let made = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    let bad = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &query(""),
        person,
        None,
    )
    .await;
    assert!(
        matches!(bad, Err(StoreError::Invalid(DocumentError::Sql))),
        "{bad:?}"
    );
    assert_eq!(
        store::get::<SavedQuery>(&mut tx, w.ids(), made.id).await?,
        Some(made)
    );
    Ok(())
}

#[tokio::test]
async fn a_live_name_is_unique_per_kind_and_free_after_delete() -> TestResult {
    let w = workspace().await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let first = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    tx.commit().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let again = store::create(&mut tx, w.ids(), "orders", &query("SELECT 2"), person, None).await;
    assert!(
        matches!(&again, Err(StoreError::NameTaken(n)) if n == "orders"),
        "{again:?}"
    );
    drop(tx);
    // The same name as a dashboard is another kind.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let board = dashboard("orders");
    store::create(&mut tx, w.ids(), "orders", &board, person, None).await?;
    assert!(
        store::delete(
            &mut tx,
            Kind::SavedQuery,
            w.ids(),
            first.id,
            &if_match("\"1\"")?
        )
        .await?
    );
    assert!(
        !store::delete(
            &mut tx,
            Kind::SavedQuery,
            w.ids(),
            first.id,
            &IfMatch::default()
        )
        .await?
    );
    assert_eq!(
        store::get::<SavedQuery>(&mut tx, w.ids(), first.id).await?,
        None
    );
    let save = store::save(
        &mut tx,
        w.ids(),
        first.id,
        &IfMatch::default(),
        &query("SELECT 3"),
        person,
        None,
    )
    .await?;
    assert_eq!(save, None);
    let second =
        store::create(&mut tx, w.ids(), "orders", &query("SELECT 2"), person, None).await?;
    assert_ne!(second.id, first.id);
    // The deleted object's versions stay.
    assert_eq!(
        store::versions(&mut tx, w.ids(), first.id, None, 10)
            .await?
            .len(),
        1
    );
    tx.commit().await?;
    Ok(())
}

fn dashboard(title: &str) -> Dashboard {
    Dashboard {
        version: DOCUMENT_VERSION,
        title: title.to_owned(),
        compute: None,
        time_range: None,
        refresh: Refresh::Off,
        variables: Vec::new(),
        panels: vec![Panel {
            id: "total".to_owned(),
            title: "Total".to_owned(),
            grid: GridPos {
                x: 0,
                y: 0,
                w: 4,
                h: 2,
            },
            source: PanelSource::SavedQuery {
                name: "orders".to_owned(),
            },
            viz: Viz::Number {
                value: "n".to_owned(),
            },
        }],
    }
}

#[tokio::test]
async fn a_stale_if_match_is_refused_and_writes_nothing() -> TestResult {
    let w = workspace().await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    let made = store::create(&mut tx, w.ids(), "sales", &dashboard("Sales"), person, None).await?;
    let saved = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &if_match("\"1\"")?,
        &dashboard("Sales 2"),
        person,
        None,
    )
    .await?
    .ok_or("not found")?;
    assert_eq!(saved.version, 2);
    let stale = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &if_match("\"1\"")?,
        &dashboard("Sales 3"),
        person,
        None,
    )
    .await;
    assert!(matches!(stale, Err(StoreError::Stale)), "{stale:?}");
    let stale = store::delete(
        &mut tx,
        Kind::Dashboard,
        w.ids(),
        made.id,
        &if_match("\"1\"")?,
    )
    .await;
    assert!(matches!(stale, Err(StoreError::Stale)), "{stale:?}");
    // A list of tags matches any of them; `*` and no header accept any version.
    let any = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &if_match("\"1\", \"2\"")?,
        &dashboard("Sales 3"),
        person,
        None,
    )
    .await?
    .ok_or("not found")?;
    assert_eq!(any.version, 3);
    let star = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &if_match("*")?,
        &dashboard("Sales 4"),
        person,
        None,
    )
    .await?;
    assert_eq!(star.map(|s| s.version), Some(4));
    let read = store::get::<Dashboard>(&mut tx, w.ids(), made.id)
        .await?
        .ok_or("not found")?;
    assert_eq!((read.document.title.as_str(), read.version), ("Sales 4", 4));
    Ok(())
}

#[tokio::test]
async fn one_kept_version_per_person_per_minute() -> TestResult {
    let w = workspace().await?;
    let (ana, ben) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(
        &mut tx,
        w.ids(),
        "orders",
        &query("SELECT 1"),
        ana,
        Some("start"),
    )
    .await?;
    tx.commit().await?;
    let save = |sql: &'static str, who: Uuid, note: Option<&'static str>| {
        let w = &w;
        async move {
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            store::save(
                &mut tx,
                w.ids(),
                made.id,
                &IfMatch::default(),
                &query(sql),
                who,
                note,
            )
            .await?;
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(())
        }
    };
    // Ana again within the minute: her row 1 takes the new document, its note stays.
    start_versions(&w, made.id, 3_600).await?;
    save("SELECT 2", ana, None).await?;
    // Ben: a new row. Ana after Ben: a new row too (hers is no longer the newest).
    save("SELECT 3", ben, Some("ben's")).await?;
    save("SELECT 4", ana, None).await?;
    // Ana a minute later: a new row.
    start_versions(&w, made.id, -61).await?;
    save("SELECT 5", ana, Some("later")).await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = store::versions(&mut tx, w.ids(), made.id, None, 10).await?;
    let got: Vec<_> = rows
        .iter()
        .map(|r| (r.n, r.author, r.note.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (4, ana, Some("later")),
            (3, ana, None),
            (2, ben, Some("ben's")),
            (1, ana, Some("start"))
        ]
    );
    let docs: Vec<String> = sqlx::query_scalar(
        "SELECT document->>'sql' FROM object_versions WHERE object_id = $1 ORDER BY n",
    )
    .bind(made.id)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(docs, ["SELECT 2", "SELECT 3", "SELECT 4", "SELECT 5"]);
    assert_eq!(
        store::versions(&mut tx, w.ids(), made.id, None, 2)
            .await?
            .len(),
        2
    );
    let current = store::get::<SavedQuery>(&mut tx, w.ids(), made.id)
        .await?
        .ok_or("not found")?;
    assert_eq!(current.version, 5);
    Ok(())
}

#[tokio::test]
async fn row_security_keeps_workspaces_apart() -> TestResult {
    let w = workspace().await?;
    let other = Uuid::new_v4();
    add_workspace(&w.db, w.org, other, false).await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    tx.commit().await?;
    let mut tx = w.db.store.workspace(w.org, other).await?;
    // Even naming the first workspace, the other workspace's transaction sees no row.
    assert_eq!(
        store::get::<SavedQuery>(&mut tx, w.ids(), made.id).await?,
        None
    );
    assert!(
        store::versions(&mut tx, w.ids(), made.id, None, 10)
            .await?
            .is_empty()
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM saved_queries")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(n, 0);
    // The same name is free in the other workspace.
    store::create(
        &mut tx,
        (w.org, other),
        "orders",
        &query("SELECT 1"),
        person,
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_minute_does_not_slide_with_each_replace() -> TestResult {
    let w = workspace().await?;
    let ana = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), ana, None).await?;
    tx.commit().await?;
    start_versions(&w, made.id, 3_600).await?;
    let started = "SELECT started_at::text FROM object_versions \
                   WHERE object_id = $1 AND n = 1 AND org_id = $2 AND workspace_id = $3";
    let mut admin = w.db.connect_admin().await?;
    let before: String = sqlx::query_scalar(started)
        .bind(made.id)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut admin)
        .await?;
    let save = |sql: &'static str| {
        let w = &w;
        async move {
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            store::save(
                &mut tx,
                w.ids(),
                made.id,
                &IfMatch::default(),
                &query(sql),
                ana,
                None,
            )
            .await?;
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(())
        }
    };
    // A replace leaves when the row was first written alone.
    save("SELECT 2").await?;
    let after: String = sqlx::query_scalar(started)
        .bind(made.id)
        .bind(w.org)
        .bind(w.ws)
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(after, before);
    // So a minute after that time the next save adds a row, however recent the last replace.
    start_versions(&w, made.id, -61).await?;
    save("SELECT 3").await?;
    let docs: Vec<String> = sqlx::query_scalar(
        "SELECT document->>'sql' FROM object_versions \
         WHERE object_id = $1 AND org_id = $2 AND workspace_id = $3 ORDER BY n",
    )
    .bind(made.id)
    .bind(w.org)
    .bind(w.ws)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(docs, ["SELECT 2", "SELECT 3"]);
    Ok(())
}

fn missing<T: std::fmt::Debug>(result: Result<T, StoreError>, name: &str) {
    assert!(
        matches!(&result, Err(StoreError::NoSavedQuery(n)) if n == name),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_dashboard_naming_a_missing_saved_query_is_refused() -> TestResult {
    let w = workspace().await?;
    let other = Uuid::new_v4();
    add_workspace(&w.db, w.org, other, false).await?;
    let person = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let board = dashboard("Sales");
    let refused = store::create(&mut tx, w.ids(), "sales", &board, person, None).await;
    missing(refused, "orders");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dashboards WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(n, 0);
    let orders =
        store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    let made = store::create(&mut tx, w.ids(), "sales", &board, person, None).await?;
    // A query variable names one too.
    let mut with_variable = board.clone();
    with_variable.variables.push(Variable {
        name: "region".to_owned(),
        label: "Region".to_owned(),
        kind: VariableKind::Query {
            saved_query: "regions".to_owned(),
        },
        default: None,
    });
    let refused = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &with_variable,
        person,
        None,
    )
    .await;
    missing(refused, "regions");
    // A deleted saved query is missing.
    store::delete(
        &mut tx,
        Kind::SavedQuery,
        w.ids(),
        orders.id,
        &IfMatch::default(),
    )
    .await?;
    let refused = store::save(
        &mut tx,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &board,
        person,
        None,
    )
    .await;
    missing(refused, "orders");
    assert_eq!(
        store::get::<Dashboard>(&mut tx, w.ids(), made.id)
            .await?
            .ok_or("not found")?
            .version,
        1
    );
    tx.commit().await?;
    // Another workspace's saved query does not count.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), person, None).await?;
    tx.commit().await?;
    let mut tx = w.db.store.workspace(w.org, other).await?;
    let refused = store::create(&mut tx, (w.org, other), "sales", &board, person, None).await;
    missing(refused, "orders");
    Ok(())
}

#[tokio::test]
async fn a_save_that_waited_on_the_lock_sees_the_new_version() -> TestResult {
    let w = workspace().await?;
    let (ana, ben) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), ana, None).await?;
    tx.commit().await?;
    // Both read version 1. Ana's save holds the row lock until she commits.
    let first = if_match("\"1\"")?;
    let second = if_match("\"1\"")?;
    let mut tx_ana = w.db.store.workspace(w.org, w.ws).await?;
    store::save(
        &mut tx_ana,
        w.ids(),
        made.id,
        &first,
        &query("SELECT 2"),
        ana,
        None,
    )
    .await?
    .ok_or("not found")?;
    let mut tx_ben = w.db.store.workspace(w.org, w.ws).await?;
    let ben_doc = query("SELECT 3");
    let ben_save = store::save(&mut tx_ben, w.ids(), made.id, &second, &ben_doc, ben, None);
    tokio::pin!(ben_save);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), &mut ben_save)
            .await
            .is_err(),
        "Ben's save must wait for Ana's row lock"
    );
    tx_ana.commit().await?;
    assert!(matches!(ben_save.await, Err(StoreError::Stale)));
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let current = store::get::<SavedQuery>(&mut tx, w.ids(), made.id)
        .await?
        .ok_or("not found")?;
    assert_eq!((current.version, current.document), (2, query("SELECT 2")));
    Ok(())
}

#[tokio::test]
async fn versions_are_stamped_in_lock_order() -> TestResult {
    let w = workspace().await?;
    let (ana, ben, cy) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = store::create(&mut tx, w.ids(), "orders", &query("SELECT 1"), cy, None).await?;
    tx.commit().await?;
    // Ben's transaction starts first, but Ana saves and commits before Ben saves.
    let mut tx_ben = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("SELECT 1").execute(&mut *tx_ben).await?;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut tx_ana = w.db.store.workspace(w.org, w.ws).await?;
    store::save(
        &mut tx_ana,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &query("SELECT 2"),
        ana,
        None,
    )
    .await?;
    tx_ana.commit().await?;
    store::save(
        &mut tx_ben,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &query("SELECT 3"),
        ben,
        None,
    )
    .await?;
    tx_ben.commit().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    store::save(
        &mut tx,
        w.ids(),
        made.id,
        &IfMatch::default(),
        &query("SELECT 4"),
        ana,
        None,
    )
    .await?;
    tx.commit().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let mut rows = store::versions(&mut tx, w.ids(), made.id, None, 10).await?;
    rows.reverse();
    let got: Vec<_> = rows.iter().map(|r| (r.n, r.author)).collect();
    assert_eq!(got, [(1, cy), (2, ana), (3, ben), (4, ana)]);
    assert!(
        rows.windows(2).all(|p| p[0].at_micros <= p[1].at_micros),
        "times go backwards: {rows:?}"
    );
    Ok(())
}
