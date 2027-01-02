// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The record of a `404` that hides something: which calls leave one, what it names, and that what is not there leaves
//! none.

use krishiv_platform_types::WorkspaceId;

use super::views::new_view;
use super::*;

type Case = (Method, &'static str, Option<Value>, &'static str);

fn hiding(names: &[&str]) -> Fixed {
    Fixed {
        verbs: all_verbs(),
        hidden: names.iter().map(|n| (*n).to_owned()).collect(),
        ..Fixed::default()
    }
}

fn rename(from: (&str, &str), to: (&str, &str)) -> Option<Value> {
    Some(json!({"source": {"namespace": [from.0], "name": from.1},
                "destination": {"namespace": [to.0], "name": to.1}}))
}

fn register() -> Option<Value> {
    Some(json!({"name": "r", "metadata-location": "s3://root/r/metadata/v1.metadata.json"}))
}

fn properties() -> Option<Value> {
    Some(json!({"removals": [], "updates": {"k": "v"}}))
}

fn replace() -> Option<Value> {
    Some(
        json!({"requirements": [], "updates": [{"action": "set-properties", "updates": {"k": "v"}}]}),
    )
}

fn scan_report() -> Option<Value> {
    Some(json!({"report-type": "scan-report", "metrics": {}}))
}

/// Every recorded call, on the table `t` and the view `v` of the namespace `n`.
fn recorded() -> Vec<(Method, &'static str, Option<Value>)> {
    vec![
        (Method::DELETE, "/namespaces/n", None),
        (Method::POST, "/namespaces/n/properties", properties()),
        (Method::POST, "/namespaces/n/tables", Some(new_table("u"))),
        (Method::POST, "/namespaces/n/register", register()),
        (Method::DELETE, "/namespaces/n/tables/t", None),
        (
            Method::POST,
            "/tables/rename",
            rename(("n", "t"), ("n", "v")),
        ),
        (Method::POST, "/namespaces/n/tables/t", Some(set_property())),
        (Method::GET, "/namespaces/n/tables/t", None),
        (Method::GET, "/namespaces/n/tables/t/credentials", None),
        (Method::POST, "/namespaces/n/views", Some(new_view("w"))),
        (Method::GET, "/namespaces/n/views/v", None),
        (Method::POST, "/namespaces/n/views/v", replace()),
        (Method::DELETE, "/namespaces/n/views/v", None),
        (
            Method::POST,
            "/views/rename",
            rename(("n", "v"), ("n", "w")),
        ),
        (
            Method::POST,
            "/namespaces/n/tables/t/metrics",
            scan_report(),
        ),
        (
            Method::POST,
            "/transactions/commit",
            Some(json!({"table-changes": [{
                "identifier": {"namespace": ["n"], "name": "t"},
                "requirements": [],
                "updates": [{"action": "set-properties", "updates": {"k": "v"}}]
            }]})),
        ),
    ]
}

/// The catalog of [`Creates`] with the namespaces `n`, which holds the table `t`, and `d`.
async fn catalog() -> Result<Creates, Box<dyn Error>> {
    let c = Creates::new().await?;
    let app = c.app(hiding(&[]), &c.memory);
    let uri = format!("/iceberg/v1/{}/namespaces", c.w.prefix());
    let (status, body) = call(&app, Method::POST, &uri, Some(json!({"namespace": ["d"]}))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(c)
}

/// The records that `calls` leave, each answered `404`; they leave no event.
async fn left(
    c: &Creates,
    gate: Fixed,
    prefix: &str,
    calls: Vec<(Method, &str, Option<Value>)>,
) -> Result<Vec<String>, Box<dyn Error>> {
    let (before, events) = c.w.traces().await?;
    let app = c.app(gate, &c.memory);
    for (method, tail, body) in calls {
        let uri = format!("/iceberg/v1/{prefix}{tail}");
        let (status, answer) = call(&app, method.clone(), &uri, body).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
    }
    let (after, later) = c.w.traces().await?;
    assert_eq!(later.len(), events.len());
    Ok(after.get(before.len()..).unwrap_or_default().to_vec())
}

async fn check(c: &Creates, gate: Fixed, cases: Vec<Case>) -> TestResult {
    let prefix = c.w.prefix();
    for (method, tail, body, record) in cases {
        let calls = vec![(method.clone(), tail, body)];
        assert_eq!(
            left(c, gate.clone(), &prefix, calls).await?,
            [record],
            "{method} {tail}"
        );
    }
    Ok(())
}

/// The records of the organization's own table: how many.
async fn org_records(w: &Ws) -> Result<i64, Box<dyn Error>> {
    let mut tx = w.db.store.organization(w.org).await?;
    let n = sqlx::query_scalar("SELECT count(*) FROM org_audit_records")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(n)
}

/// The rows that count refusals, of the workspace and of its organization.
async fn counts(w: &Ws) -> Result<(i64, i64), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let ours = sqlx::query_scalar("SELECT count(*) FROM audit_denial_counts")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let org = sqlx::query_scalar("SELECT count(*) FROM org_audit_denial_counts")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok((ours, org))
}

/// The record names the first of catalog, namespace and table that the caller does not see.
#[tokio::test]
async fn a_404_that_hides_something_is_audited() -> TestResult {
    let c = catalog().await?;
    let table = vec![
        (
            Method::DELETE,
            "/namespaces/n/tables/T",
            None,
            "object.drop denied table Acme.n.t MANAGE",
        ),
        (
            Method::POST,
            "/tables/rename",
            rename(("n", "t"), ("n", "v")),
            "object.rename denied table Acme.n.t MANAGE",
        ),
        (
            Method::POST,
            "/namespaces/n/tables/t",
            Some(set_property()),
            "table.commit denied table Acme.n.t WRITE",
        ),
        (
            Method::GET,
            "/namespaces/n/tables/t",
            None,
            "table.read denied table Acme.n.t READ",
        ),
        (
            Method::GET,
            "/namespaces/n/tables/t/credentials",
            None,
            "table.read denied table Acme.n.t READ",
        ),
        (
            Method::POST,
            "/namespaces/n/tables/t/metrics",
            scan_report(),
            "table.read denied table Acme.n.t READ",
        ),
    ];
    check(&c, hiding(&["t"]), table).await?;
    let namespace = vec![
        (
            Method::DELETE,
            "/namespaces/N",
            None,
            "schema.drop denied schema Acme.n MANAGE",
        ),
        (
            Method::POST,
            "/namespaces/n/properties",
            properties(),
            "schema.update denied schema Acme.n MANAGE",
        ),
        (
            Method::POST,
            "/namespaces/n/tables",
            Some(new_table("u")),
            "object.create denied schema Acme.n CREATE TABLE",
        ),
        (
            Method::POST,
            "/namespaces/n/register",
            register(),
            "object.register denied schema Acme.n CREATE TABLE",
        ),
        // A table that is not there, in a namespace that is hidden: the namespace is named.
        (
            Method::GET,
            "/namespaces/n/tables/missing",
            None,
            "table.read denied schema Acme.n READ",
        ),
    ];
    check(&c, hiding(&["n"]), namespace).await?;
    let destination = vec![(
        Method::POST,
        "/tables/rename",
        rename(("n", "t"), ("d", "t")),
        "object.rename denied schema Acme.d CREATE TABLE",
    )];
    check(&c, hiding(&["d"]), destination).await?;
    let whole = vec![
        (
            Method::POST,
            "/namespaces",
            Some(json!({"namespace": ["x"]})),
            "schema.create denied catalog Acme CREATE SCHEMA",
        ),
        (
            Method::GET,
            "/namespaces/n/tables/t",
            None,
            "table.read denied catalog Acme READ",
        ),
    ];
    check(&c, hiding(&["Acme"]), whole).await
}

/// A view's `404` hides it as a table's does.
#[tokio::test]
async fn a_404_that_hides_a_view_is_audited() -> TestResult {
    let c = catalog().await?;
    let app = c.app(hiding(&[]), &c.memory);
    let uri = format!("/iceberg/v1/{}/namespaces/n/views", c.w.prefix());
    let (status, body) = call(&app, Method::POST, &uri, Some(new_view("v"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view = vec![
        (
            Method::GET,
            "/namespaces/n/views/V",
            None,
            "view.read denied view Acme.n.v READ",
        ),
        (
            Method::POST,
            "/namespaces/n/views/v",
            replace(),
            "object.update denied view Acme.n.v MANAGE",
        ),
        (
            Method::DELETE,
            "/namespaces/n/views/v",
            None,
            "object.drop denied view Acme.n.v MANAGE",
        ),
        (
            Method::POST,
            "/views/rename",
            rename(("n", "v"), ("d", "v")),
            "object.rename denied view Acme.n.v MANAGE",
        ),
    ];
    check(&c, hiding(&["v"]), view).await?;
    let destination = vec![(
        Method::POST,
        "/views/rename",
        rename(("n", "v"), ("d", "v")),
        "object.rename denied schema Acme.d CREATE VIEW",
    )];
    check(&c, hiding(&["d"]), destination).await?;
    let namespace = vec![
        (
            Method::POST,
            "/namespaces/n/views",
            Some(new_view("w")),
            "object.create denied schema Acme.n CREATE VIEW",
        ),
        (
            Method::GET,
            "/namespaces/n/views/missing",
            None,
            "view.read denied schema Acme.n READ",
        ),
    ];
    check(&c, hiding(&["n"]), namespace).await?;
    // The existence check and the list leave no record, and neither does a view that is not there.
    let prefix = c.w.prefix();
    let quiet = vec![(Method::HEAD, "/namespaces/n/views/v", None)];
    assert!(left(&c, hiding(&["v"]), &prefix, quiet).await?.is_empty());
    let absent = vec![
        (Method::GET, "/namespaces/n/views/x", None),
        (Method::DELETE, "/namespaces/n/views/x", None),
        (Method::POST, "/namespaces/n/views/x", replace()),
        (
            Method::POST,
            "/views/rename",
            rename(("n", "x"), ("n", "w")),
        ),
        (
            Method::POST,
            "/views/rename",
            rename(("n", "v"), ("x", "v")),
        ),
        (Method::POST, "/namespaces/x/views", Some(new_view("w"))),
    ];
    assert!(left(&c, hiding(&[]), &prefix, absent).await?.is_empty());
    Ok(())
}

/// What is not there leaves nothing, not even a count; nor do the calls that leave no record of a `403`.
#[tokio::test]
async fn a_404_of_what_is_not_there_leaves_nothing() -> TestResult {
    let c = catalog().await?;
    let prefix = c.w.prefix();
    let start = counts(&c.w).await?;
    let absent = vec![
        (Method::DELETE, "/namespaces/x", None),
        (Method::POST, "/namespaces/x/properties", properties()),
        (Method::POST, "/namespaces/x/tables", Some(new_table("u"))),
        (Method::POST, "/namespaces/x/register", register()),
        (Method::DELETE, "/namespaces/n/tables/x", None),
        (
            Method::POST,
            "/tables/rename",
            rename(("n", "x"), ("n", "v")),
        ),
        (
            Method::POST,
            "/tables/rename",
            rename(("n", "t"), ("x", "t")),
        ),
        (Method::POST, "/namespaces/n/tables/x", Some(set_property())),
        (Method::GET, "/namespaces/n/tables/x", None),
        (
            Method::POST,
            "/namespaces/n/tables/x/metrics",
            scan_report(),
        ),
    ];
    assert!(left(&c, hiding(&[]), &prefix, absent).await?.is_empty());
    // A catalog that is not there, and a workspace.
    let no_catalog = format!("{}.{}", c.w.ws, Uuid::new_v4());
    assert!(
        left(&c, hiding(&[]), &no_catalog, recorded())
            .await?
            .is_empty()
    );
    let quiet = vec![
        (Method::GET, "/namespaces/n", None),
        (Method::HEAD, "/namespaces/n", None),
        (Method::GET, "/namespaces/n/tables", None),
        (Method::HEAD, "/namespaces/n/tables/t", None),
    ];
    assert!(left(&c, hiding(&["n"]), &prefix, quiet).await?.is_empty());
    assert_eq!(counts(&c.w).await?, start);
    Ok(())
}

/// A workspace that the caller has no view of is named by the id the API uses; one that is not the organization's, or
/// is deleted, leaves nothing.
#[tokio::test]
async fn a_hidden_workspace_is_audited_and_an_absent_one_is_not() -> TestResult {
    let c = catalog().await?;
    let prefix = c.w.prefix();
    let blind = || Fixed {
        no_workspace: true,
        ..hiding(&[])
    };
    let found = left(&c, blind(), &prefix, recorded()).await?;
    let calls = recorded().len();
    assert_eq!(found.len(), calls);
    assert!(
        found.iter().all(|r| r.contains(" denied workspace ")),
        "{found:?}"
    );
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT object_id FROM audit_records WHERE object_kind = 'workspace' AND outcome = 'denied'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(ids, [WorkspaceId::from_uuid(c.w.ws).to_string()]);

    let start = counts(&c.w).await?;
    let nowhere = format!("{}.{}", Uuid::new_v4(), Uuid::new_v4());
    assert!(left(&c, blind(), &nowhere, recorded()).await?.is_empty());
    let mut tx = c.w.db.store.organization(c.w.org).await?;
    sqlx::query("UPDATE workspaces SET deleted_at = now() WHERE id = $1")
        .bind(c.w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for gate in [blind(), hiding(&[])] {
        assert!(left(&c, gate, &prefix, recorded()).await?.is_empty());
    }
    assert_eq!(counts(&c.w).await?, start);
    assert_eq!(org_records(&c.w).await?, 0);
    Ok(())
}

/// The caps of a refusal hold: ten records a minute, and the count goes on.
#[tokio::test]
async fn hidden_refusals_are_capped() -> TestResult {
    let c = catalog().await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut state = c.w.state(hiding(&["t"]));
    state.clock = clock.clone();
    let app = router(state).layer(Extension(c.w.caller));
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t", c.w.prefix());
    let denied = async || -> Result<usize, Box<dyn Error>> {
        let (records, _) = c.w.traces().await?;
        Ok(records.iter().filter(|r| r.contains(" denied ")).count())
    };
    for _ in 0..12 {
        let (status, _) = call(&app, Method::DELETE, &uri, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert_eq!(denied().await?, 10);
    clock.advance(SignedDuration::from_mins(1));
    call(&app, Method::DELETE, &uri, None).await?;
    assert_eq!(denied().await?, 11);
    // The audit search shows a member none of them, by their reason.
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let reasons: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT DISTINCT reason_class FROM audit_records WHERE outcome = 'denied'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(reasons, [Some("hidden_object".to_owned())]);
    Ok(())
}

/// A record that cannot be written answers the same whether or not the table is there.
#[tokio::test]
async fn a_record_that_fails_answers_alike_for_hidden_and_absent() -> TestResult {
    let c = catalog().await?;
    let mut admin = c.w.db.connect_admin().await?;
    sqlx::query("ALTER TABLE audit_records ADD CONSTRAINT none_denied CHECK (outcome <> 'denied') NOT VALID")
        .execute(&mut admin)
        .await?;
    let app = c.app(hiding(&["t"]), &c.memory);
    let mut answers = Vec::new();
    for name in ["t", "x"] {
        let uri = format!("/iceberg/v1/{}/namespaces/n/tables/{name}", c.w.prefix());
        let (status, body) = call(&app, Method::DELETE, &uri, None).await?;
        answers.push((status, kind(&body).to_owned()));
    }
    assert_eq!(answers[0].0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(answers[0], answers[1]);
    Ok(())
}

/// A commit to the caller's own stage goes on to the stage and leaves no refusal. Another person's stage is not there,
/// and leaves none either.
#[tokio::test]
async fn a_stage_leaves_no_refusal() -> TestResult {
    let c = catalog().await?;
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, body) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let start = counts(&c.w).await?;

    let app = c.app(hiding(&["s"]), &c.memory);
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/s", c.w.prefix());
    let (status, body) = call(&app, Method::POST, &uri, Some(set_property())).await?;
    // Found, and refused only because a stage's first commit must require that the table is not there yet.
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(counts(&c.w).await?, start);

    let mut asked = new_table("theirs");
    asked["stage-create"] = json!(true);
    let (status, body) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    sqlx::query("UPDATE objects SET owner_id = gen_random_uuid() WHERE name = 'theirs'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let commit = vec![(
        Method::POST,
        "/namespaces/n/tables/theirs",
        Some(set_property()),
    )];
    assert!(
        left(&c, hiding(&["theirs"]), &c.w.prefix(), commit)
            .await?
            .is_empty()
    );
    assert_eq!(counts(&c.w).await?, start);
    Ok(())
}

/// The count of commits that lost to another: a requirement not met and a lost swap count. What does not count is in the
/// tests of `IcebergError::is_conflict`.
#[tokio::test]
async fn commit_conflicts_are_counted() -> TestResult {
    // The count is the process's, and other tests may commit beside this one: only its growth is asserted.
    let read = || -> u64 {
        krishiv_platform_telemetry::metrics::Metrics::new()
            .render()
            .lines()
            .find_map(|l| l.strip_prefix("krishiv_platform_iceberg_commit_conflicts_total "))
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    let mut t = Table::new().await?;
    let start = read();
    let stale = json!({"requirements": [{"type": "assert-table-uuid", "uuid": Uuid::new_v4()}],
                       "updates": [{"action": "set-properties", "updates": {"k": "v"}}]});
    let (status, body, _) = t.commit(hiding(&[]), stale).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let unmet = read();
    assert!(unmet > start);
    t.memory.race = Some((t.w.db.store.clone(), t.w.org, t.w.ws));
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(read() > unmet);
    Ok(())
}
