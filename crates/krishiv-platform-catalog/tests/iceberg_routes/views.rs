// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Views over the Iceberg REST routes: what each route answers and records, the names that views share with tables, and
//! which changes only a view's owner makes.

use krishiv_platform_catalog::trash::Trash;

use super::*;

fn version(id: i64, sql: &str, namespace: &str) -> Value {
    json!({"version-id": id, "timestamp-ms": 5, "schema-id": 0, "summary": {"engine-name": "spark"},
           "representations": [{"type": "sql", "sql": sql, "dialect": "spark"}],
           "default-namespace": [namespace]})
}

/// The body that creates the view `name`.
pub(super) fn new_view(name: &str) -> Value {
    json!({"name": name,
           "schema": {"type": "struct", "schema-id": 0, "fields": [
               {"id": 1, "name": "a", "required": false, "type": "int"}]},
           "view-version": version(1, "SELECT 1 AS a", "n"),
           "properties": {}})
}

fn updates(updates: &Value) -> Option<Value> {
    Some(json!({"requirements": [], "updates": updates}))
}

/// Puts a text and its namespace in force.
fn text(sql: &str, namespace: &str) -> Option<Value> {
    updates(&json!([
        {"action": "add-view-version", "view-version": version(9, sql, namespace)},
        {"action": "set-current-view-version", "view-version-id": -1},
    ]))
}

fn set(key: &str, value: &str) -> Option<Value> {
    updates(&json!([{"action": "set-properties", "updates": {key: value}}]))
}

fn rename(from: (&str, &str), to: (&str, &str)) -> Option<Value> {
    Some(json!({"source": {"namespace": [from.0], "name": from.1},
                "destination": {"namespace": [to.0], "name": to.1}}))
}

fn holding(verbs: Vec<Verb>) -> Fixed {
    Fixed {
        verbs,
        ..Fixed::default()
    }
}

/// The catalog of [`Creates`] with the namespaces `n` and `d`, and the caller's view `n.v`.
struct Views {
    c: Creates,
}

impl Views {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let v = Self {
            c: Creates::new().await?,
        };
        v.ok(Method::POST, "", Some(json!({"namespace": ["d"]})))
            .await?;
        v.ok(Method::POST, "/n/views", Some(new_view("v"))).await?;
        Ok(v)
    }

    fn uri(&self, tail: &str) -> String {
        format!("/iceberg/v1/{}{tail}", self.c.w.prefix())
    }

    /// Sends the call to `tail` under the prefix, as the caller who holds `verbs`.
    async fn holding(
        &self,
        verbs: Vec<Verb>,
        method: Method,
        tail: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let app = self.c.app(holding(verbs), &self.c.memory);
        call(&app, method, &self.uri(tail), body).await
    }

    /// Sends the call to `tail` under `/namespaces`, with every verb.
    async fn send(
        &self,
        method: Method,
        tail: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let tail = format!("/namespaces{tail}");
        self.holding(all_verbs(), method, &tail, body).await
    }

    async fn ok(
        &self,
        method: Method,
        tail: &str,
        body: Option<Value>,
    ) -> Result<Value, Box<dyn Error>> {
        let (status, answer) = self.send(method.clone(), tail, body).await?;
        assert_eq!(status, StatusCode::OK, "{method} {tail}: {answer}");
        Ok(answer)
    }

    /// Replaces `n.v` as another person, who holds every verb on it and does not own it.
    async fn other(&self, body: Option<Value>) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let w = &self.c.w;
        let mut state = w.state(holding(all_verbs()));
        state.commits = Arc::new(self.c.memory.clone());
        let app = router(state).layer(Extension(Caller {
            principal_id: Uuid::new_v4(),
            ..w.caller.clone()
        }));
        call(&app, Method::POST, &self.uri("/namespaces/n/views/v"), body).await
    }

    async fn rename(
        &self,
        from: (&str, &str),
        to: (&str, &str),
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let body = rename(from, to);
        self.holding(all_verbs(), Method::POST, "/views/rename", body)
            .await
    }

    async fn names(&self, tail: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let body = self.ok(Method::GET, tail, None).await?;
        let ids = body["identifiers"].as_array().ok_or("no identifiers")?;
        Ok(ids
            .iter()
            .filter_map(|i| i["name"].as_str().map(str::to_owned))
            .collect())
    }
}

fn current_sql(body: &Value) -> Option<&str> {
    let metadata = &body["metadata"];
    let current = &metadata["current-version-id"];
    let versions = metadata["versions"].as_array()?;
    let version = versions.iter().find(|v| v["version-id"] == *current)?;
    version["representations"][0]["sql"].as_str()
}

#[tokio::test]
async fn a_view_is_made_loaded_replaced_renamed_and_dropped() -> TestResult {
    let v = Views::new().await?;
    let made = v.ok(Method::GET, "/n/views/V", None).await?;
    assert_eq!(current_sql(&made), Some("SELECT 1 AS a"));
    assert_eq!(made["metadata"]["format-version"], 1);
    let folder = made["metadata"]["location"].as_str().ok_or("no location")?;
    let w = &v.c.w;
    let base = format!("s3://root/o/{}/w/{}/c/{}/v/", w.org, w.ws, w.catalog);
    assert!(folder.starts_with(&base), "{folder}");
    let first = made["metadata-location"].as_str().ok_or("no name")?;
    assert!(first.starts_with(&format!("{folder}/metadata/")), "{first}");

    let (status, _) = v.send(Method::HEAD, "/n/views/v", None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let replaced = v
        .ok(Method::POST, "/n/views/v", text("SELECT 2 AS a", "n"))
        .await?;
    assert_eq!(current_sql(&replaced), Some("SELECT 2 AS a"));
    assert_eq!(
        replaced["metadata"]["view-uuid"],
        made["metadata"]["view-uuid"]
    );
    assert_ne!(replaced["metadata-location"], made["metadata-location"]);
    let loaded = v.ok(Method::GET, "/n/views/v", None).await?;
    assert_eq!(loaded, replaced);
    let commented = v
        .ok(Method::POST, "/n/views/v", set("comment", "x"))
        .await?;
    assert_ne!(commented["metadata-location"], loaded["metadata-location"]);

    let (status, body) = v.rename(("n", "v"), ("d", "V2")).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(v.names("/n/views").await?.is_empty());
    assert_eq!(v.names("/d/views").await?, ["V2"]);
    // A rename changes nothing in the metadata.
    let moved = v.ok(Method::GET, "/d/views/v2", None).await?;
    assert_eq!(moved, commented);
    let (status, _) = v.send(Method::DELETE, "/d/views/v2", None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = v.send(Method::GET, "/d/views/v2", None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchViewException")
    );

    let (records, events) = v.c.w.traces().await?;
    let views: Vec<&String> = records.iter().filter(|r| r.contains(" view ")).collect();
    assert_eq!(
        views,
        [
            r#"object.create allowed view Acme.n.v {"security": "definer"}"#,
            r#"object.update allowed view Acme.n.v {"security": "definer"}"#,
            r#"object.update allowed view Acme.n.v {"security": "definer"}"#,
            r#"object.rename allowed view Acme.n.v {"new_name": "Acme.d.V2"}"#,
            r#"object.drop allowed view Acme.d.V2 {"in_trash": "true"}"#,
        ]
    );
    let of_view: Vec<(&str, i64)> = events
        .iter()
        .filter(|(t, _, _)| t.starts_with("object."))
        .map(|(t, seq, _)| (t.as_str(), *seq))
        .skip_while(|(t, _)| *t != "object.renamed")
        .collect();
    assert_eq!(of_view, [("object.renamed", 4), ("object.dropped", 5)]);
    // The text is in neither the audit log nor the events.
    assert!(!format!("{records:?}{events:?}").contains("SELECT"));
    Ok(())
}

#[tokio::test]
async fn an_undropped_view_keeps_its_metadata() -> TestResult {
    let v = Views::new().await?;
    let made = v.ok(Method::GET, "/n/views/v", None).await?;
    let w = &v.c.w;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM objects WHERE kind = 'view'")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let (status, _) = v.send(Method::DELETE, "/n/views/v", None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The name is free while the view is in the trash.
    v.ok(Method::POST, "/n/views", Some(new_view("v"))).await?;
    let (status, _) = v.rename(("n", "v"), ("n", "w")).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    Trash::default()
        .undrop_object(&mut tx, id, None, Timestamp::now())
        .await?;
    tx.commit().await?;
    assert_eq!(v.ok(Method::GET, "/n/views/v", None).await?, made);
    Ok(())
}

/// A row that these routes did not make has no metadata: it is listed, and its load is a `404`.
#[tokio::test]
async fn a_view_without_metadata_is_listed_and_not_loaded() -> TestResult {
    let v = Views::new().await?;
    let w = &v.c.w;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE views SET metadata = NULL")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(v.names("/n/views").await?, ["v"]);
    for (method, body) in [(Method::GET, None), (Method::POST, set("k", "v"))] {
        let (status, body) = v.send(method, "/n/views/v", body).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::NOT_FOUND, "NoSuchViewException")
        );
    }
    Ok(())
}

#[tokio::test]
async fn views_and_tables_share_their_names_and_not_their_routes() -> TestResult {
    let v = Views::new().await?;
    v.ok(Method::POST, "/n/tables", Some(new_table("t")))
        .await?;
    let taken = (StatusCode::CONFLICT, "AlreadyExistsException");
    for (tail, body) in [
        ("/n/views", new_view("T")),
        ("/n/views", new_view("v")),
        ("/n/tables", new_table("V")),
    ] {
        let (status, body) = v.send(Method::POST, tail, Some(body)).await?;
        assert_eq!((status, kind(&body)), taken, "{tail}");
    }
    let (status, body) = v.rename(("n", "v"), ("n", "t")).await?;
    assert_eq!((status, kind(&body)), taken);
    let (status, body) = v
        .holding(
            all_verbs(),
            Method::POST,
            "/tables/rename",
            rename(("n", "t"), ("n", "v")),
        )
        .await?;
    assert_eq!((status, kind(&body)), taken);

    assert_eq!(v.names("/n/tables").await?, ["t"]);
    assert_eq!(v.names("/n/views").await?, ["v"]);
    let (status, body) = v.send(Method::GET, "/n/tables/v", None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchTableException")
    );
    for method in [Method::GET, Method::DELETE] {
        let (status, body) = v.send(method, "/n/views/t", None).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::NOT_FOUND, "NoSuchViewException")
        );
    }
    let (status, _) = v.send(Method::HEAD, "/n/views/t", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn views_are_listed_in_pages() -> TestResult {
    let v = Views::new().await?;
    for name in ["a", "b"] {
        v.ok(Method::POST, "/n/views", Some(new_view(name))).await?;
    }
    let page = v.ok(Method::GET, "/n/views?pageSize=2", None).await?;
    assert_eq!(
        page["identifiers"][1],
        json!({"namespace": ["n"], "name": "b"})
    );
    let token = page["next-page-token"].as_str().ok_or("no token")?;
    let tail = format!("/n/views?pageSize=2&pageToken={token}");
    assert_eq!(v.names(&tail).await?, ["v"]);
    // A hidden view is in no list.
    let gate = Fixed {
        verbs: all_verbs(),
        hidden: ["a".to_owned()].into(),
        ..Fixed::default()
    };
    let app = v.c.app(gate, &v.c.memory);
    let (_, body) = call(&app, Method::GET, &v.uri("/namespaces/n/views"), None).await?;
    assert_eq!(body["identifiers"].as_array().map(Vec::len), Some(2));
    Ok(())
}

#[tokio::test]
async fn each_view_route_needs_its_verb_and_records_its_refusal() -> TestResult {
    let v = Views::new().await?;
    let cases = [
        (
            Verb::Create(Kind::View),
            Method::POST,
            "/namespaces/n/views",
            Some(new_view("x")),
            "object.create denied schema Acme.n CREATE VIEW",
        ),
        (
            Verb::Read,
            Method::GET,
            "/namespaces/n/views/v",
            None,
            "view.read denied view Acme.n.v READ",
        ),
        (
            Verb::Manage,
            Method::POST,
            "/namespaces/n/views/v",
            set("k", "v"),
            "object.update denied view Acme.n.v MANAGE",
        ),
        (
            Verb::Manage,
            Method::DELETE,
            "/namespaces/n/views/v",
            None,
            "object.drop denied view Acme.n.v MANAGE",
        ),
        (
            Verb::Manage,
            Method::POST,
            "/views/rename",
            rename(("n", "v"), ("d", "v")),
            "object.rename denied view Acme.n.v MANAGE",
        ),
        (
            Verb::Create(Kind::View),
            Method::POST,
            "/views/rename",
            rename(("n", "v"), ("d", "v")),
            "object.rename denied schema Acme.d CREATE VIEW",
        ),
    ];
    for (verb, method, tail, body, record) in cases {
        let (status, answer) = v.holding(all_but(verb), method, tail, body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::FORBIDDEN, "ForbiddenException"),
            "{tail}"
        );
        let (records, _) = v.c.w.traces().await?;
        assert_eq!(records.last().map(String::as_str), Some(record));
    }
    assert_eq!(v.names("/n/views").await?, ["v"]);
    Ok(())
}

/// A `MANAGE` holder who does not own a definer view changes neither its text nor whose rights it runs with, by any
/// route to them; the other properties are open to them.
#[tokio::test]
async fn only_the_owner_changes_what_a_definer_view_does() -> TestResult {
    let v = Views::new().await?;
    let made = v
        .ok(Method::POST, "/n/views/v", text("SELECT 2 AS a", "n"))
        .await?;
    let old = &made["metadata"]["versions"][0]["version-id"];
    assert_ne!(*old, made["metadata"]["current-version-id"]);
    let refused = [
        ("text", text("SELECT 3 AS a", "n")),
        (
            "rollback",
            updates(&json!([{"action": "set-current-view-version", "view-version-id": old}])),
        ),
        ("namespace", text("SELECT 2 AS a", "d")),
        ("invoker", set("security", "invoker")),
        (
            "with another property",
            updates(&json!([
                {"action": "set-properties", "updates": {"comment": "x", "security": "invoker"}},
            ])),
        ),
    ];
    for (what, body) in refused {
        let (status, answer) = v.other(body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::FORBIDDEN, "ForbiddenException"),
            "{what}"
        );
        let (records, _) = v.c.w.traces().await?;
        assert_eq!(
            records.last().map(String::as_str),
            Some("object.update denied view Acme.n.v MANAGE"),
            "{what}"
        );
    }
    assert_eq!(v.ok(Method::GET, "/n/views/v", None).await?, made);
    let (status, body) = v.other(set("comment", "x")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata"]["properties"]["comment"], "x");
    Ok(())
}

/// The text of an invoker view runs with its reader's rights, so a `MANAGE` holder changes it; giving it the owner's
/// rights stays with the owner, also by removing the property.
#[tokio::test]
async fn a_manage_holder_changes_an_invoker_view_but_not_its_security() -> TestResult {
    let v = Views::new().await?;
    v.ok(Method::POST, "/n/views/v", set("security", "invoker"))
        .await?;
    let (status, body) = v.other(text("SELECT 2 AS a", "d")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(current_sql(&body), Some("SELECT 2 AS a"));
    for body in [
        set("security", "definer"),
        updates(&json!([{"action": "remove-properties", "removals": ["security"]}])),
    ] {
        let (status, answer) = v.other(body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::FORBIDDEN, "ForbiddenException")
        );
    }
    let loaded = v.ok(Method::GET, "/n/views/v", None).await?;
    assert_eq!(loaded["metadata"]["properties"]["security"], "invoker");
    Ok(())
}

#[tokio::test]
async fn a_replace_of_a_view_that_changed_is_a_conflict() -> TestResult {
    let v = Views::new().await?;
    let body = |sql: &str| {
        updates(&json!([
            {"action": "add-view-version", "view-version": version(2, sql, "n")},
            {"action": "set-current-view-version", "view-version-id": 2},
        ]))
    };
    let (one, two) = tokio::join!(
        v.send(Method::POST, "/n/views/v", body("SELECT 2 AS a")),
        v.send(Method::POST, "/n/views/v", body("SELECT 3 AS a")),
    );
    let (one, two) = (one?, two?);
    let (won, lost) = if one.0 == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(won.0, StatusCode::OK, "{}", won.1);
    assert_eq!(
        (lost.0, kind(&lost.1)),
        (StatusCode::CONFLICT, "CommitFailedException")
    );
    assert_eq!(v.ok(Method::GET, "/n/views/v", None).await?, won.1);
    // The view was dropped and made again since the client read it.
    let other = Some(json!({
        "requirements": [{"type": "assert-view-uuid", "uuid": Uuid::new_v4()}],
        "updates": [{"action": "set-properties", "updates": {"k": "v"}}]}));
    let (status, body) = v.send(Method::POST, "/n/views/v", other).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException")
    );
    Ok(())
}

#[tokio::test]
async fn a_request_outside_the_specification_or_the_bounds_is_refused() -> TestResult {
    let v = Views::new().await?;
    let made = v.ok(Method::GET, "/n/views/v", None).await?;
    let mut two_texts = version(2, "SELECT 2", "n");
    two_texts["representations"] = json!([
        {"type": "sql", "sql": "SELECT 2", "dialect": "spark"},
        {"type": "sql", "sql": "SELECT 3", "dialect": "SPARK"}]);
    let long = "x".repeat(256 * 1024 + 1);
    let replaces = [
        json!([{"action": "set-everything"}]),
        json!([{"action": "assign-uuid", "uuid": Uuid::new_v4()}]),
        json!([{"action": "set-location", "location": "s3://root/elsewhere"}]),
        json!([{"action": "set-current-view-version", "view-version-id": 7}]),
        json!([{"action": "add-view-version", "view-version": two_texts}]),
        json!([{"action": "add-view-version", "view-version": version(2, &long, "n")}]),
        json!([{"action": "set-properties", "updates": {"security": "root"}}]),
    ];
    for body in replaces {
        let (status, answer) = v.send(Method::POST, "/n/views/v", updates(&body)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    let mut elsewhere = new_view("x");
    elsewhere["location"] = json!("s3://root/elsewhere");
    let mut no_text = new_view("x");
    no_text["view-version"]["representations"] = json!([]);
    for body in [elsewhere, no_text] {
        let (status, answer) = v.send(Method::POST, "/n/views", Some(body)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    assert_eq!(v.ok(Method::GET, "/n/views/v", None).await?, made);
    assert_eq!(v.names("/n/views").await?, ["v"]);
    Ok(())
}

/// A view may have no text for our engine: it is stored and shown as it is.
#[tokio::test]
async fn a_view_of_another_dialect_is_kept() -> TestResult {
    let v = Views::new().await?;
    let mut trino = new_view("x");
    trino["view-version"]["representations"][0]["dialect"] = json!("trino");
    v.ok(Method::POST, "/n/views", Some(trino)).await?;
    let body = v.ok(Method::GET, "/n/views/x", None).await?;
    assert_eq!(
        body["metadata"]["versions"][0]["representations"][0]["dialect"],
        "trino"
    );
    Ok(())
}
