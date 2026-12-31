// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Grants and Explain on an object given by its name, for each kind of object that takes grants: the name does what the
//! id does, and who may not see an object cannot tell its name from one that names nothing.

use std::fmt::Write as _;

use krishiv_platform_types::{PlatformId as _, WorkspaceId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{TestResult, World};

/// The kinds that live in a schema and are made here, each with the namespace its name is in. The name is the kind's.
const IN_SCHEMA: &[(&str, &str)] = &[
    ("view", "relation"),
    ("metric_view", "relation"),
    ("materialized_view", "relation"),
    ("streaming_table", "relation"),
    ("volume", "volume"),
    ("function", "function"),
];

/// Each kind with a name of one of its objects, one that names nothing, and a verb the kind takes.
const NAMED: &[(&str, &str, &str, &str)] = &[
    ("catalog", "MAIN", "absent", "USE"),
    ("foreign_catalog", "Shop", "absent", "USE"),
    ("schema", "Main.Sales", "main.absent", "USE"),
    ("table", "main.sales.ORDERS", "main.sales.absent", "READ"),
    (
        "table",
        "main.`sales`.`Q1.report 2026`",
        "main.`sales`.`Q2.report 2026`",
        "READ",
    ),
    ("view", "main.sales.view", "main.absent.view", "READ"),
    (
        "metric_view",
        "main.sales.metric_view",
        "absent.sales.metric_view",
        "READ",
    ),
    (
        "materialized_view",
        "main.sales.materialized_view",
        "main.sales.absent",
        "READ",
    ),
    (
        "streaming_table",
        "main.sales.streaming_table",
        "main.sales.absent",
        "READ",
    ),
    ("volume", "main.sales.volume", "main.sales.absent", "READ"),
    (
        "volume_path",
        "main.sales.volume/raw/2026/",
        "main.sales.absent/raw/2026/",
        "READ",
    ),
    (
        "function",
        "main.sales.function",
        "main.sales.absent",
        "RUN",
    ),
    ("secret", "main.sales.pg", "main.sales.absent", "READ"),
    ("connection", "Shop DB", "absent", "USE"),
    ("storage_credential", "LAKE", "absent", "USE"),
    ("external_location", "Raw", "absent", "USE"),
    ("compute", "ETL", "absent", "RUN"),
    ("job", "Daily", "absent", "READ"),
    ("tag", "Planted", "absent", "READ"),
];

/// Makes an object of each kind that the walk does not name.
async fn fill(w: &World) -> TestResult {
    let schema = &w.named["sch"];
    for (kind, class, name) in IN_SCHEMA
        .iter()
        .map(|(kind, class)| (*kind, *class, *kind))
        .chain([("table", "relation", "Q1.report 2026")])
    {
        w.plant(&format!(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), '{schema}', '{kind}', '{class}', '{name}', lower('{name}'), $3, $3) \
             RETURNING id"
        ))
        .await?;
    }
    w.plant(
        "WITH made AS (INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, owner_id, \
                                                database_identity, created_by) \
                       VALUES ($1, $2, gen_random_uuid(), 'Shop DB', 'shop db', 'postgres', $3, 'db:5432/shop', $3) \
                       RETURNING id) \
         INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by) \
         SELECT $1, $2, gen_random_uuid(), 'shop', 'shop', 'foreign', id, $3, $3 FROM made RETURNING id",
    )
    .await?;
    w.plant(
        "INSERT INTO external_locations (org_id, workspace_id, id, name, name_key, url, credential_id, owner_id, \
                                         created_by) \
         SELECT $1, $2, gen_random_uuid(), 'raw', 'raw', 's3://acme-raw/in', id, $3, $3 \
         FROM storage_credentials WHERE name_key = 'lake' RETURNING id",
    )
    .await?;
    Ok(())
}

/// `text` as one value of a query string.
fn encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// What a refusal says, without what is new in every answer.
fn said(mut answer: (u16, Value)) -> (u16, Value) {
    if let Some(error) = answer.1.get_mut("error").and_then(Value::as_object_mut) {
        error.remove("support_id");
    }
    answer
}

/// Whether `person` has a grant on the object that `rows` lists, not one inherited from what the object is in.
fn direct(rows: &Value, person: &str) -> bool {
    rows["items"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|row| row["grantee"]["id"] == person && row["source"]["inherited_from"].is_null())
    })
}

#[tokio::test]
async fn a_name_does_what_the_id_does_for_every_kind() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    fill(&w).await?;
    let person = w.named["person"].clone();
    let grants = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(w.ws));
    let explain = format!("/api/v1/w/{}/access:explain", WorkspaceId::from_uuid(w.ws));
    let mut wrong = Vec::new();
    for (kind, name, absent, verb) in NAMED {
        let object = format!("{kind}/{name}");
        let grant = json!({"object": object, "grantee": person, "verbs": [verb]});
        let (status, answer) = w.send("POST", &grants, &boss, "", &grant).await?;
        if status != 200 {
            wrong.push(format!("grant on {object}: {status} {answer}"));
            continue;
        }

        // The row is on the object's id, so a new name of the object, or a new object of the name, changes nothing.
        let mut admin = w.db.connect_admin().await?;
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT object_id FROM grants WHERE org_id = $1 AND workspace_id = $2 AND object_type = $3 AND verb = $4 \
             ORDER BY granted_at DESC LIMIT 1",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(kind)
        .bind(verb)
        .fetch_all(&mut admin)
        .await?;
        let [id] = stored.as_slice() else {
            wrong.push(format!("{object}: no grant is stored"));
            continue;
        };
        let uuid = id.strip_suffix("/raw/2026/").unwrap_or(id);
        if Uuid::parse_str(uuid).is_err() || (*kind == "volume_path") == (uuid == id) {
            wrong.push(format!("{object}: the grant is on {id}"));
        }

        // A chain ends at the first right that is missing, so the person may use what the object is in.
        if name.contains("ain.") {
            let mut parents = vec!["catalog/main"];
            if *kind != "schema" {
                parents.push("schema/main.sales");
            }
            for parent in parents {
                let ask = json!({"object": parent, "grantee": person, "verbs": ["USE"]});
                let (status, answer) = w.send("POST", &grants, &boss, "", &ask).await?;
                assert_eq!(status, 200, "{parent}: {answer}");
            }
        }

        // Its grants and its chain read alike by the name and by the id the answers give, which is the last link's.
        let ask = json!({"principal": person, "verb": verb, "object": object});
        let (_, chain) = w.send("POST", &explain, &boss, "", &ask).await?;
        let last = chain["chain"].as_array().and_then(|links| links.last());
        let by_id = last
            .and_then(|link| link["object"].as_str())
            .unwrap_or_default();
        if !by_id.starts_with(&format!("{kind}/")) || by_id == object {
            wrong.push(format!(
                "{object}: its chain does not end at its id: {chain}"
            ));
            continue;
        }
        let mut read = Vec::new();
        for object in [object.clone(), by_id.to_owned()] {
            let list = format!("{grants}?object={}", encoded(&object));
            let listed = w.send("GET", &list, &boss, "", &Value::Null).await?;
            let ask = json!({"principal": person, "verb": verb, "object": object});
            let explained = w.send("POST", &explain, &boss, "", &ask).await?;
            read.push((listed, explained));
        }
        let ((listed, rows), (explained, chain)) = &read[0];
        if (*listed, *explained) != (200, 200)
            || !direct(rows, &person)
            || !chain["chain"].is_array()
        {
            wrong.push(format!("{object}: {listed} {rows}, {explained} {chain}"));
        }
        if read[0] != read[1] {
            wrong.push(format!("{object} and {by_id} differ: {read:?}"));
        }

        let (status, answer) = w.send("DELETE", &grants, &boss, "", &grant).await?;
        let list = format!("{grants}?object={}", encoded(&object));
        let (_, rows) = w.send("GET", &list, &boss, "", &Value::Null).await?;
        if status != 204 || !rows["items"].is_array() || direct(&rows, &person) {
            wrong.push(format!(
                "revoke on {object}: {status} {answer}, then {rows}"
            ));
        }

        // An admin too is told of a name that names nothing only that it is not there.
        let ask = json!({"object": format!("{kind}/{absent}"), "grantee": person, "verbs": [verb]});
        let (status, answer) = w.send("POST", &grants, &boss, "", &ask).await?;
        if status != 404 {
            wrong.push(format!("grant on {kind}/{absent}: {status} {answer}"));
        }
    }
    w.stop().await?;
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[tokio::test]
async fn a_hidden_name_answers_as_one_that_names_nothing() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    fill(&w).await?;
    let member = w.member("member", None).await?;
    let own_id = krishiv_platform_types::PersonId::from_uuid(member).to_string();
    let member = w.session(member).await?;
    let person = w.named["person"].clone();
    let grants = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(w.ws));
    let explain = format!("/api/v1/w/{}/access:explain", WorkspaceId::from_uuid(w.ws));
    let requests = format!("/api/v1/w/{}/access-requests", WorkspaceId::from_uuid(w.ws));
    let mut wrong = Vec::new();
    for (kind, name, absent, verb) in NAMED {
        let mut answers = Vec::new();
        for name in [name, absent] {
            let object = format!("{kind}/{name}");
            let grant = json!({"object": object, "grantee": person, "verbs": [verb]});
            let other = json!({"principal": person, "verb": verb, "object": object});
            let own = json!({"verb": verb, "object": object});
            let request = json!({"object": object, "verbs": [verb]});
            let list = format!("{grants}?object={}", encoded(&object));
            let mut all = Vec::new();
            for (method, path, body) in [
                ("POST", &grants, &grant),
                ("DELETE", &grants, &grant),
                ("GET", &list, &Value::Null),
                ("POST", &explain, &other),
                ("POST", &explain, &own),
                ("POST", &requests, &request),
            ] {
                all.push(said(w.send(method, path, &member, "", body).await?));
            }
            answers.push(all);
        }
        for (at, (hidden, nothing)) in answers[0].iter().zip(&answers[1]).enumerate() {
            if hidden != nothing || (at < 4 && hidden.0 != 404) {
                wrong.push(format!(
                    "{kind}/{name}, call {at}: {hidden:?}, and for no such name {nothing:?}"
                ));
            }
        }
    }

    // The member sees the tag now, so what an assignment answers is about the object.
    let tag = w.named["tag"].clone();
    let sees = json!({"object": format!("tag/{tag}"), "grantee": own_id, "verbs": ["READ"]});
    let (status, answer) = w.send("POST", &grants, &boss, "", &sees).await?;
    assert_eq!(status, 200, "{answer}");
    let certify = json!({"status": "certified", "note": "checked"});
    for (kind, name, absent, _) in NAMED.iter().filter(|named| named.0 != "tag") {
        for (what, body) in [
            ("certification".to_owned(), &certify),
            (format!("tags/{tag}"), &json!({})),
        ] {
            let mut answers = Vec::new();
            for name in [name, absent] {
                let path = format!(
                    "/api/v1/w/{}/objects/{kind}/{}/{what}",
                    WorkspaceId::from_uuid(w.ws),
                    encoded(name)
                );
                answers.push(said(w.send("PUT", &path, &member, "", body).await?));
            }
            // A kind that takes no such mark is refused before anything is looked up.
            let refused = *kind == "table" && answers[0].0 != 404;
            if answers[0] != answers[1] || refused {
                wrong.push(format!("{kind}/{name}, {what}: {answers:?}"));
            }
        }
    }
    w.stop().await?;
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[tokio::test]
async fn a_name_finds_nothing_in_the_trash_and_no_object_of_another_kind() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    fill(&w).await?;
    let grants = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(w.ws));
    for object in [
        "table/main.sales.purge_o",
        "schema/main.purge_s",
        "catalog/purge_c",
        "table/main.sales.view",
        "view/main.sales.orders",
        "catalog/shop",
        "foreign_catalog/main",
        "table/main.sales",
        "table/orders",
        "schema/main",
        "schema/main.sales.orders",
        "catalog/main.sales",
        "table/main..orders",
        "table/main.sales.`orders",
    ] {
        let ask = json!({"object": object, "grantee": w.named["person"], "verbs": ["MANAGE"]});
        let (status, answer) = w.send("POST", &grants, &boss, "", &ask).await?;
        assert_eq!(status, 404, "{object}: {answer}");
    }
    w.stop().await
}

/// A name is looked up in the workspace of the call only: an object of another workspace of the organization has no name
/// here, also for an admin.
#[tokio::test]
async fn a_name_of_another_workspace_names_nothing_here() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let other = w
        .plant(
            "WITH label AS (INSERT INTO endpoint_labels (region, label) VALUES ('local', 'elsewhere')) \
             INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             SELECT $1, gen_random_uuid(), 'elsewhere', 'elsewhere', 'elsewhere', 'local' \
             WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING id",
        )
        .await?;
    let catalog = w
        .plant(&format!(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             SELECT $1, '{other}', gen_random_uuid(), 'theirs', 'theirs', 'managed', $3, $3 \
             WHERE $2::uuid IS NOT NULL RETURNING id"
        ))
        .await?;
    let here = format!("/api/v1/w/{}", WorkspaceId::from_uuid(w.ws));
    let person = w.named["person"].clone();
    let id = krishiv_platform_types::CatalogId::from_uuid(catalog);
    let mut answers = Vec::new();
    for object in [
        "catalog/theirs".to_owned(),
        format!("catalog/{id}"),
        "catalog/absent".to_owned(),
    ] {
        let grant = json!({"object": object, "grantee": person, "verbs": ["USE"]});
        let ask = json!({"principal": person, "verb": "USE", "object": object});
        let granted = w
            .send("POST", &format!("{here}/grants"), &boss, "", &grant)
            .await?;
        let explained = w
            .send("POST", &format!("{here}/access:explain"), &boss, "", &ask)
            .await?;
        assert_eq!(
            (granted.0, explained.0),
            (404, 404),
            "{object}: {granted:?}, {explained:?}"
        );
        answers.push((said(granted), said(explained)));
    }
    assert_eq!(answers[0], answers[2], "by name");
    assert_eq!(answers[1], answers[2], "by id");
    w.stop().await
}

/// What a role gives an operator, an admin can give anyone: `CREATE` of each kind that has it.
#[tokio::test]
async fn an_admin_grants_the_making_of_a_kind_and_takes_it_back() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let member = w.member("member", None).await?;
    let person = krishiv_platform_types::PersonId::from_uuid(member).to_string();
    let member = w.session(member).await?;
    let ws = WorkspaceId::from_uuid(w.ws);
    let grants = format!("/api/v1/w/{ws}/grants");
    let operations = crate::operations()?;
    for (kind, operation) in [
        ("saved_query", "create_saved_query"),
        ("dashboard", "create_dashboard"),
        ("branch", "create_branch"),
        ("compute", "create_compute"),
        ("job", "create_job"),
    ] {
        let only = [(operation, operations[operation])];
        let before = w.walk(&member, &only).await?;
        assert_eq!(before[0].0, 403, "{kind}: {}", before[0].1);
        let ask = json!({
            "object": format!("workspace/{ws}"), "grantee": person,
            "verbs": ["CREATE"], "kind": kind,
        });
        let (status, answer) = w.send("POST", &grants, &boss, "", &ask).await?;
        assert_eq!(status, 200, "{kind}: {answer}");
        let after = w.walk(&member, &only).await?;
        assert_eq!(after[0].0, 201, "{kind}: {}", after[0].1);
        let (status, answer) = w.send("DELETE", &grants, &boss, "", &ask).await?;
        assert_eq!(status, 204, "{kind}: {answer}");
        let gone = w.walk(&member, &only).await?;
        assert_eq!(gone[0].0, 403, "{kind}: {}", gone[0].1);
    }
    w.stop().await
}

/// A grant of `CREATE` lets nobody into a workspace: who is outside is answered as before the grant.
#[tokio::test]
async fn a_grant_of_create_admits_nobody_from_outside() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let outsider = w.person("outsider").await?;
    let person = krishiv_platform_types::PersonId::from_uuid(outsider).to_string();
    let outsider = w.session(outsider).await?;
    let ws = WorkspaceId::from_uuid(w.ws);
    let grants = format!("/api/v1/w/{ws}/grants");
    let operations = crate::operations()?;
    for (kind, operation) in [("compute", "create_compute"), ("job", "create_job")] {
        let ask = json!({
            "object": format!("workspace/{ws}"), "grantee": person,
            "verbs": ["CREATE"], "kind": kind,
        });
        let (status, answer) = w.send("POST", &grants, &boss, "", &ask).await?;
        assert_eq!(status, 200, "{kind}: {answer}");
        let only = [(operation, operations[operation])];
        let answered = w.walk(&outsider, &only).await?;
        assert_eq!(answered[0].0, 404, "{kind}: {}", answered[0].1);
    }
    w.stop().await
}

/// The record of a refusal names the object by its id, never by the text of the call; a name that names nothing leaves
/// no record.
#[tokio::test]
async fn a_refusal_by_name_is_recorded_under_the_objects_id() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let member = w.member("member", None).await?;
    let person = krishiv_platform_types::PersonId::from_uuid(member).to_string();
    let member = w.session(member).await?;
    let home = format!("/api/v1/w/{}", WorkspaceId::from_uuid(w.ws));
    let tag = w.named["tag"].clone();
    // The member sees the tag, so a refused assignment is about the table.
    let sees = json!({"object": format!("tag/{tag}"), "grantee": person, "verbs": ["READ"]});
    let (status, answer) = w
        .send("POST", &format!("{home}/grants"), &boss, "", &sees)
        .await?;
    assert_eq!(status, 200, "{answer}");
    let mut admin = w.db.connect_admin().await?;
    let id: String = sqlx::query_scalar(
        "SELECT o.id::text FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id \
         WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.name_key = 'orders' AND s.name_key = 'sales' \
           AND c.name_key = 'main'",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_one(&mut admin)
    .await?;

    for (action, method, path, body) in [
        (
            "access_request.create",
            "POST",
            "/access-requests",
            json!({"object": "table/NAME", "verbs": ["READ"]}),
        ),
        (
            "certification.set",
            "PUT",
            "/objects/table/NAME/certification",
            json!({"status": "certified", "note": "checked"}),
        ),
        (
            "tag.assign",
            "PUT",
            &format!("/objects/table/NAME/tags/{tag}"),
            json!({}),
        ),
    ] {
        for (name, recorded) in [("main.sales.absent", 0), ("main.sales.orders", 1)] {
            let before: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM audit_records")
                .fetch_all(&mut admin)
                .await?;
            let path = format!("{home}{}", path.replace("NAME", name));
            let body: Value = serde_json::from_str(&body.to_string().replace("NAME", name))?;
            let (status, answer) = w.send(method, &path, &member, "", &body).await?;
            assert_eq!(status, 404, "{action} on {name}: {answer}");
            let left: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT action, outcome, object_id FROM audit_records WHERE id <> ALL ($1) AND outcome = 'denied'",
            )
            .bind(&before)
            .fetch_all(&mut admin)
            .await?;
            let want = vec![(action.to_owned(), "denied".to_owned(), Some(id.clone())); recorded];
            assert_eq!(left, want, "{action} on {name}");
        }
    }
    w.stop().await
}
