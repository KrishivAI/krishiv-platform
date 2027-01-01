// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An object that a project declares: a change or a delete by hand is `409` and leaves it as it was; one that a
//! rollback only kept is free to edit and delete.

use super::alerts::{alert, few};
use super::*;

impl Fixture {
    /// A target of `me` in a new project.
    async fn target(&self) -> Result<Uuid, Box<dyn Error>> {
        let [project, name, target] = [(); 3].map(|()| Uuid::new_v4());
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        for (sql, ids) in [
            (
                "INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ($1, $2, $3, 'sales', $4)",
                vec![project, self.me.principal_id],
            ),
            (
                "INSERT INTO project_target_names \
                 (org_id, workspace_id, id, project_id, name, per_person, created_by) \
                 VALUES ($1, $2, $3, $4, 'prod', false, $5)",
                vec![name, project, self.me.principal_id],
            ),
            (
                "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
                 VALUES ($1, $2, $3, $4, false, $5)",
                vec![target, name, self.me.principal_id],
            ),
        ] {
            let mut query = sqlx::query(sql).bind(self.org).bind(self.ws);
            for id in ids {
                query = query.bind(id);
            }
            query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(target)
    }

    /// Lets `target` declare the object that `uri` names, at the address `<kind>/<name>`.
    async fn declare(&self, target: Uuid, kind: &str, name: &str, uri: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let done = sqlx::query(
            "INSERT INTO managed_objects \
             (org_id, workspace_id, object_kind, object_id, target_id, address, hold, applied) \
             SELECT $1::uuid, $2::uuid, $3::text, o.id, $4::uuid, $3::text || '/' || $5::text, 'declared', \
             '{}'::jsonb \
             FROM (SELECT 'saved_query' AS kind, id, name FROM saved_queries \
                   UNION ALL SELECT 'dashboard', id, name FROM dashboards \
                   UNION ALL SELECT 'alert', id, name FROM alerts) AS o \
             WHERE o.kind = $3::text AND o.name = $5::text",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(kind)
        .bind(target)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        assert_eq!(done.rows_affected(), 1, "{uri}");
        tx.commit().await?;
        Ok(())
    }

    /// What a rollback to a version without the objects does.
    async fn keep_all(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE managed_objects SET hold = 'kept' WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(self.org)
        .bind(self.ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Sends each request under `If-Match: "1"` and expects the `409` that names `address`.
async fn refused(
    app: &Router,
    address: &str,
    requests: &[(&str, &str, Option<Value>)],
) -> TestResult {
    for (method, uri, body) in requests {
        let reply = send(app, method, uri, body.clone(), Some("\"1\"")).await?;
        let what = format!("{method} {uri}: {}", reply.body);
        assert_eq!(reply.status, StatusCode::CONFLICT, "{what}");
        assert_eq!(reply.class(), "KRISHIV_OBJECT_MANAGED_BY_PROJECT", "{what}");
        assert!(reply.body.to_string().contains(address), "{what}");
    }
    Ok(())
}

#[tokio::test]
async fn a_declared_document_changes_only_by_a_deploy() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let target = f.target().await?;
    // The dashboard goes first: a saved query that a dashboard reads cannot be deleted.
    let queries = f.path("saved-queries");
    let made = make(&app, &queries, "orders", query("SELECT 1")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let orders = format!("{queries}/{}", made.id());
    let dashboards = f.path("dashboards");
    let made = make(&app, &dashboards, "sales", board("Sales", "orders")).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let sales = format!("{dashboards}/{}", made.id());
    let objects = [
        (
            "dashboard",
            "sales",
            sales.as_str(),
            board("Other", "orders"),
        ),
        ("saved_query", "orders", orders.as_str(), query("SELECT 2")),
    ];
    for (kind, name, uri, document) in objects.clone() {
        f.declare(target, kind, name, uri).await?;
        let before = get(&app, uri).await?;
        refused(
            &app,
            &format!("{kind}/{name}"),
            &[
                ("PATCH", uri, Some(json!({"document": document}))),
                (
                    "POST",
                    &format!("{uri}:restore"),
                    Some(json!({"number": 1})),
                ),
                ("DELETE", uri, None),
            ],
        )
        .await?;
        let after = get(&app, uri).await?;
        assert_eq!(after.body, before.body);
        assert_eq!(after.etag, before.etag);
    }

    f.keep_all().await?;
    for (_, _, uri, document) in objects {
        let body = json!({"document": document});
        let saved = send(&app, "PATCH", uri, Some(body), Some("\"1\"")).await?;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        let gone = send(&app, "DELETE", uri, None, saved.etag.as_deref()).await?;
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_declared_alert_still_turns_on_and_off() -> TestResult {
    let f = Fixture::with_principals().await?;
    let app = app(&f, f.me, &[])?;
    let uri = few(&f, &app).await?;
    f.declare(f.target().await?, "alert", "few", &uri).await?;
    let before = get(&app, &uri).await?;
    let save = json!({"document": alert("orders"), "saved_query_version": 1});
    let mut both = save.clone();
    both["enabled"] = json!(false);
    refused(
        &app,
        "alert/few",
        &[
            ("PATCH", uri.as_str(), Some(save.clone())),
            ("PATCH", uri.as_str(), Some(both)),
            ("DELETE", uri.as_str(), None),
        ],
    )
    .await?;
    let after = get(&app, &uri).await?;
    assert_eq!(after.body, before.body);
    assert_eq!(after.etag, before.etag);

    let enabled = before.body["enabled"].as_bool().ok_or("no `enabled`")?;
    let turn = json!({"enabled": !enabled});
    let turned = send(&app, "PATCH", &uri, Some(turn), Some("\"1\"")).await?;
    assert_eq!(turned.status, StatusCode::OK, "{}", turned.body);
    assert_eq!(turned.body["enabled"], !enabled);

    f.keep_all().await?;
    let saved = send(&app, "PATCH", &uri, Some(save), turned.etag.as_deref()).await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let gone = send(&app, "DELETE", &uri, None, saved.etag.as_deref()).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    Ok(())
}
