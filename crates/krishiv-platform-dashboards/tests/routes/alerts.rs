// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' routes: the life of an alert, what a save must name, whom it runs as, who sees and changes one, and the
//! pages of alerts and of evaluations.

use super::*;

impl Fixture {
    /// A fixture whose two callers have principal rows: an alert runs only as one.
    pub(super) async fn with_principals() -> Result<Self, Box<dyn Error>> {
        let f = Self::new().await?;
        for (caller, name, kind) in [(f.me, "me", "person"), (f.other, "other", "person")] {
            f.principal(caller, name, kind).await?;
        }
        Ok(f)
    }

    async fn principal(&self, caller: Caller, name: &str, kind: &str) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             SELECT $1, $2, $3, $4, $4, address, address \
             FROM (SELECT CASE WHEN $3::text = 'person' THEN $4::text || '@example.com' END AS address) AS a",
        )
        .bind(self.org)
        .bind(caller.principal_id)
        .bind(kind)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) fn alert(saved_query: &str) -> Value {
    json!({
        "version": 1, "title": "Too few orders", "saved_query": saved_query,
        "condition": {"type": "any_rows"}, "every_minutes": 60
    })
}

pub(super) fn body(name: &str, document: &Value) -> Value {
    json!({"name": name, "document": document, "saved_query_version": 1})
}

async fn patch(app: &Router, uri: &str, body: Value, tag: &str) -> Result<Reply, Box<dyn Error>> {
    send(app, "PATCH", uri, Some(body), Some(tag)).await
}

/// The saved query `orders` and the alert `few` on it, both made through `app`; the alert's path.
pub(super) async fn few(f: &Fixture, app: &Router) -> Result<String, Box<dyn Error>> {
    let made = make(app, &f.path("saved-queries"), "orders", query("SELECT 1")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let alerts = f.path("alerts");
    let made = send(
        app,
        "POST",
        &alerts,
        Some(body("few", &alert("orders"))),
        None,
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    Ok(format!("{alerts}/{}", made.id()))
}

#[tokio::test]
async fn an_alerts_recipients_are_set_and_answered() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         SELECT $1, $2, p, p FROM unnest($3::uuid[]) AS p ON CONFLICT DO NOTHING",
    )
    .bind(f.org)
    .bind(f.ws)
    .bind([f.me.principal_id, f.other.principal_id])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let app = app(&f, f.me, &[])?;
    let id = |caller: Caller| PersonId::from_uuid(caller.principal_id).to_string();
    let named = |caller, name: &str| json!({"kind": "person", "id": id(caller), "name": name});
    let uri = few(&f, &app).await?;
    let made = get(&app, &uri).await?;
    assert_eq!(made.body["recipients"], json!([named(f.me, "me")]));

    let both = patch(
        &app,
        &uri,
        json!({"recipients": [id(f.other), id(f.me)]}),
        "\"1\"",
    )
    .await?;
    assert_eq!(both.status, StatusCode::OK, "{}", both.body);
    assert_eq!(both.etag.as_deref(), Some("\"2\""));
    let two = json!([named(f.me, "me"), named(f.other, "other")]);
    assert_eq!(both.body["recipients"], two);
    let listed = get(&app, &f.path("alerts")).await?;
    assert_eq!(listed.body["items"][0]["recipients"], two);

    let stranger = PersonId::from_uuid(Uuid::new_v4()).to_string();
    for people in [
        json!([id(f.me), id(f.me)]),
        json!([stranger]),
        json!(["other@example.com"]),
        json!(vec![stranger; 21]),
    ] {
        let refused = patch(&app, &uri, json!({"recipients": people}), "\"2\"").await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(refused.body["error"]["details"][0]["field"], "recipients");
        // A create that names them makes no alert.
        let mut create = body("other", &alert("orders"));
        create["recipients"] = people;
        let refused = send(&app, "POST", &f.path("alerts"), Some(create), None).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    let listed = get(&app, &f.path("alerts")).await?;
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));

    let mut create = body("quiet", &alert("orders"));
    create["recipients"] = json!([]);
    let quiet = send(&app, "POST", &f.path("alerts"), Some(create), None).await?;
    assert_eq!(quiet.status, StatusCode::CREATED, "{}", quiet.body);
    assert_eq!(quiet.body["recipients"], json!([]));
    Ok(())
}

#[tokio::test]
async fn the_life_of_an_alert() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let queries = f.path("saved-queries");
    let query_made = make(&app, &queries, "orders", query("SELECT 1")).await?;
    let alerts = f.path("alerts");
    let made = send(
        &app,
        "POST",
        &alerts,
        Some(body("few", &alert("orders"))),
        None,
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert!(made.id().starts_with("alert_"), "{}", made.body);
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    let uri = format!("{alerts}/{}", made.id());
    assert_eq!(made.location.as_deref(), Some(uri.as_str()));
    let me = PersonId::from_uuid(f.me.principal_id).to_string();
    for (field, value) in [
        ("name", json!("few")),
        ("state", json!("pending")),
        ("run_as", json!({"kind": "person", "id": me, "name": "me"})),
        (
            "created_by",
            json!({"kind": "person", "id": me, "name": "me"}),
        ),
        ("privileges", json!(["READ", "WRITE", "MANAGE"])),
        ("saved_query_version", json!(1)),
        ("query_changed", json!(false)),
        ("last_evaluated_at", Value::Null),
    ] {
        assert_eq!(made.body[field], value, "{field}");
    }

    let read = get(&app, &uri).await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body, made.body);
    assert_eq!(read.etag, made.etag);

    let enabled = made.body["enabled"].as_bool().ok_or("no `enabled`")?;
    let turned = patch(&app, &uri, json!({"enabled": !enabled}), "\"1\"").await?;
    assert_eq!(turned.status, StatusCode::OK, "{}", turned.body);
    assert_eq!(turned.body["enabled"], !enabled);
    assert_eq!(turned.etag.as_deref(), Some("\"2\""));
    let late = patch(&app, &uri, json!({"enabled": enabled}), "\"1\"").await?;
    assert_eq!(
        late.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        late.body
    );

    // The alert keeps the statement it was saved with, and says that the query has moved on.
    let query_uri = format!("{queries}/{}", query_made.id());
    let moved = patch(
        &app,
        &query_uri,
        json!({"document": query("SELECT 2")}),
        "\"1\"",
    )
    .await?;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(get(&app, &uri).await?.body["query_changed"], true);

    let mut document = alert("orders");
    document["title"] = json!("No orders");
    let change = |version: u64| json!({"document": document, "saved_query_version": version});
    let old = patch(&app, &uri, change(1), "\"2\"").await?;
    assert_eq!(old.status, StatusCode::CONFLICT, "{}", old.body);
    assert_eq!(old.class(), "KRISHIV_ALERT_QUERY_MOVED");
    let saved = patch(&app, &uri, change(2), "\"2\"").await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.etag.as_deref(), Some("\"3\""));
    assert_eq!(saved.body["document"]["title"], "No orders");
    assert_eq!(saved.body["saved_query_version"], 2);
    assert_eq!(saved.body["query_changed"], false);

    let stale = send(&app, "DELETE", &uri, None, Some("\"1\"")).await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    assert_eq!(get(&app, &uri).await?.status, StatusCode::OK);
    let gone = send(&app, "DELETE", &uri, None, Some("\"3\"")).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let missing = get(&app, &uri).await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.class(), "KRISHIV_ALERT_NOT_FOUND");
    Ok(())
}

#[tokio::test]
async fn a_save_names_what_it_has_seen() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = few(&f, &app).await?;
    for change in [
        json!({}),
        json!({"document": alert("orders")}),
        json!({"saved_query_version": 1}),
        json!({"enabled": true, "note": "why"}),
    ] {
        let reply = patch(&app, &uri, change.clone(), "\"1\"").await?;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{change}: {}",
            reply.body
        );
    }

    let alerts = f.path("alerts");
    let mut given = alert("orders");
    given["parameters"] = json!({"day": "1"});
    let mut sent = alert("orders");
    sent["destinations"] = json!(["oncall"]);
    for document in [given, sent] {
        let reply = send(&app, "POST", &alerts, Some(body("more", &document)), None).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    }
    let unknown = send(
        &app,
        "POST",
        &alerts,
        Some(body("more", &alert("none"))),
        None,
    )
    .await?;
    assert_eq!(unknown.class(), "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND");
    let taken = send(
        &app,
        "POST",
        &alerts,
        Some(body("few", &alert("orders"))),
        None,
    )
    .await?;
    assert_eq!(taken.class(), "KRISHIV_OBJECT_NAME_TAKEN");
    Ok(())
}

#[tokio::test]
async fn an_alert_of_another_is_absent_to_read_and_forbidden_to_change() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let uri = few(&f, &mine).await?;
    let evaluations = format!("{uri}/evaluations");
    let off = || Some(json!({"enabled": false}));

    let stranger = app(&f, f.other, &[])?;
    for (method, path, body) in [
        ("GET", &uri, None),
        ("GET", &evaluations, None),
        ("PATCH", &uri, off()),
        ("DELETE", &uri, None),
    ] {
        let tag = (method != "GET").then_some("\"1\"");
        let reply = send(&stranger, method, path, body, tag).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(reply.class(), "KRISHIV_ALERT_NOT_FOUND", "{method} {path}");
    }
    let listed = get(&stranger, &f.path("alerts")).await?;
    assert_eq!(listed.body["items"], json!([]));

    let reader = app(&f, f.other, &["read"])?;
    let read = get(&reader, &uri).await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["privileges"], json!(["READ"]));
    assert_eq!(get(&reader, &evaluations).await?.status, StatusCode::OK);
    let changed = patch(&reader, &uri, json!({"enabled": false}), "\"1\"").await?;
    assert_eq!(changed.status, StatusCode::FORBIDDEN, "{}", changed.body);
    let writer = app(&f, f.other, &["read", "write"])?;
    let deleted = send(&writer, "DELETE", &uri, None, Some("\"1\"")).await?;
    assert_eq!(deleted.status, StatusCode::FORBIDDEN, "{}", deleted.body);

    let turned = patch(&writer, &uri, json!({"enabled": false}), "\"1\"").await?;
    assert_eq!(turned.status, StatusCode::OK, "{}", turned.body);
    assert_eq!(turned.body["privileges"], json!(["READ", "WRITE"]));
    let on = patch(&writer, &uri, json!({"enabled": true}), "\"2\"").await?;
    assert_eq!(on.status, StatusCode::FORBIDDEN, "{}", on.body);
    assert_eq!(on.class(), "KRISHIV_ALERT_RUN_AS_NOT_ALLOWED");
    // Whoever saves the document is whom it runs as from then on.
    let mut document = alert("orders");
    document["every_minutes"] = json!(5);
    let save = json!({"document": document, "saved_query_version": 1, "enabled": true});
    let saved = patch(&writer, &uri, save, "\"2\"").await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let other = PersonId::from_uuid(f.other.principal_id).to_string();
    assert_eq!(saved.body["run_as"]["id"], other.as_str());
    assert_eq!(saved.body["run_as"]["name"], "other");
    assert_eq!(saved.body["created_by"]["name"], "me");
    assert_eq!(saved.body["enabled"], true);

    let admin = app(&f, f.other, ADMIN)?;
    let elsewhere = uri.replace(
        &WorkspaceId::from_uuid(f.ws).to_string(),
        &WorkspaceId::from_uuid(f.other_ws).to_string(),
    );
    assert_eq!(get(&admin, &elsewhere).await?.status, StatusCode::NOT_FOUND);
    let gone = send(&admin, "DELETE", &uri, None, Some("\"3\"")).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    Ok(())
}

#[tokio::test]
async fn an_alert_does_not_read_a_query_its_saver_may_not() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let uri = few(&f, &mine).await?;
    let stranger = app(&f, f.other, &[])?;
    let alerts = f.path("alerts");
    let refused = send(
        &stranger,
        "POST",
        &alerts,
        Some(body("theirs", &alert("orders"))),
        None,
    )
    .await?;
    assert_eq!(
        refused.class(),
        "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND",
        "{}",
        refused.body
    );

    // Also when the alert already reads it: the save makes it run as the saver.
    let held = Verbs::Pairs(&[("alert", "read"), ("alert", "write")]);
    let writer = app_with(&f, f.other, held)?;
    let mut document = alert("orders");
    document["every_minutes"] = json!(5);
    let save = json!({"document": document, "saved_query_version": 1});
    let refused = patch(&writer, &uri, save, "\"1\"").await?;
    assert_eq!(
        refused.class(),
        "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND",
        "{}",
        refused.body
    );
    assert_eq!(get(&mine, &uri).await?.body["version"], 1);
    Ok(())
}

#[tokio::test]
async fn an_agent_saves_no_alert() -> TestResult {
    let f = Fixture::new().await?;
    f.principal(f.me, "helper", "agent").await?;
    let app = app(&f, f.me, &[])?;
    make(&app, &f.path("saved-queries"), "orders", query("SELECT 1")).await?;
    let refused = send(
        &app,
        "POST",
        &f.path("alerts"),
        Some(body("few", &alert("orders"))),
        None,
    )
    .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.class(), "KRISHIV_ALERT_RUN_AS_NOT_ALLOWED");
    Ok(())
}

#[tokio::test]
async fn a_repeated_create_makes_one_alert() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    make(&app, &f.path("saved-queries"), "orders", query("SELECT 1")).await?;
    let mut answers = Vec::new();
    for _ in 0..2 {
        let request = Request::post(f.path("alerts"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(IDEMPOTENCY_KEY, "once")
            .body(Body::from(body("few", &alert("orders")).to_string()))?;
        let response = app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        answers.push(serde_json::from_slice::<Value>(&bytes)?);
    }
    assert_eq!(answers[0], answers[1]);
    let listed = get(&app, &f.path("alerts")).await?;
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[tokio::test]
async fn alerts_and_evaluations_come_in_pages() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let uri = few(&f, &mine).await?;
    let alerts = f.path("alerts");
    let second = body("many", &alert("orders"));
    let made = send(&mine, "POST", &alerts, Some(second), None).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);

    let names = |reply: &Reply| -> Vec<String> {
        let items = reply.body["items"].as_array().cloned().unwrap_or_default();
        items
            .iter()
            .filter_map(|i| i["name"].as_str().map(str::to_owned))
            .collect()
    };
    let first = get(&mine, &format!("{alerts}?page_size=1")).await?;
    assert_eq!(names(&first), ["few"], "{}", first.body);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let next = get(&mine, &format!("{alerts}?page_size=1&page_token={token}")).await?;
    assert_eq!(names(&next), ["many"], "{}", next.body);
    assert!(next.body["next_page_token"].is_null(), "{}", next.body);
    let named = get(&mine, &format!("{alerts}?name=many")).await?;
    assert_eq!(names(&named), ["many"]);
    let reader = app(&f, f.other, &["read"])?;
    let theirs = get(&reader, &alerts).await?;
    assert_eq!(names(&theirs), ["few", "many"]);
    for (page, expected) in [
        (&first, json!(["READ", "WRITE", "MANAGE"])),
        (&theirs, json!(["READ"])),
    ] {
        assert_eq!(page.body["items"][0]["privileges"], expected);
    }
    let own = get(&reader, &format!("{alerts}?created_by=me")).await?;
    assert_eq!(names(&own), Vec::<String>::new());
    let someone = get(&reader, &format!("{alerts}?created_by=ana")).await?;
    assert_eq!(someone.status, StatusCode::BAD_REQUEST);

    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    sqlx::query(
        "INSERT INTO alert_evaluations (org_id, workspace_id, alert_id, id, alert_version, state, observed, \
                                        started_at, ended_at) \
         SELECT $1, $2, id, gen_random_uuid(), 1, 'ok', n, now() - n * interval '1 minute', now() \
         FROM alerts, generate_series(1, 3) n \
         WHERE org_id = $1 AND workspace_id = $2 AND name = 'few'",
    )
    .bind(f.org)
    .bind(f.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let observed = |reply: &Reply| -> Vec<f64> {
        let items = reply.body["items"].as_array().cloned().unwrap_or_default();
        items
            .iter()
            .filter_map(|i| i["observed"].as_f64())
            .collect()
    };
    let evaluations = format!("{uri}/evaluations");
    let first = get(&mine, &format!("{evaluations}?page_size=2")).await?;
    assert_eq!(observed(&first), [1.0, 2.0], "{}", first.body);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let next = get(
        &mine,
        &format!("{evaluations}?page_size=2&page_token={token}"),
    )
    .await?;
    assert_eq!(observed(&next), [3.0], "{}", next.body);
    // A token of the list is not one of the evaluations.
    let wrong = get(&mine, &format!("{alerts}?page_size=2&page_token={token}")).await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    Ok(())
}

#[tokio::test]
async fn a_record_names_the_alert_and_a_failed_change_keeps_only_its_record() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = few(&f, &app).await?;
    let id = uri.rsplit('/').next().unwrap_or_default();
    let alerts = f.path("alerts");
    let save = |name: &str| Some(body(name, &alert("orders")));
    let twice = send(&app, "POST", &alerts, save("few"), None).await?;
    assert_eq!(twice.status, StatusCode::CONFLICT, "{}", twice.body);
    let unnamed = send(&app, "POST", &alerts, save("Bad Name"), None).await?;
    assert_eq!(unnamed.status, StatusCode::BAD_REQUEST, "{}", unnamed.body);
    let change = json!({"enabled": false});
    let stale = patch(&app, &uri, change.clone(), "\"99\"").await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let saved = patch(&app, &uri, change, "\"1\"").await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let gone = send(&app, "DELETE", &uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);

    let left = records(&f).await?;
    let outline: Vec<_> = left
        .iter()
        // The saved query.
        .skip(1)
        .map(|[action, outcome, reason, kind, id, name]| {
            assert_eq!(reason.is_empty(), outcome == "allowed", "{action} {reason}");
            [action, outcome, kind, id, name].map(String::as_str)
        })
        .collect();
    assert_eq!(
        outline,
        [
            ["alert.create", "allowed", "alert", id, "few"],
            ["alert.create", "failed", "alert", "", "few"],
            ["alert.create", "failed", "alert", "", ""],
            ["alert.update", "failed", "alert", id, "few"],
            ["alert.update", "allowed", "alert", id, "few"],
            ["alert.delete", "allowed", "alert", id, "few"],
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_alert_names_a_panel_its_saver_may_read() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let uri = few(&f, &mine).await?;
    let sql = json!({"type": "sql", "sql": "SELECT 1"});
    let board = panels(None, &[("p", sql)]);
    let made = make(&mine, &f.path("dashboards"), "sales", board).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let of = |dashboard: &str, panel: &str| {
        let mut document = alert("orders");
        document["panel"] = json!({"dashboard": dashboard, "panel": panel});
        document
    };
    let alerts = f.path("alerts");
    let create = async |app: &Router, name: &str, document: &Value| {
        send(app, "POST", &alerts, Some(body(name, document)), None).await
    };

    let kept = create(&mine, "own", &of("sales", "p")).await?;
    assert_eq!(kept.status, StatusCode::CREATED, "{}", kept.body);
    let absent = create(&mine, "absent", &of("nowhere", "p")).await?;
    assert_eq!(absent.status, StatusCode::BAD_REQUEST, "{}", absent.body);
    let save = json!({"document": of("sales", "q"), "saved_query_version": 1});
    let saved = patch(&mine, &uri, save, "\"1\"").await?;
    assert_eq!(saved.status, StatusCode::BAD_REQUEST, "{}", saved.body);

    // Someone who may not read the dashboard hears what they would of one that is not there.
    let blind = app_with(&f, f.other, Verbs::Pairs(&[("saved_query", "read")]))?;
    let hidden = create(&blind, "hidden", &of("sales", "p")).await?;
    assert_eq!(hidden.status, StatusCode::BAD_REQUEST, "{}", hidden.body);
    assert_eq!(
        hidden.body["error"]["message"],
        absent.body["error"]["message"]
    );
    let sees = Verbs::Pairs(&[("saved_query", "read"), ("dashboard", "read")]);
    let made = create(&app_with(&f, f.other, sees)?, "seen", &of("sales", "p")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    Ok(())
}

#[tokio::test]
async fn an_alert_with_u0000_is_refused() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = few(&f, &app).await?;
    let mut document = alert("orders");
    document["title"] = json!("Too\u{0}few");
    let alerts = f.path("alerts");
    let made = send(&app, "POST", &alerts, Some(body("nul", &document)), None).await?;
    assert_eq!(made.status, StatusCode::BAD_REQUEST, "{}", made.body);
    let change = json!({"document": document, "saved_query_version": 1});
    let saved = patch(&app, &uri, change, "\"1\"").await?;
    assert_eq!(saved.status, StatusCode::BAD_REQUEST, "{}", saved.body);
    let listed = get(&app, &format!("{alerts}?name=%00")).await?;
    assert_eq!(listed.status, StatusCode::BAD_REQUEST, "{}", listed.body);
    Ok(())
}

#[tokio::test]
async fn an_alerts_export_holds_its_document_and_not_who_runs_it() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = few(&f, &app).await?;
    let reply = get(&app, &format!("{uri}/export")).await?;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["address"], "alert/few");
    let managed = AlertKind
        .check("few", &reply.body["spec"])
        .map_err(|problems| format!("{problems:?}"))?;
    assert_eq!(serde_json::to_value(managed)?, reply.body["spec"]);
    Ok(())
}

#[tokio::test]
async fn a_hidden_alert_answers_as_a_missing_one() -> TestResult {
    let f = Fixture::with_principals().await?;
    let mine = app(&f, f.me, &[])?;
    let uri = few(&f, &mine).await?;
    let stranger = app(&f, f.other, &[])?;
    let hidden = get(&stranger, &uri).await?;
    let export = get(&stranger, &format!("{uri}/export")).await?;
    assert_eq!(export.status, StatusCode::NOT_FOUND);
    let gone = send(&mine, "DELETE", &uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let missing = get(&stranger, &uri).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.status, missing.status);
    for field in ["code", "class", "error_class", "message", "title", "detail"] {
        assert_eq!(hidden.body[field], missing.body[field], "{field}");
        assert_eq!(hidden.body["error"][field], missing.body["error"][field]);
    }
    Ok(())
}

#[tokio::test]
async fn an_alert_of_another_workspace_is_absent_to_an_admin_too() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, ADMIN)?;
    let uri = few(&f, &app).await?;
    let id = uri.rsplit('/').next().unwrap_or_default();
    let there = format!("/api/v1/w/{}/alerts", WorkspaceId::from_uuid(f.other_ws));
    let crossed = format!("{there}/{id}");
    for reply in [
        get(&app, &crossed).await?,
        get(&app, &format!("{crossed}/export")).await?,
        get(&app, &format!("{crossed}/evaluations")).await?,
        patch(&app, &crossed, json!({"enabled": false}), "\"1\"").await?,
        send(&app, "POST", &format!("{crossed}:evaluate"), None, None).await?,
        send(&app, "DELETE", &crossed, None, None).await?,
    ] {
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert_eq!(reply.class(), "KRISHIV_ALERT_NOT_FOUND");
    }
    assert_eq!(get(&app, &there).await?.body["items"], json!([]));
    let kept = get(&app, &uri).await?;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.etag.as_deref(), Some("\"1\""));
    Ok(())
}
