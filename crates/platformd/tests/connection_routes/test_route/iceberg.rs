// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A catalog that speaks the Iceberg REST protocol as a foreign catalog: what its tasks tell the data plane, a listing
//! of names only, and a table that is read when somebody who may read it opens it.

use super::*;

const URI: &str = "https://lake.example.com/catalog";

/// A listing as the data plane reads it: names, and no columns.
fn names_only() -> Value {
    json!([
        {"name": "sales.eu", "tables": [
            {"name": "orders", "kind": "table"},
            {"name": "late", "kind": "view"},
        ]},
        {"name": "pg_lake", "tables": [{"name": "t", "kind": "table"}]},
    ])
}

/// What reading the table `name` of `schema` tells.
fn opened(schema: &str, name: &str) -> Value {
    json!([{"name": schema, "tables": [{
        "name": name, "kind": "table", "comment": "of the shop", "primary_key": ["id"],
        "columns": [
            {"name": "id", "data_type": "long", "nullable": false, "comment": "the key"},
            {"name": "zebra_total", "data_type": "decimal(10, 2)", "nullable": true},
        ],
    }]}])
}

fn names(answer: &Answer) -> Vec<&str> {
    let items = answer.body["items"].as_array();
    let items = items.into_iter().flatten();
    items.filter_map(|item| item["name"].as_str()).collect()
}

/// A [`Bench`] with a connection to a catalog in place of one to a database.
struct Lake {
    b: Bench,
    /// The foreign catalog `lake` of `maker`.
    path: String,
}

async fn connected() -> Result<Bench, Box<dyn Error>> {
    let mut b = bench().await?;
    let body = json!({
        "name": "lake", "kind": "iceberg_rest", "options": {"uri": URI, "warehouse": "shop"},
        "secret_refs": {"credential": "main.sales.live"},
    });
    let made = b.w.send(b.w.maker, "POST", "connections", None, Some(body));
    let made = made.await?;
    assert_eq!(made.status, 201, "{}", made.body);
    b.path = path_of(&made.body)?;
    b.w.let_register().await?;
    Ok(b)
}

/// The body that registers the connection at `path`.
fn registers(path: &str, options: &Value) -> Value {
    json!({
        "name": "lake", "kind": "foreign", "options": options,
        "connection": path.rsplit('/').next(),
    })
}

async fn lake(options: Value) -> Result<Lake, Box<dyn Error>> {
    let b = connected().await?;
    let body = registers(&b.path, &options);
    let made = b.w.send(b.w.maker, "POST", "catalogs", None, Some(body));
    let made = made.await?;
    assert_eq!(made.status, 201, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("no id")?;
    let path = format!("catalogs/{id}");
    Ok(Lake { b, path })
}

impl Lake {
    /// The task of `kind` that waits next.
    async fn task(&self, kind: &str) -> Result<Uuid, Box<dyn Error>> {
        for _ in 0..500 {
            let (status, body) = self
                .b
                .call("tasks:claim", &json!({"instance": ONE}))
                .await?;
            if status == StatusCode::OK {
                assert_eq!((&body["kind"], &body["connector"]), {
                    (&json!(kind), &json!("iceberg_rest"))
                });
                return operation_of(&body["task"]);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!("no {kind} waits").into())
    }

    async fn told(&self, task: Uuid, more: Value) -> Result<StatusCode, Box<dyn Error>> {
        let mut body = json!({"instance": ONE});
        if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
            body.extend(more.clone());
        }
        let path = format!("tasks/{}:listing", OperationId::from_uuid(task));
        Ok(self.b.call(&path, &body).await?.0)
    }

    /// Takes the next task of `kind`, tells `more` and answers what the data plane was given for it.
    async fn serve(&self, kind: &str, more: Value) -> Result<Value, Box<dyn Error>> {
        let task = self.task(kind).await?;
        let (status, target) = self.b.resolve(task, ONE).await?;
        assert_eq!(status, StatusCode::OK, "{target}");
        assert_eq!(self.told(task, more).await?, StatusCode::NO_CONTENT);
        Ok(target)
    }

    /// Lists the names as `maker`.
    async fn listed(&self) -> Result<Answer, Box<dyn Error>> {
        let schemas = format!("{}/schemas", self.path);
        let (read, served) = tokio::join!(
            self.b.w.get(self.b.w.maker, &schemas),
            self.serve("listing", json!({"schemas": names_only()})),
        );
        served?;
        read
    }

    async fn tasks(&self, kind: &str) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.b.w.db.connect_admin().await?;
        let count = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
        let count = sqlx::query_scalar(count).bind(kind);
        Ok(count.fetch_one(&mut admin).await?)
    }

    fn orders(&self) -> String {
        format!("{}/schemas/sales.eu/tables/orders", self.path)
    }

    /// `other` may use the catalog, and has `verbs` on the table `orders`.
    async fn let_other(&self, verbs: &[&str]) -> TestResult {
        let (w, id) = (&self.b.w, catalog_id(&self.path)?);
        for (object, verbs) in [
            (format!("foreign_catalog/{id}"), &["USE"][..]),
            (format!("table/{id}/sales.eu/orders"), verbs),
        ] {
            let given = w.give(w.maker, &object, verbs).await?;
            assert!(given.status < 300, "{object}: {}", given.body);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_catalog_has_no_database_to_name() -> TestResult {
    let b = connected().await?;
    let named = registers(&b.path, &json!({"database": "shop"}));
    let made = b.w.send(b.w.maker, "POST", "catalogs", None, Some(named));
    let made = made.await?;
    assert_eq!(made.status, 400, "{}", made.body);
    let details = &made.body["error"]["details"];
    assert_eq!(details[0]["field"], "options.database", "{}", made.body);

    let shown = b.w.get(b.w.maker, &b.path).await?;
    assert_eq!(shown.body["options"]["uri"], URI, "{}", shown.body);
    Ok(())
}

#[tokio::test]
async fn a_test_of_a_catalog_is_told_where_it_is_and_what_it_may_not_reach() -> TestResult {
    let l = lake(json!({})).await?;
    let test = l.b.begun().await?;
    let task = l.task("test").await?;
    assert_eq!(task, test);
    let (status, target) = l.b.resolve(task, ONE).await?;
    assert_eq!(status, StatusCode::OK, "{target}");
    assert_eq!(target["uri"], URI);
    assert_eq!(target["warehouse"], "shop");
    assert_eq!(target["auth"], "bearer");
    assert_eq!(target["credential"], MARK);
    assert_eq!(target["refuse"], json!(["192.0.2.7"]));
    for absent in [
        "host",
        "password",
        "token_uri",
        "client_id",
        "schemas",
        "table",
    ] {
        assert!(target.get(absent).is_none(), "{absent}");
    }
    // The checks of a database are not those of a catalog.
    assert_eq!(
        l.b.finish(task, ONE, all_passed()).await?,
        StatusCode::BAD_REQUEST
    );
    let checks = ["reach", "tls", "login", "catalog"];
    let checks = checks.map(|name| json!({"name": name, "result": "passed"}));
    assert_eq!(
        l.b.finish(task, ONE, json!(checks)).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(l.b.operation(test).await?.0, "succeeded");
    Ok(())
}

#[tokio::test]
async fn a_listing_of_names_shows_every_namespace() -> TestResult {
    let l = lake(json!({})).await?;
    let (w, schemas) = (&l.b.w, format!("{}/schemas", l.path));
    let (read, target) = tokio::join!(
        w.get(w.maker, &schemas),
        l.serve("listing", json!({"schemas": names_only()})),
    );
    let target = target?;
    assert!(target.get("schemas").is_none() && target.get("table").is_none());
    // A name that a database keeps for itself is an ordinary one here.
    assert_eq!(names(&read?), ["pg_lake", "sales.eu"]);

    let tables = w
        .get(w.maker, &format!("{schemas}/sales.eu/tables"))
        .await?;
    assert_eq!(names(&tables), ["late", "orders"], "{}", tables.body);
    assert_eq!(tables.body["items"][0]["kind"], "view");
    assert_eq!(tables.body["items"][1]["estimated_rows"], Value::Null);
    assert!(tables.body["items"][1].get("columns").is_none());
    // Lists alone open no table.
    assert_eq!(l.tasks("table").await?, 0);
    Ok(())
}

/// Each namespace costs a request of its own, so the data plane is told which ones the catalog shows, and a change of
/// them is read anew.
#[tokio::test]
async fn only_the_schemas_that_are_shown_are_asked_for() -> TestResult {
    let l = lake(json!({"schemas": ["sales.eu"]})).await?;
    let (w, schemas) = (&l.b.w, format!("{}/schemas", l.path));
    let (read, target) = tokio::join!(
        w.get(w.maker, &schemas),
        l.serve("listing", json!({"schemas": names_only()})),
    );
    assert_eq!(target?["schemas"], json!(["sales.eu"]));
    // What was told beside them is not shown either.
    assert_eq!(names(&read?), ["sales.eu"]);

    let more = json!({"options": {"schemas": ["sales.eu", "pg_lake"]}});
    let changed = w.patch(w.maker, &l.path, more).await?;
    assert_eq!(changed.status, 200, "{}", changed.body);
    let (read, target) = tokio::join!(
        w.get(w.maker, &schemas),
        l.serve("listing", json!({"schemas": names_only()})),
    );
    let told = target?;
    assert_eq!(told["schemas"].as_array().map(Vec::len), Some(2), "{told}");
    assert_eq!(names(&read?), ["pg_lake", "sales.eu"]);
    assert_eq!(l.tasks("listing").await?, 2);
    Ok(())
}

#[tokio::test]
async fn a_table_is_read_once_for_everyone_who_opens_it() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    l.let_other(&["READ"]).await?;
    let (w, orders) = (&l.b.w, l.orders());
    let report = json!({"schemas": opened("sales.eu", "orders")});
    let (mine, theirs, target) = tokio::join!(
        w.get(w.maker, &orders),
        w.get(w.other, &orders),
        l.serve("table", report),
    );
    let target = target?;
    assert_eq!(
        target["table"],
        json!({"schema": "sales.eu", "name": "orders", "view": false})
    );
    assert_eq!(target["credential"], MARK);
    for answer in [mine?, theirs?, w.get(w.maker, &orders).await?] {
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert_eq!(answer.body["comment"], "of the shop");
        assert_eq!(answer.body["has_primary_key"], true);
        assert_eq!(answer.body["columns"][0]["key_position"], 1);
        assert_eq!(answer.body["columns"][1]["type"], "decimal(10, 2)");
    }
    assert_eq!(l.tasks("table").await?, 1);

    // After a refresh it is another table, perhaps.
    let refresh = format!("{}:refresh", l.path);
    let fresh = w.send(w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(fresh.body["refreshed"], true, "{}", fresh.body);
    let serve = async {
        l.serve("listing", json!({"schemas": names_only()})).await?;
        let report = json!({"schemas": opened("sales.eu", "orders")});
        l.serve("table", report).await
    };
    let (again, served) = tokio::join!(w.get(w.maker, &orders), serve);
    served?;
    assert_eq!(again?.status, 200);
    assert_eq!(l.tasks("table").await?, 2);
    Ok(())
}

/// The columns are of whoever has `READ`. Nobody else makes the platform ask for them.
#[tokio::test]
async fn who_may_not_read_a_table_does_not_open_it() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    l.let_other(&["WRITE"]).await?;
    let w = &l.b.w;
    let seen = w.get(w.other, &l.orders()).await?;
    assert_eq!(seen.status, 200, "{}", seen.body);
    assert!(seen.body.get("columns").is_none(), "{}", seen.body);
    let hidden = format!("{}/schemas/sales.eu/tables/late", l.path);
    assert_eq!(w.get(w.other, &hidden).await?.status, 404);
    assert_eq!(l.tasks("table").await?, 0);
    Ok(())
}

/// The read of a table takes a while. Who lost the right meanwhile gets nothing of it.
#[tokio::test]
async fn a_right_that_is_gone_after_the_wait_counts() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    l.let_other(&["READ"]).await?;
    let (w, orders) = (&l.b.w, l.orders());
    let work = async {
        let task = l.task("table").await?;
        assert_eq!(l.b.resolve(task, ONE).await?.0, StatusCode::OK);
        let gone = "DELETE FROM grants WHERE grantee_id = $1 AND verb = 'READ'";
        l.b.edit(gone, w.other).await?;
        let report = json!({"schemas": opened("sales.eu", "orders")});
        assert_eq!(l.told(task, report).await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(w.get(w.other, &orders), work);
    worked?;
    let read = read?;
    assert_eq!(read.status, 404, "{}", read.body);
    assert!(!read.body.to_string().contains("zebra"), "{}", read.body);
    Ok(())
}

#[tokio::test]
async fn a_report_of_another_table_is_refused() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    let (w, orders) = (&l.b.w, l.orders());
    let work = async {
        let task = l.task("table").await?;
        // Nothing can be told of it before its secret was given out.
        let right = json!({"schemas": opened("sales.eu", "orders")});
        assert_eq!(l.told(task, right.clone()).await?, StatusCode::CONFLICT);
        assert_eq!(l.b.resolve(task, ONE).await?.0, StatusCode::OK);
        for wrong in [
            opened("sales.eu", "late"),
            opened("sales", "orders"),
            json!([]),
            json!([{"name": "sales.eu", "tables": [{"name": "orders", "kind": "table"}]}]),
        ] {
            let status = l.told(task, json!({"schemas": wrong.clone()})).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}");
        }
        assert_eq!(l.told(task, right).await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(w.get(w.maker, &orders), work);
    worked?;
    let read = read?;
    assert_eq!(read.status, 200, "{}", read.body);
    Ok(())
}

#[tokio::test]
async fn a_table_that_cannot_be_read_says_why_and_the_list_stays() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    let (w, orders) = (&l.b.w, l.orders());
    let (read, served) = tokio::join!(
        w.get(w.maker, &orders),
        l.serve("table", json!({"reason": "table_missing"})),
    );
    served?;
    let read = read?;
    assert_eq!(code(&read), (503, "unavailable"), "{}", read.body);
    let message = "The catalog has no such table any more.";
    assert_eq!(read.body["error"]["message"], message);
    // A page that asks again at once does not sign in again.
    let again = w.get(w.maker, &orders).await?;
    assert_eq!(again.body["error"]["message"], message);
    assert_eq!(l.tasks("table").await?, 1);

    let tables = format!("{}/schemas/sales.eu/tables", l.path);
    assert_eq!(w.get(w.maker, &tables).await?.status, 200);
    assert_eq!(l.tasks("listing").await?, 1);
    Ok(())
}

/// A table that was read from before a refresh is told to nobody.
#[tokio::test]
async fn a_refresh_during_the_read_of_a_table_is_not_answered_with_the_older_one() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    let (w, orders) = (&l.b.w, l.orders());
    let work = async {
        let task = l.task("table").await?;
        assert_eq!(l.b.resolve(task, ONE).await?.0, StatusCode::OK);
        let refresh = format!("{}:refresh", l.path);
        let fresh = w.send(w.maker, "POST", &refresh, None, None).await?;
        assert_eq!(fresh.body["refreshed"], true, "{}", fresh.body);
        let report = json!({"schemas": opened("sales.eu", "orders")});
        assert_eq!(l.told(task, report).await?, StatusCode::NO_CONTENT);
        // The caller's rights are asked again over the catalog as it is now.
        l.serve("listing", json!({"schemas": []})).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(w.get(w.maker, &orders), work);
    worked?;
    let read = read?;
    assert_eq!(read.status, 404, "{}", read.body);
    Ok(())
}

#[tokio::test]
async fn another_workspace_opens_no_table() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    let ws = WorkspaceId::from_uuid(Uuid::new_v4());
    let path = format!("/api/v1/w/{ws}/{}", l.orders());
    let request = Request::get(path).body(Body::empty())?;
    let answer = l.b.w.app(l.b.w.maker)?.oneshot(request).await?;
    assert_eq!(answer.status(), StatusCode::NOT_FOUND);
    assert_eq!(l.tasks("table").await?, 0);
    Ok(())
}

/// Neither the credential nor a name that was listed or read is in any table of the platform's own.
#[tokio::test]
async fn nothing_of_the_catalog_is_stored() -> TestResult {
    let l = lake(json!({})).await?;
    l.listed().await?;
    let (w, orders) = (&l.b.w, l.orders());
    let report = json!({"schemas": opened("sales.eu", "orders")});
    let (read, served) = tokio::join!(w.get(w.maker, &orders), l.serve("table", report));
    served?;
    assert_eq!(read?.status, 200);

    let mut admin = w.db.connect_admin().await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables \
         WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
    )
    .fetch_all(&mut admin)
    .await?;
    // The search finds what is stored: the connection's address is.
    let mut found = 0;
    for table in &tables {
        for text in ["sales.eu", "pg_lake", "zebra", MARK, URI] {
            let holds = format!(
                "SELECT count(*) FROM {table} AS held WHERE strpos(held::text, '{text}') > 0"
            );
            let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(holds))
                .fetch_one(&mut admin)
                .await?;
            if text == URI {
                found += rows;
            } else {
                assert_eq!(rows, 0, "{table} holds {text}");
            }
        }
    }
    assert!(found > 0);
    Ok(())
}
