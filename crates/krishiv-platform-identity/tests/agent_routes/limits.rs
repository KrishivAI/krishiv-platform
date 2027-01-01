// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What an agent may use in a workspace (`/w/{ws}/agents/{agent}/limits`) and the workspace's settings for agents and
//! MCP (`/w/{ws}/settings/agents`): defaults, versions, the limits in force, who reads them, and what is recorded.

use super::*;
use krishiv_platform_types::ComputeId;

fn limits_of(ws: Uuid, agent: &Made) -> String {
    format!("{}/{}/limits", in_ws(ws), agent.wire)
}

fn settings_of(ws: Uuid) -> String {
    format!("/api/v1/w/{}/settings/agents", WorkspaceId::from_uuid(ws))
}

/// A body that sets the workspace's settings, with `defaults` for its agents.
fn settings(defaults: &Value) -> Value {
    json!({
        "mcp_enabled": true,
        "mcp_data_tools": "metadata_only",
        "approval_expiry_seconds": 3600,
        "defaults": defaults,
    })
}

/// The numbers of a set of limits that are set, by name.
fn set(limits: &Value) -> Value {
    let set = limits.as_object().map(|limits| {
        limits
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    });
    Value::Object(set.unwrap_or_default())
}

impl World {
    /// A stopped compute of `ws`; its id.
    async fn compute(&self, ws: Uuid, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'small', 'sql', 'local', '4.1', $6, $6)",
        )
        .bind(self.org)
        .bind(ws)
        .bind(id)
        .bind(name)
        // An endpoint label is 26 characters of base32.
        .bind(id.simple().to_string()[..26].replace(['0', '1', '8', '9'], "a"))
        .bind(self.asha)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The changes in the audit records of `action` that was done in `ws`, oldest first.
    async fn changes(&self, ws: Uuid, action: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        let rows: Vec<(Option<String>,)> = sqlx::query_as(
            "SELECT changes::text FROM audit_records WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(c,)| Ok(serde_json::from_str(c.as_deref().unwrap_or("null"))?))
            .collect()
    }
}

#[tokio::test]
async fn an_agents_limits_are_its_own_then_the_workspaces_then_the_platforms() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let (limits, defaults) = (limits_of(ws, &agent), settings_of(ws));

    let none = w.call(&t, "GET", &limits, None, None).await?;
    assert_eq!(none.status, StatusCode::OK, "{}", none.body);
    assert_eq!(none.etag.as_deref(), Some("\"0\""));
    assert_eq!(none.body["version"], 0);
    assert_eq!(set(&none.body["limits"]), json!({}));
    assert_eq!(none.body["allow_trigger_run"], false);
    let platform = json!({
        "max_concurrent": 4, "max_queued": 4, "max_query_seconds": 600, "tool_calls_per_minute": 60,
        "max_calls_at_once": 2,
    });
    assert_eq!(set(&none.body["in_force"]), platform);

    let body = settings(&json!({"max_concurrent": 8, "max_queued": 9}));
    let made = w.call(&t, "PUT", &defaults, None, Some(body)).await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let body = json!({
        "limits": {
            "max_concurrent": 1, "scan_budget_bytes": 1000, "scan_budget_period": "day",
        },
        "allow_trigger_run": true,
    });
    let put = w
        .call(&t, "PUT", &limits, Some("\"0\""), Some(body))
        .await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.etag.as_deref(), Some("\"1\""));
    assert_eq!(
        set(&put.body["in_force"]),
        json!({
            "max_concurrent": 1, "max_queued": 9, "max_query_seconds": 600, "tool_calls_per_minute": 60,
            "max_calls_at_once": 2, "scan_budget_bytes": 1000, "scan_budget_period": "day",
        })
    );
    let read = w.call(&t, "GET", &limits, None, None).await?;
    assert_eq!((read.body, read.etag), (put.body, put.etag));

    // A PUT sets everything: what it leaves out is the default again.
    let body = json!({"limits": {}});
    let cleared = w
        .call(&t, "PUT", &limits, Some("\"1\""), Some(body))
        .await?;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(set(&cleared.body["limits"]), json!({}));
    assert_eq!(cleared.body["in_force"]["max_concurrent"], 8);
    assert_eq!(cleared.body["allow_trigger_run"], false);

    // The record names what changed and nothing else.
    let changes = w.changes(ws, "agent_limits.update").await?;
    let fields: Vec<Vec<&str>> = changes
        .iter()
        .map(|c| {
            c.as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["field"].as_str())
                .collect()
        })
        .collect();
    let mut changed = [
        "allow_trigger_run",
        "limits_max_concurrent",
        "limits_scan_budget_bytes",
        "limits_scan_budget_period",
    ];
    changed.sort_unstable();
    assert_eq!(fields.len(), 2, "{changes:?}");
    for mut fields in fields {
        fields.sort_unstable();
        assert_eq!(fields, changed);
    }
    Ok(())
}

#[tokio::test]
async fn the_agent_settings_have_defaults_and_a_version() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let uri = settings_of(ws);
    let none = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(none.status, StatusCode::OK, "{}", none.body);
    assert_eq!(none.etag.as_deref(), Some("\"0\""));

    let body = settings(&json!({"max_queued": 2}));
    let put = w
        .call(&t, "PUT", &uri, Some("\"0\""), Some(body.clone()))
        .await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.etag.as_deref(), Some("\"1\""));
    assert_eq!(put.body["mcp_data_tools"], "metadata_only");
    assert_eq!(put.body["approval_expiry_seconds"], 3600);
    assert_eq!(set(&put.body["defaults"]), json!({"max_queued": 2}));
    let read = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!((read.body, read.etag), (put.body, put.etag));

    let stale = w
        .call(&t, "PUT", &uri, Some("\"0\""), Some(body.clone()))
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let again = w.call(&t, "PUT", &uri, None, Some(body)).await?;
    assert_eq!(again.etag.as_deref(), Some("\"2\""), "{}", again.body);
    assert_eq!(w.changes(ws, "agent_settings.update").await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn of_two_first_settings_for_version_0_one_is_stale() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let uri = settings_of(ws);
    let put = |queued: u64| {
        let body = settings(&json!({"max_queued": queued}));
        w.call(&t, "PUT", &uri, Some("\"0\""), Some(body))
    };
    let (one, two) = tokio::join!(put(1), put(2));
    let mut statuses = [one?.status, two?.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::PRECONDITION_FAILED]);
    let read = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(read.body["version"], 1);
    Ok(())
}

#[tokio::test]
async fn a_number_or_a_compute_that_cannot_be_is_refused_by_its_field() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let other = w.workspace("finance").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let (limits, defaults) = (limits_of(ws, &agent), settings_of(ws));
    let elsewhere = ComputeId::from_uuid(w.compute(other, "etl").await?).to_string();
    let gone = w.compute(ws, "old").await?;
    w.exec(
        Some(ws),
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE org_id = $1 AND id = $2",
        &[w.org, gone],
    )
    .await?;
    let gone = ComputeId::from_uuid(gone).to_string();

    let with = |name: &str, value: Value| {
        let mut body = settings(&json!({}));
        body[name] = value;
        body
    };
    for (uri, body, at) in [
        (
            &limits,
            json!({"limits": {"max_concurrent": 0}}),
            "limits.max_concurrent",
        ),
        (
            &limits,
            json!({"limits": {"scan_budget_bytes": 5}}),
            "limits.scan_budget_period",
        ),
        (
            &limits,
            json!({"limits": {}, "default_compute": elsewhere}),
            "default_compute",
        ),
        (
            &limits,
            json!({"limits": {}, "default_compute": gone}),
            "default_compute",
        ),
        (
            &defaults,
            settings(&json!({"max_concurrent": 0})),
            "defaults.max_concurrent",
        ),
        (
            &defaults,
            with("approval_expiry_seconds", json!(0)),
            "approval_expiry_seconds",
        ),
        (
            &defaults,
            with("person_max_calls_at_once", json!(0)),
            "person_max_calls_at_once",
        ),
        (
            &defaults,
            with("default_mcp_compute", json!(gone)),
            "default_mcp_compute",
        ),
    ] {
        let refused = w.call(&t, "PUT", uri, None, Some(body)).await?;
        assert!(refused.status.is_client_error(), "{at}: {}", refused.status);
        assert_eq!(field(&refused), Some(at), "{}", refused.body);
    }
    for uri in [&limits, &defaults] {
        let read = w.call(&t, "GET", uri, None, None).await?;
        assert_eq!(read.body["version"], 0, "nothing was written");
    }
    Ok(())
}

#[tokio::test]
async fn an_agents_limits_name_a_default_compute_and_the_running_ones() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let (running, stopped) = (w.compute(ws, "bi").await?, w.compute(ws, "etl").await?);
    w.exec(
        Some(ws),
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND id = $2",
        &[w.org, running],
    )
    .await?;
    let stopped = ComputeId::from_uuid(stopped).to_string();
    let body = json!({"limits": {}, "default_compute": stopped});
    let put = w
        .call(&t, "PUT", &limits_of(ws, &agent), None, Some(body))
        .await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.body["default_compute"], json!(stopped));
    assert_eq!(
        put.body["pending_computes"],
        json!([ComputeId::from_uuid(running).to_string()])
    );
    Ok(())
}

#[tokio::test]
async fn an_agents_limits_are_read_by_its_owner_and_the_workspaces_admins() -> TestResult {
    let w = World::new().await?;
    let ws = w.workspace("sales").await?;
    let (owner, admin, member) = (
        w.person("Ola").await?,
        w.person("Adi").await?,
        w.person("Mio").await?,
    );
    let agent = w.agent("Support", person(owner)).await?;
    w.admit(ws, &agent).await?;
    for (who, role) in [(admin, "admin"), (member, "viewer")] {
        let mut tx = w.db.store.workspace(w.org, ws).await?;
        for sql in [
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             SELECT $1, $2, $3, $3 WHERE $4 <> ''",
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, $4, $3)",
        ] {
            sqlx::query(sql)
                .bind(w.org)
                .bind(ws)
                .bind(who)
                .bind(role)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
    let uri = limits_of(ws, &agent);
    for (who, status) in [
        (owner, StatusCode::OK),
        (admin, StatusCode::OK),
        (member, StatusCode::NOT_FOUND),
    ] {
        let t = w
            .token_of(who, TokenKind::Personal, TokenScope::Read)
            .await?;
        let read = w.call(&t, "GET", &uri, None, None).await?;
        assert_eq!(read.status, status, "{}", read.body);
    }
    // Who is no longer a member is no admin either.
    w.exec(
        Some(ws),
        "DELETE FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
        &[w.org, admin],
    )
    .await?;
    let t = w
        .token_of(admin, TokenKind::Personal, TokenScope::Read)
        .await?;
    let left = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(left.status, StatusCode::NOT_FOUND);
    // The admin role of a team is its people's, without a membership of their own.
    let team = w.principal("team", "Crew").await?;
    w.join(team, &[admin]).await?;
    w.exec(
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
        &[w.org, ws, team],
    )
    .await?;
    let through = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(through.status, StatusCode::OK, "{}", through.body);
    // The owner reads them and does not set them.
    let t = w
        .token_of(owner, TokenKind::Personal, TokenScope::Write)
        .await?;
    let body = json!({"limits": {}});
    let put = w.call(&t, "PUT", &uri, None, Some(body)).await?;
    assert_eq!(put.status, StatusCode::FORBIDDEN, "{}", put.body);
    Ok(())
}

#[tokio::test]
async fn limits_belong_to_an_admitted_agent_and_end_when_it_leaves() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    let uri = limits_of(ws, &agent);
    let body = json!({"limits": {"max_concurrent": 1}});
    for (method, body) in [("GET", None), ("PUT", Some(body.clone()))] {
        let absent = w.call(&t, method, &uri, None, body).await?;
        assert_eq!(absent.status, StatusCode::NOT_FOUND, "{method}");
    }

    w.admit(ws, &agent).await?;
    let put = w.call(&t, "PUT", &uri, None, Some(body.clone())).await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    // A compute may hold its token for an hour after it leaves, so its row stays.
    w.mcp_token(ws, agent.id).await?;
    let one = format!("{}/{}", in_ws(ws), agent.wire);
    let removed = w.call(&t, "DELETE", &one, None, None).await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let gone = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    w.admit(ws, &agent).await?;
    let back = w.call(&t, "GET", &uri, None, None).await?;
    assert_eq!(set(&back.body["limits"]), json!({}), "{}", back.body);
    // New limits do not end the wait for the token from before.
    let etag = back.etag.as_deref();
    let put = w.call(&t, "PUT", &uri, etag, Some(body)).await?;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(w.count(Some(ws), LEAVING, agent.id).await?, 1);
    Ok(())
}
