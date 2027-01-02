// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Foreign catalogs over a connection: who may make one, what one may set, what a change and a refresh do, and grants
//! on the names of its schemas and tables.

use super::*;

impl World {
    /// Asks for the catalog `name` over the connection at `path`, with `more` beside the database in its options.
    pub(super) async fn register(
        &self,
        who: Uuid,
        path: &str,
        name: &str,
        more: Value,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut options = json!({"database": "shop"});
        if let (Some(options), Some(more)) = (options.as_object_mut(), more.as_object()) {
            options.extend(more.clone());
        }
        let body = json!({
            "name": name, "kind": "foreign", "options": options,
            "connection": path.rsplit('/').next(),
        });
        self.send(who, "POST", "catalogs", None, Some(body)).await
    }

    /// `maker` may make catalogs in the workspace. As the owner of `made()` they may make them over it.
    pub(super) async fn let_register(&self) -> TestResult {
        self.grant(self.maker, "CREATE", "catalog", "workspace", self.ws)
            .await
    }

    /// The path of the foreign catalog `crm` of `maker`, over a new connection.
    async fn registered(&self, more: Value) -> Result<String, Box<dyn Error>> {
        let path = self.made().await?;
        self.let_register().await?;
        let made = self.register(self.maker, &path, "crm", more).await?;
        assert_eq!(made.status, 201, "{}", made.body);
        let id = made.body["id"].as_str().ok_or("no id")?;
        Ok(format!("catalogs/{id}"))
    }

    pub(super) async fn give(
        &self,
        who: Uuid,
        object: &str,
        verbs: &[&str],
    ) -> Result<Answer, Box<dyn Error>> {
        let body = json!({
            "object": object, "verbs": verbs,
            "grantee": PersonId::from_uuid(self.other).to_string(),
        });
        self.send(who, "POST", "grants", None, Some(body)).await
    }
}

pub(super) fn catalog_id(path: &str) -> Result<Uuid, Box<dyn Error>> {
    Ok(Uuid::parse_str(path.rsplit('/').next().ok_or("no id")?)?)
}

#[tokio::test]
async fn a_catalog_is_made_with_a_right_on_the_connection_and_one_on_the_workspace() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    let connection = uuid_of(&path)?;

    // The connection's owner, without the right to make catalogs.
    let refused = w.register(w.maker, &path, "crm", json!({})).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));

    // The right to make catalogs, and a connection that is hidden: the answer of one that is not there.
    w.grant(w.other, "CREATE", "catalog", "workspace", w.ws)
        .await?;
    let hidden = w.register(w.other, &path, "crm", json!({})).await?;
    let nowhere = format!("connections/{}", ConnectionId::from_uuid(Uuid::new_v4()));
    let missing = w.register(w.other, &nowhere, "crm", json!({})).await?;
    assert_eq!((hidden.status, missing.status), (400, 400));
    assert_eq!(
        hidden.body["error"]["message"],
        missing.body["error"]["message"]
    );
    assert_eq!(
        hidden.body["error"]["details"],
        missing.body["error"]["details"]
    );

    // `USE` on it shows it and is not enough.
    w.grant(w.other, "USE", "", "connection", connection)
        .await?;
    let refused = w.register(w.other, &path, "crm", json!({})).await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    w.grant(
        w.other,
        "CREATE",
        "foreign_catalog",
        "connection",
        connection,
    )
    .await?;
    let made = w.register(w.other, &path, "crm", json!({"schemas": ["public"]}));
    let made = made.await?;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.body["kind"], "foreign");
    assert_eq!(made.body["connection"].as_str(), path.rsplit('/').next());
    assert_eq!(
        made.body["options"],
        json!({"database": "shop", "schemas": ["public"]})
    );
    assert_eq!(made.body["refreshed_at"], Value::Null);

    // The refusals stand in the audit log, and the connection is now in use.
    let outcomes = w.outcomes("catalog.create").await?;
    assert_eq!(outcomes.iter().filter(|o| *o == "allowed").count(), 1);
    assert!(outcomes.iter().any(|o| o == "denied"), "{outcomes:?}");
    assert_eq!(w.delete(w.maker, &path).await?.status, 409);
    let again = w.register(w.other, &path, "CRM", json!({})).await?;
    assert_eq!(again.status, 409, "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn a_catalog_reads_no_looser_than_its_connection() -> TestResult {
    let w = world().await?;
    let path = w.made().await?;
    w.let_register().await?;
    let rows = |n: &str| json!({"settings": {"read.max_estimated_rows": n}});
    let looser = w.register(w.maker, &path, "crm", rows("20000000")).await?;
    assert_eq!(looser.status, 400, "{}", looser.body);
    let text = looser.body.to_string();
    for part in ["read.max_estimated_rows", "stricter"] {
        assert!(text.contains(part), "{part}: {text}");
    }

    // The refusal does not tell the connection's own value, which not everyone who may use it sees.
    let connection = uuid_of(&path)?;
    w.grant(w.other, "CREATE", "catalog", "workspace", w.ws)
        .await?;
    w.grant(w.other, "USE", "", "connection", connection)
        .await?;
    w.grant(
        w.other,
        "CREATE",
        "foreign_catalog",
        "connection",
        connection,
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE connections SET options = options || \
         '{\"read.replica_host\": \"replica.example.com\", \"read.max_estimated_rows\": 7654321}' WHERE id = $1",
    )
    .bind(connection)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let made = w.register(w.other, &path, "theirs", rows("100")).await?;
    assert_eq!(made.status, 201, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("no id")?;
    let catalog = format!("catalogs/{id}");
    for settings in [
        json!({"read.max_estimated_rows": "20000000"}),
        json!({"read.replica_host": "elsewhere.example.com"}),
    ] {
        let more = json!({"settings": settings});
        let created = w.register(w.other, &path, "crm", more.clone()).await?;
        let changed = w.patch(w.other, &catalog, json!({"options": more}));
        for answer in [created, changed.await?] {
            let text = answer.body.to_string();
            assert_eq!(answer.status, 400, "{text}");
            assert!(!text.contains("7654321"), "{text}");
            assert!(!text.contains("replica.example.com"), "{text}");
        }
    }
    for bad in [
        json!({"settings": {"read.max_sessions": "1"}}),
        json!({"settings": {"password": "hunter2"}}),
        json!({"schemas": ["pg_catalog"]}),
        json!({"schemas": []}),
        json!({"password": "hunter2"}),
    ] {
        let refused = w.register(w.maker, &path, "crm", bad.clone()).await?;
        assert_eq!(refused.status, 400, "{bad}: {}", refused.body);
        assert!(!refused.body.to_string().contains("hunter2"), "{bad}");
    }
    let stricter = w.register(w.maker, &path, "crm", rows("500")).await?;
    assert_eq!(stricter.status, 201, "{}", stricter.body);
    Ok(())
}

#[tokio::test]
async fn a_change_keeps_what_it_leaves_out_and_needs_manage() -> TestResult {
    let w = world().await?;
    let path = w.registered(json!({"schemas": ["a"]})).await?;
    w.grant(w.other, "USE", "", "foreign_catalog", catalog_id(&path)?)
        .await?;
    let tag = w.send(
        w.maker,
        "PATCH",
        &path,
        Some("\"1\""),
        Some(json!({"comment": "crm"})),
    );
    let commented = tag.await?;
    assert_eq!(commented.status, 200, "{}", commented.body);
    assert_eq!(commented.body["options"]["schemas"], json!(["a"]));
    let tag = commented.tag.ok_or("no ETag")?;

    let options = |body: Value| Some(json!({"options": body}));
    let all = options(json!({"schemas": null, "settings": {"read.max_estimated_rows": "5"}}));
    let refused = w
        .send(w.other, "PATCH", &path, Some(&tag), all.clone())
        .await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    let changed = w
        .send(w.maker, "PATCH", &path, Some(&tag), all.clone())
        .await?;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_eq!(changed.body["comment"], "crm");
    assert_eq!(
        changed.body["options"],
        json!({"database": "shop", "settings": {"read.max_estimated_rows": "5"}})
    );
    let stale = w.send(w.maker, "PATCH", &path, Some(&tag), all).await?;
    assert_eq!(stale.status, 412, "{}", stale.body);

    let tag = changed.tag.ok_or("no ETag")?;
    let database = options(json!({"database": "other"}));
    let fixed = w
        .send(w.maker, "PATCH", &path, Some(&tag), database)
        .await?;
    assert_eq!(fixed.status, 400, "{}", fixed.body);

    // Options are an object. A list would be read field by field, and its `null` would remove what is set.
    for body in [
        json!({"options": [null, {}]}),
        json!({"options": []}),
        json!([null, null, {}]),
    ] {
        let refused = w
            .send(w.maker, "PATCH", &path, Some(&tag), Some(body.clone()))
            .await?;
        assert_eq!(refused.status, 400, "{body}: {}", refused.body);
    }
    let kept = w.get(w.maker, &path).await?;
    assert_eq!(kept.body["options"], changed.body["options"]);
    let listed = json!({
        "name": "listed", "kind": "foreign", "options": ["shop"],
        "connection": kept.body["connection"],
    });
    let refused = w
        .send(w.maker, "POST", "catalogs", None, Some(listed))
        .await?;
    assert_eq!(refused.status, 400, "{}", refused.body);

    // A managed catalog has no such options, and a foreign one takes no schema.
    let managed = format!("catalogs/{}", w.catalog);
    let none = w
        .send(
            w.admin,
            "PATCH",
            &managed,
            Some("\"1\""),
            options(json!({})),
        )
        .await?;
    assert_eq!(none.status, 400, "{}", none.body);
    let schema = w
        .send(
            w.maker,
            "POST",
            &format!("{path}/schemas"),
            None,
            Some(json!({"name": "s"})),
        )
        .await?;
    assert_eq!(schema.status, 400, "{}", schema.body);
    Ok(())
}

/// `MANAGE` on the catalog changes it and leaves schemas out. Another schema of the connection takes the right that
/// making a catalog over it takes.
#[tokio::test]
async fn more_schemas_take_the_right_on_the_connection() -> TestResult {
    let w = world().await?;
    let path = w.registered(json!({"schemas": ["a", "b"]})).await?;
    let made = w.get(w.maker, &path).await?;
    let connection = made.body["connection"].as_str().ok_or("no connection")?;
    let connection = connection.parse::<ConnectionId>()?.as_uuid();
    let id = catalog_id(&path)?;
    for verb in ["USE", "MANAGE"] {
        w.grant(w.other, verb, "", "foreign_catalog", id).await?;
    }
    let schemas = |names: Value| json!({"options": {"schemas": names}});
    let more = [json!(null), json!(["a", "c"]), json!(["a", "b", "c"])];
    // First without sight of the connection, then with it.
    for seen in [false, true] {
        if seen {
            w.grant(w.other, "USE", "", "connection", connection)
                .await?;
        }
        for names in &more {
            let refused = w.patch(w.other, &path, schemas(names.clone())).await?;
            assert_eq!(code(&refused), (403, "permission_denied"), "{names}");
        }
    }
    let kept = w.get(w.maker, &path).await?;
    assert_eq!(kept.body["options"]["schemas"], json!(["a", "b"]));
    let outcomes = w.outcomes("catalog.update").await?;
    assert!(
        outcomes.len() >= 6 && outcomes.iter().all(|o| o == "denied"),
        "{outcomes:?}"
    );
    // The refusal is on the connection, by its id.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let on_connection: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_records WHERE action = 'catalog.update' \
         AND object_kind = 'connection' AND object_id = $1 AND privilege = 'CREATE FOREIGN CATALOG'",
    )
    .bind(connection.to_string())
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert!(on_connection > 0);

    let settings = json!({"options": {"settings": {"read.max_estimated_rows": "5"}}});
    for body in [settings, schemas(json!(["a"]))] {
        let changed = w.patch(w.other, &path, body).await?;
        assert_eq!(changed.status, 200, "{}", changed.body);
    }
    w.grant(
        w.other,
        "CREATE",
        "foreign_catalog",
        "connection",
        connection,
    )
    .await?;
    let changed = w.patch(w.other, &path, schemas(json!(null))).await?;
    assert_eq!(changed.status, 200, "{}", changed.body);
    Ok(())
}

#[tokio::test]
async fn a_refresh_counts_once_in_ten_seconds() -> TestResult {
    let w = world().await?;
    let path = w.registered(json!({})).await?;
    let refresh = format!("{path}:refresh");
    let hidden = w.send(w.other, "POST", &refresh, None, None).await?;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    w.grant(w.other, "USE", "", "foreign_catalog", catalog_id(&path)?)
        .await?;
    let first = w.send(w.other, "POST", &refresh, None, None).await?;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["generation"], 2);
    assert_eq!(first.body["refreshed"], true);
    let second = w.send(w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(second.body["generation"], 2);
    assert_eq!(second.body["refreshed"], false);
    assert_eq!(second.body["refreshed_at"], first.body["refreshed_at"]);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE catalogs SET refreshed_at = now() - interval '11 seconds' WHERE id = $1")
        .bind(catalog_id(&path)?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let third = w.send(w.maker, "POST", &refresh, None, None).await?;
    assert_eq!(third.body["generation"], 3);
    let managed = format!("catalogs/{}:refresh", w.catalog);
    let nothing = w.send(w.admin, "POST", &managed, None, None).await?;
    assert_eq!(nothing.status, 400, "{}", nothing.body);
    Ok(())
}

/// A grant is on a name of the database. It goes with the catalog, which is deleted for good.
#[tokio::test]
async fn grants_are_on_the_names_of_schemas_and_tables() -> TestResult {
    let w = world().await?;
    let path = w.registered(json!({})).await?;
    let id = catalog_id(&path)?;
    for (object, verbs) in [
        (format!("foreign_catalog/{id}"), &["USE"][..]),
        (format!("schema/{id}/a%2Fb"), &["USE"]),
        (format!("table/{id}/a%2Fb/100%25"), &["READ"]),
    ] {
        let refused = w.give(w.other, &object, verbs).await?;
        assert!(
            matches!(refused.status, 403 | 404),
            "{object}: {}",
            refused.body
        );
        let given = w.give(w.maker, &object, verbs).await?;
        assert!(given.status < 300, "{object}: {}", given.body);
    }
    for hidden in ["pg_catalog", "information_schema", "_krishiv_sync"] {
        for object in [
            format!("schema/{id}/{hidden}"),
            format!("table/{id}/{hidden}/t"),
        ] {
            let refused = w.give(w.maker, &object, &["READ"]).await?;
            assert_eq!(refused.status, 400, "{object}: {}", refused.body);
        }
    }
    // Another spelling of a name, a table as a schema, and a catalog that is not foreign or not there.
    for object in [
        format!("schema/{id}/a%2fb"),
        format!("schema/{id}/a/b"),
        format!("table/{id}/a"),
        format!("schema/{}/a", w.catalog),
        format!("schema/{}/a", Uuid::new_v4()),
    ] {
        let absent = w.give(w.admin, &object, &["READ"]).await?;
        assert_eq!(absent.status, 404, "{object}: {}", absent.body);
    }

    let on = "SELECT count(*) FROM grants WHERE object_id LIKE $1 || '%'";
    assert_eq!(w.count(on, &id.to_string()).await?, 3);
    let refused = w
        .send(w.other, "DELETE", &path, Some("\"1\""), None)
        .await?;
    assert_eq!(code(&refused), (403, "permission_denied"));
    let deleted = w
        .send(w.maker, "DELETE", &path, Some("\"1\""), None)
        .await?;
    assert!(deleted.status < 300, "{}", deleted.body);
    assert_eq!(w.count(on, &id.to_string()).await?, 0);
    let gone = "SELECT count(*) FROM catalogs WHERE id::text = $1";
    assert_eq!(w.count(gone, &id.to_string()).await?, 0);
    Ok(())
}
