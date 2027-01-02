// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a foreign catalog's schemas and tables answer: one read of the database for everyone who waits, an answer cut
//! to each caller's grants, a failure in words, and who has the connection's sessions.

use super::*;

/// The report of a database with a few schemas, one of which holds more tables than were listed.
pub(super) fn database() -> Value {
    let table = |name: &str| {
        json!({
            "name": name, "kind": "table", "comment": "of the shop", "estimated_rows": 12,
            "primary_key": ["id"],
            "columns": [
                {"name": "total", "data_type": "numeric(10,2)", "nullable": true},
                {"name": "id", "data_type": "bigint", "nullable": false, "comment": "the key"},
            ],
        })
    };
    let view = json!({"name": "late", "kind": "view", "columns": []});
    json!([
        {"name": "public", "truncated": true, "tables": [table("orders"), view, table("Orders")]},
        {"name": "a_b", "tables": [table("t")]},
        {"name": "axb", "tables": [table("t")]},
        {"name": "x/y%2Fz", "tables": [table("a\"b.c")]},
    ])
}

fn names(answer: &Answer) -> Vec<&str> {
    let items = answer.body["items"].as_array();
    let items = items.into_iter().flatten();
    items.filter_map(|item| item["name"].as_str()).collect()
}

impl Bench {
    /// The catalog `crm` of `maker` over the connection.
    pub(super) async fn foreign(&self, more: Value) -> Result<String, Box<dyn Error>> {
        self.w.let_register().await?;
        let made = self.w.register(self.w.maker, &self.path, "crm", more);
        let made = made.await?;
        assert_eq!(made.status, 201, "{}", made.body);
        let id = made.body["id"].as_str().ok_or("no id")?;
        Ok(format!("catalogs/{id}"))
    }

    /// The listing that `instance` gets, once one waits.
    async fn listing(&self, instance: &str) -> Result<Uuid, Box<dyn Error>> {
        for _ in 0..500 {
            let asked = json!({"instance": instance});
            let (status, body) = self.call("tasks:claim", &asked).await?;
            if status == StatusCode::OK {
                assert_eq!(body["kind"], "listing");
                return operation_of(&body["task"]);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("no listing waits".into())
    }

    /// Reports `body` with the receipt of the task, if its password was given out by now.
    async fn report(&self, task: Uuid, mut body: Value) -> Result<StatusCode, Box<dyn Error>> {
        let receipt = {
            let receipts = self.receipts.lock().map_err(|e| e.to_string())?;
            receipts.get(&task).cloned()
        };
        if let Some(receipt) = receipt {
            body["receipt"] = receipt;
        }
        self.report_as_is(task, body).await
    }

    async fn report_as_is(&self, task: Uuid, body: Value) -> Result<StatusCode, Box<dyn Error>> {
        let path = format!("tasks/{}:listing", OperationId::from_uuid(task));
        Ok(self.call(&path, &body).await?.0)
    }

    /// Reads the database as the data plane does and tells `schemas`.
    pub(super) async fn serve(&self, schemas: Value) -> TestResult {
        let task = self.listing(ONE).await?;
        let (status, target) = self.resolve(task, ONE).await?;
        assert_eq!(status, StatusCode::OK);
        // The catalog's database, not the connection's.
        assert_eq!(target["database"], "shop");
        let told = self.report(task, json!({"instance": ONE, "schemas": schemas}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        Ok(())
    }

    /// Tells of a failure in the place of the next listing.
    async fn fail(&self, reason: &str) -> TestResult {
        let task = self.listing(ONE).await?;
        assert_eq!(self.resolve(task, ONE).await?.0, StatusCode::OK);
        let told = self.report(task, json!({"instance": ONE, "reason": reason}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        Ok(())
    }

    async fn listings(&self) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.w.db.connect_admin().await?;
        let count = "SELECT count(*) FROM connection_tasks WHERE kind = 'listing'";
        Ok(sqlx::query_scalar(count).fetch_one(&mut admin).await?)
    }

    /// Makes `count` listings in `state` like the catalog's first, each of a generation of its own.
    async fn more_listings(&self, catalog: Uuid, state: &str, count: i32) -> TestResult {
        let mut admin = self.w.db.connect_admin().await?;
        let more = "INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, \
                    secret_id, secret_version, connection_version, state, deadline, ended_at, created_by, \
                    catalog_id, generation) \
                    SELECT t.org_id, t.workspace_id, gen_random_uuid(), t.connection_id, t.kind, t.options, t.slot, \
                    t.secret_id, t.secret_version, t.connection_version, $2, now() + interval '10 seconds', \
                    CASE WHEN $2 = 'done' THEN now() END, t.created_by, t.catalog_id, 100 + n \
                    FROM connection_tasks t, generate_series(1, $3) n WHERE t.catalog_id = $1 AND t.generation = 1";
        sqlx::query(more)
            .bind(catalog)
            .bind(state)
            .bind(count)
            .execute(&mut admin)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn one_read_of_the_database_answers_everyone_with_what_they_may_see() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let (w, id) = (&b.w, catalog_id(&path)?);
    let schemas = format!("{path}/schemas");
    let hidden = w.get(w.other, &schemas).await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    for (object, verbs) in [
        (format!("foreign_catalog/{id}"), &["USE"][..]),
        (format!("schema/{id}/a_b"), &["READ"]),
        (format!("table/{id}/public/orders"), &["READ"]),
    ] {
        let given = w.give(w.maker, &object, verbs).await?;
        assert!(given.status < 300, "{object}: {}", given.body);
    }

    let (mine, theirs, served) = tokio::join!(
        w.get(w.maker, &schemas),
        w.get(w.other, &schemas),
        b.serve(database())
    );
    served?;
    let (mine, theirs) = (mine?, theirs?);
    assert_eq!(mine.status, 200, "{}", mine.body);
    assert_eq!(names(&mine), ["a_b", "axb", "public", "x/y%2Fz"]);
    assert_eq!(mine.body["items"][0]["id"], "a_b");
    // `USE` on the catalog flows to its schemas; what is in them takes a right of its own.
    assert_eq!(names(&theirs), names(&mine), "{}", theirs.body);

    // By pages, and a table for whoever has a verb on it. Nothing of this reads the database again.
    let first = w.get(w.maker, &format!("{schemas}?page_size=3")).await?;
    assert_eq!(names(&first), ["a_b", "axb", "public"]);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let rest = format!("{schemas}?page_size=3&page_token={token}");
    assert_eq!(names(&w.get(w.maker, &rest).await?), ["x/y%2Fz"]);
    let tables = format!("{schemas}/public/tables");
    let all = w.get(w.maker, &tables).await?;
    assert_eq!(names(&all), ["Orders", "late", "orders"]);
    assert_eq!(all.body["truncated"], true);
    assert_eq!(all.body["items"][1]["kind"], "view");
    assert_eq!(all.body["items"][1]["estimated_rows"], Value::Null);
    let some = w.get(w.other, &tables).await?;
    assert_eq!(names(&some), ["orders"]);
    assert_eq!(some.body["items"][0]["id"], "orders");
    // That tables were left out is for whoever sees them all.
    assert_eq!(some.body["truncated"], false);
    for (schema, seen) in [("a_b", &["t"][..]), ("axb", &[]), ("x%2Fy%252Fz", &[])] {
        let some = w
            .get(w.other, &format!("{schemas}/{schema}/tables"))
            .await?;
        assert_eq!(some.status, 200, "{schema}: {}", some.body);
        assert_eq!(names(&some), seen, "{schema}");
    }

    let orders = w.get(w.other, &format!("{tables}/orders")).await?;
    assert_eq!(orders.status, 200, "{}", orders.body);
    assert_eq!(orders.body["has_primary_key"], true);
    let columns = &orders.body["columns"];
    assert_eq!(columns[0]["type"], "numeric(10,2)");
    assert_eq!(columns[0]["key_position"], Value::Null);
    assert_eq!(columns[1]["key_position"], 1);
    let odd = format!("{schemas}/x%2Fy%252Fz/tables/a%22b%2Ec");
    let odd = w.get(w.maker, &odd).await?;
    assert_eq!(odd.body["name"], "a\"b.c", "{}", odd.body);

    // Hidden and missing are the same, for a schema and for a table.
    let missing = w.get(w.other, &format!("{tables}/nothing")).await?;
    assert_eq!(missing.status, 404);
    for path in [
        format!("{tables}/Orders"),
        format!("{schemas}/axb/tables/t"),
        format!("{schemas}/nothing/tables"),
    ] {
        let answer = w.get(w.other, &path).await?;
        assert_eq!(code(&answer), code(&missing), "{path}");
        assert_eq!(
            answer.body["error"]["message"],
            missing.body["error"]["message"]
        );
    }
    assert_eq!(b.listings().await?, 1);

    // A catalog that shows some schemas shows them to its owner too, and needs no other read for that.
    let options = json!({"options": {"schemas": ["axb"]}});
    let changed = w.patch(w.maker, &path, options).await?;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_eq!(names(&w.get(w.maker, &schemas).await?), ["axb"]);
    assert_eq!(names(&w.get(w.other, &schemas).await?), ["axb"]);
    assert_eq!(w.get(w.maker, &tables).await?.status, 404);
    assert_eq!(b.listings().await?, 1);

    // The caller who may only use the catalog does not learn which schemas it leaves out.
    let seen = w.get(w.other, &path).await?;
    assert_eq!(seen.body["options"], json!({"database": "shop"}));
    Ok(())
}

/// `READ` on the catalog shows it. Its database is read for whoever has `USE`, and for nobody else.
#[tokio::test]
async fn only_use_on_the_catalog_reads_its_database() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let (w, object) = (&b.w, format!("foreign_catalog/{}", catalog_id(&path)?));
    let given = w.give(w.maker, &object, &["READ"]).await?;
    assert!(given.status < 300, "{}", given.body);
    assert_eq!(w.get(w.other, &path).await?.status, 200);

    let schemas = format!("{path}/schemas");
    for path in [
        schemas.clone(),
        format!("{schemas}/public/tables"),
        format!("{schemas}/public/tables/orders"),
    ] {
        let refused = w.get(w.other, &path).await?;
        assert_eq!(code(&refused), (403, "permission_denied"), "{path}");
    }
    let refresh = format!("{path}:refresh");
    let refused = w.send(w.other, "POST", &refresh, None, None).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    let outcomes = w.outcomes("catalog.refresh").await?;
    assert_eq!(outcomes, ["denied"]);
    assert_eq!(b.listings().await?, 0);
    // The refusal counted no refresh: the next one is the first.
    let first = w.send(w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(first.body["generation"], 2, "{}", first.body);
    assert_eq!(first.body["refreshed"], true);
    Ok(())
}

/// A listing's statements take as long as the catalog allows, and never longer than its connection does.
#[tokio::test]
async fn a_listing_keeps_the_stricter_time_limit() -> TestResult {
    let limit = "read.statement_timeout_seconds";
    for (more, seconds) in [(json!({}), 300), (json!({"settings": {limit: "60"}}), 60)] {
        let b = bench().await?;
        let path = b.foreign(more).await?;
        let schemas = format!("{path}/schemas");
        let work = async {
            let task = b.listing(ONE).await?;
            let (_, target) = b.resolve(task, ONE).await?;
            let told = b.report(task, json!({"instance": ONE, "schemas": []}));
            assert_eq!(told.await?, StatusCode::NO_CONTENT);
            Ok::<_, Box<dyn Error>>(target)
        };
        let (read, target) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
        assert_eq!(target?["statement_timeout_seconds"], seconds);
        assert_eq!(read?.status, 200);
    }
    Ok(())
}

#[tokio::test]
async fn a_failure_is_told_in_words_and_a_refresh_reads_again() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let (told, failed) = tokio::join!(b.w.get(b.w.maker, &schemas), b.fail("auth_failed"));
    failed?;
    let told = told?;
    assert_eq!(code(&told), (503, "unavailable"), "{}", told.body);
    assert!(!told.body.to_string().contains(MARK));

    let refresh = format!("{path}:refresh");
    let fresh = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
    assert!(fresh.status < 300, "{}", fresh.body);
    let (read, served) = tokio::join!(b.w.get(b.w.maker, &schemas), b.serve(database()));
    served?;
    assert_eq!(names(&read?).len(), 4);
    assert_eq!(b.listings().await?, 2);

    // A managed catalog has no tables by name.
    let tables = format!("catalogs/{}/schemas/sales/tables", b.w.catalog);
    assert_eq!(b.w.get(b.w.boss, &tables).await?.status, 400);
    Ok(())
}

#[tokio::test]
async fn a_connection_and_a_workspace_have_so_many_listings() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let (id, schemas) = (catalog_id(&path)?, format!("{path}/schemas"));
    let (read, served) = tokio::join!(b.w.get(b.w.maker, &schemas), b.serve(database()));
    served?;
    assert_eq!(read?.status, 200);

    // Four that wait over the connection, each of a generation of its own.
    for (state, count) in [("queued", 4), ("done", 15)] {
        b.more_listings(id, state, count).await?;
    }
    // What is kept is answered still.
    assert_eq!(b.w.get(b.w.maker, &schemas).await?.status, 200);
    b.edit(
        "UPDATE catalogs SET generation = generation + 1 WHERE id = $1",
        id,
    )
    .await?;
    for (ended, words) in [(false, "waiting"), (true, "within a minute")] {
        if ended {
            b.edit(
                "UPDATE connection_tasks SET state = 'done', ended_at = now() \
                 WHERE catalog_id = $1 AND state = 'queued'",
                id,
            )
            .await?;
        }
        let refused = b.w.get(b.w.maker, &schemas).await?;
        assert_eq!(code(&refused), (429, "rate_limited"));
        assert!(refused.body.to_string().contains(words), "{}", refused.body);
    }
    assert_eq!(b.listings().await?, 20);

    b.edit(
        "UPDATE connection_tasks SET created_at = created_at - interval '2 minutes' WHERE catalog_id = $1",
        id,
    )
    .await?;
    let (read, served) = tokio::join!(b.w.get(b.w.maker, &schemas), b.serve(database()));
    served?;
    assert_eq!(read?.status, 200);
    Ok(())
}

/// The answer of a request whose look for an open listing comes after the one it saw has ended with `report`. The
/// workspace may begin no other then, and has none but the first.
async fn meanwhile(report: Value) -> Result<Answer, Box<dyn Error>> {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let (id, schemas) = (catalog_id(&path)?, format!("{path}/schemas"));
    let (asked, asks) = tokio::sync::oneshot::channel::<()>();
    let late = async {
        asks.await?;
        b.w.get(b.w.maker, &schemas).await
    };
    let work = async {
        let task = b.listing(ONE).await?;
        assert_eq!(b.resolve(task, ONE).await?.0, StatusCode::OK);
        // Holds the lock under which a request counts the listings, until the late one waits for it.
        let mut held = b.w.db.connect_admin().await?;
        sqlx::query("BEGIN").execute(&mut held).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('connection_listings:' || $1::uuid::text, 0))")
            .bind(b.w.ws)
            .execute(&mut held)
            .await?;
        asked.send(()).map_err(|()| "nobody asks")?;
        let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        let mut waiting = false;
        for _ in 0..500 {
            waiting = sqlx::query_scalar(waits).fetch_one(&mut held).await?;
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(waiting, "the late request does not wait for the lock");
        assert_eq!(b.report(task, report).await?, StatusCode::NO_CONTENT);
        b.more_listings(id, "done", 19).await?;
        sqlx::query("COMMIT").execute(&mut held).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let (first, late, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), late, work);
    worked?;
    let late = late?;
    assert_eq!(first?.status, late.status, "{}", late.body);
    assert_eq!(b.listings().await?, 20);
    Ok(late)
}

/// A listing that ends between a request's look in memory and its look for an open one answers that request.
#[tokio::test]
async fn a_listing_that_ends_meanwhile_is_not_read_again() -> TestResult {
    let late = meanwhile(json!({"instance": ONE, "schemas": database()})).await?;
    assert_eq!(late.status, 200, "{}", late.body);
    assert_eq!(names(&late).len(), 4);
    Ok(())
}

/// So does one that fails: the database is not signed in to again at once.
#[tokio::test]
async fn a_listing_that_fails_meanwhile_is_not_read_again() -> TestResult {
    let late = meanwhile(json!({"instance": ONE, "reason": "auth_failed"})).await?;
    assert_eq!(code(&late), (503, "unavailable"), "{}", late.body);
    Ok(())
}

#[tokio::test]
async fn the_sessions_of_a_connection_are_told_to_who_manages_it() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let sessions = format!("{}/sessions", b.path);
    let none = b.w.get(b.w.maker, &sessions).await?;
    assert_eq!((none.status, names(&none).len()), (200, 0), "{}", none.body);
    assert_eq!(b.w.get(b.w.other, &sessions).await?.status, 404);

    let test = b.begun().await?;
    assert_eq!(b.claim(TWO).await?, Some(test));
    let schemas = format!("{path}/schemas");
    let look = async {
        let task = b.listing(ONE).await?;
        let first = format!("{sessions}?page_size=1");
        let page = b.w.get(b.w.maker, &first).await?;
        assert_eq!(page.body["items"][0]["kind"], "check", "{}", page.body);
        assert_eq!(page.body["items"][0]["compute"], Value::Null);
        let token = page.body["next_page_token"].as_str().ok_or("no token")?;
        let rest = format!("{sessions}?page_size=1&page_token={token}");
        let rest = b.w.get(b.w.maker, &rest).await?;
        assert_eq!(rest.body["items"][0]["kind"], "listing", "{}", rest.body);
        assert_eq!(rest.body["next_page_token"], Value::Null);
        assert_eq!(b.resolve(task, ONE).await?.0, StatusCode::OK);
        let told = b.report(task, json!({"instance": ONE, "schemas": []}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, looked) = tokio::join!(b.w.get(b.w.maker, &schemas), look);
    looked?;
    assert_eq!(read?.status, 200);
    let left = b.w.get(b.w.maker, &sessions).await?;
    let kinds = left.body["items"].as_array().map(Vec::len);
    assert_eq!(kinds, Some(1), "{}", left.body);
    Ok(())
}

#[tokio::test]
async fn another_workspaces_database_is_absent() -> TestResult {
    let mut b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let away = Uuid::new_v4();
    let mut tx = b.w.db.store.organization(b.w.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(away.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'b', 'b', $2::text, 'local')",
    )
    .bind(b.w.org)
    .bind(away)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = b.w.db.store.workspace(b.w.org, away).await?;
    for sql in [
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
    ] {
        sqlx::query(sql)
            .bind(b.w.org)
            .bind(away)
            .bind(b.w.maker)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    // The owner of both, asking from the workspace they are not in.
    b.w.ws = away;
    let unknown = format!("catalogs/{}/schemas", Uuid::new_v4());
    assert_eq!(code(&b.w.get(b.w.maker, &unknown).await?).0, 404);
    for path in [
        path.clone(),
        format!("{path}/schemas"),
        format!("{path}/schemas/public/tables"),
        format!("{path}/schemas/public/tables/orders"),
        format!("{}/sessions", b.path),
    ] {
        let answer = b.w.get(b.w.maker, &path).await?;
        assert_eq!(answer.status, 404, "{path}: {}", answer.body);
    }
    let refresh = format!("{path}:refresh");
    let refused = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(refused.status, 404, "{}", refused.body);
    let made = b.w.register(b.w.maker, &b.path, "crm", json!({})).await?;
    assert_eq!(made.status, 400, "{}", made.body);
    assert_eq!(b.listings().await?, 0);
    Ok(())
}

/// A listing is kept in memory only: neither the password nor a name of the customer's database is in any table of the
/// platform's own after it.
#[tokio::test]
async fn nothing_of_the_database_is_stored() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let told = json!([{
        "name": "zebra_schema", "comment": "zebra words", "tables": [{
            "name": "zebra_table", "kind": "table", "comment": "zebra words", "primary_key": ["zebra_column"],
            "columns": [{"name": "zebra_column", "data_type": "zebra_type", "nullable": false}],
        }],
    }]);
    let (read, served) = tokio::join!(b.w.get(b.w.maker, &schemas), b.serve(told));
    served?;
    assert_eq!(names(&read?), ["zebra_schema"]);
    let table = format!("{schemas}/zebra_schema/tables/zebra_table");
    let read = b.w.get(b.w.maker, &table).await?;
    assert_eq!(read.body["columns"][0]["name"], "zebra_column");

    let mut admin = b.w.db.connect_admin().await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables \
         WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
    )
    .fetch_all(&mut admin)
    .await?;
    assert!(tables.iter().any(|t| t.ends_with(".connection_tasks")));
    // The search finds what is stored: the catalog's own database is.
    let mut found = 0;
    for table in &tables {
        let holds = |text: &str| {
            format!("SELECT count(*) FROM {table} AS held WHERE strpos(held::text, '{text}') > 0")
        };
        for text in ["zebra", MARK] {
            let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(holds(text)))
                .fetch_one(&mut admin)
                .await?;
            assert_eq!(rows, 0, "{table} holds {text}");
        }
        let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(holds("shop")))
            .fetch_one(&mut admin)
            .await?;
        found += rows;
    }
    assert!(found > 0);
    Ok(())
}

/// Who waits while somebody refreshes gets what the database holds after the refresh.
#[tokio::test]
async fn a_refresh_during_a_listing_is_not_answered_with_the_older_one() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let schema = |name: &str| json!([{"name": name, "tables": []}]);
    let work = async {
        let old = b.listing(ONE).await?;
        assert_eq!(b.resolve(old, ONE).await?.0, StatusCode::OK);
        let refresh = format!("{path}:refresh");
        let fresh = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
        assert_eq!(fresh.body["generation"], 2, "{}", fresh.body);
        let told = b.report(old, json!({"instance": ONE, "schemas": schema("before")}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        b.serve(schema("after")).await
    };
    let (read, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
    worked?;
    let read = read?;
    assert_eq!(names(&read), ["after"], "{}", read.body);
    assert_eq!(b.listings().await?, 2);
    Ok(())
}

/// The listing from before a refresh fails: the caller gets what the next one reads, not the old failure.
#[tokio::test]
async fn a_refresh_during_a_listing_is_not_answered_with_the_older_failure() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let work = async {
        let old = b.listing(ONE).await?;
        assert_eq!(b.resolve(old, ONE).await?.0, StatusCode::OK);
        let refresh = format!("{path}:refresh");
        let fresh = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
        assert_eq!(fresh.body["generation"], 2, "{}", fresh.body);
        let told = b.report(old, json!({"instance": ONE, "reason": "auth_failed"}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        b.serve(json!([{"name": "after", "tables": []}])).await
    };
    let (read, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
    worked?;
    let read = read?;
    assert_eq!(names(&read), ["after"], "{}", read.body);
    assert_eq!(b.listings().await?, 2);
    Ok(())
}

/// The catalog is refreshed during the first read and its connection changes during the second, which fails: the caller
/// is told to ask again, not of a failure of the connection as it was.
#[tokio::test]
async fn a_failure_from_before_the_last_change_is_not_told() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let work = async {
        let first = b.listing(ONE).await?;
        assert_eq!(b.resolve(first, ONE).await?.0, StatusCode::OK);
        let refresh = format!("{path}:refresh");
        let fresh = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
        assert_eq!(fresh.body["generation"], 2, "{}", fresh.body);
        let told = b.report(first, json!({"instance": ONE, "reason": "auth_failed"}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);

        let second = b.listing(ONE).await?;
        assert_eq!(b.resolve(second, ONE).await?.0, StatusCode::OK);
        let capped = json!({"options": {"read.max_sessions": 2}});
        let changed = b.w.patch(b.w.maker, &b.path, capped).await?;
        assert_eq!(changed.status, 200, "{}", changed.body);
        let told = b.report(second, json!({"instance": ONE, "reason": "auth_failed"}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
    worked?;
    let read = read?;
    assert_eq!(read.status, 409, "{}", read.body);

    // No listing was begun that nobody waits for. Whoever asks again gets what is there now.
    assert_eq!(b.listings().await?, 2);
    let after = b.serve(json!([{"name": "after", "tables": []}]));
    let (read, served) = tokio::join!(b.w.get(b.w.maker, &schemas), after);
    served?;
    let read = read?;
    assert_eq!(names(&read), ["after"], "{}", read.body);
    assert_eq!(b.listings().await?, 3);
    Ok(())
}

/// Schemas are taken only with the receipt that came with the password, also from the instance that has the listing.
#[tokio::test]
async fn schemas_need_the_receipt_that_came_with_the_password() -> TestResult {
    let b = bench().await?;
    let path = b.foreign(json!({})).await?;
    let schemas = format!("{path}/schemas");
    let schema = |name: &str| json!([{"name": name, "tables": []}]);
    let work = async {
        let task = b.listing(ONE).await?;
        let wrong = json!(Uuid::nil().to_string());
        for resolved in [false, true] {
            if resolved {
                assert_eq!(b.resolve(task, ONE).await?.0, StatusCode::OK);
            }
            for receipt in [
                None,
                Some(Value::Null),
                Some(json!("")),
                Some(wrong.clone()),
            ] {
                let mut body = json!({"instance": ONE, "schemas": schema("guessed")});
                if let Some(receipt) = receipt {
                    body["receipt"] = receipt;
                }
                assert_eq!(b.report_as_is(task, body).await?, StatusCode::CONFLICT);
            }
        }
        let told = b.report(task, json!({"instance": ONE, "schemas": schema("read")}));
        assert_eq!(told.await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
    worked?;
    let read = read?;
    assert_eq!(names(&read), ["read"], "{}", read.body);
    assert_eq!(b.listings().await?, 1);

    // A failure needs none.
    let refresh = format!("{path}:refresh");
    let refreshed = b.w.send(b.w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    let work = async {
        let task = b.listing(ONE).await?;
        let body = json!({"instance": ONE, "reason": "auth_failed"});
        assert_eq!(b.report_as_is(task, body).await?, StatusCode::NO_CONTENT);
        Ok::<_, Box<dyn Error>>(())
    };
    let (read, worked) = tokio::join!(b.w.get(b.w.maker, &schemas), work);
    worked?;
    assert_ne!(read?.status, 200);
    Ok(())
}
