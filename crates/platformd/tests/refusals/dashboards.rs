// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dashboards, saved queries and alerts.

use krishiv_platform_types::{DashboardId, PlatformId as _, SavedQueryId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[("list_alerts", &[0, 1])],
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("create_alert", [403, 403, 404, 201]),
    ("create_dashboard", [403, 403, 404, 201]),
    ("create_saved_query", [403, 403, 404, 201]),
    ("delete_alert", [404, 404, 404, 412]),
    ("delete_dashboard", [404, 404, 404, 404]),
    ("delete_saved_query", [404, 404, 404, 404]),
    ("diff_dashboard_versions", [404, 404, 404, 404]),
    ("diff_saved_query_versions", [404, 404, 404, 404]),
    // The alert's saved query names a compute that its user stopped.
    ("evaluate_alert", [404, 404, 404, 409]),
    ("export_alert", [404, 404, 404, 200]),
    ("export_dashboard", [404, 404, 404, 404]),
    ("export_saved_query", [404, 404, 404, 404]),
    ("get_alert", [404, 404, 404, 200]),
    ("get_dashboard", [404, 404, 404, 404]),
    ("get_dashboard_version", [404, 404, 404, 404]),
    ("get_saved_query", [404, 404, 404, 404]),
    ("get_saved_query_version", [404, 404, 404, 404]),
    ("list_alert_evaluations", [404, 404, 404, 200]),
    ("list_alerts", [200, 200, 404, 200]),
    ("list_dashboard_versions", [404, 404, 404, 404]),
    ("list_dashboards", [200, 200, 404, 200]),
    ("list_saved_queries", [200, 200, 404, 200]),
    ("list_saved_query_versions", [404, 404, 404, 404]),
    ("restore_dashboard", [404, 404, 404, 404]),
    ("restore_saved_query", [404, 404, 404, 404]),
    ("run_dashboard", [404, 404, 404, 404]),
    ("update_alert", [404, 404, 404, 412]),
    ("update_dashboard", [404, 404, 404, 404]),
    ("update_saved_query", [404, 404, 404, 404]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    // As a webhook: a dashboard, a saved query and the number of one of their versions.
    w.name("dashboard", DashboardId::from_uuid(Uuid::new_v4()));
    w.name("saved_query", SavedQueryId::from_uuid(Uuid::new_v4()));
    w.name("number", 1);
    fill_alert(w, boss).await
}

/// The admin's alert, on a saved query whose compute its user stopped: that compute does not start for a statement, so
/// evaluating the alert is refused at once instead of waiting for a member that never comes.
async fn fill_alert(w: &mut World, boss: &str) -> TestResult {
    w.make(
        boss,
        "/w/{ws}/computes",
        json!({"name": "off", "size": "XS"}),
    )
    .await?;
    for act in ["start", "stop"] {
        w.make(boss, &format!("/w/{{ws}}/computes/off:{act}"), Value::Null)
            .await?;
    }
    let document = json!({"version": 1, "title": "Orders", "sql": "SELECT 1", "compute": "off"});
    w.make(
        boss,
        "/w/{ws}/saved-queries",
        json!({"name": "orders", "document": document}),
    )
    .await?;
    let made = w.make(boss, "/w/{ws}/alerts", alert("few")).await?;
    w.name("alert", made["id"].as_str().ok_or("an alert with no id")?);
    Ok(())
}

/// The body that makes an alert on the admin's saved query `orders`.
fn alert(name: &str) -> Value {
    let document = json!({
        "version": 1, "title": "Too few orders", "saved_query": "orders",
        "condition": {"type": "any_rows"}, "every_minutes": 60,
    });
    json!({"name": name, "document": document, "saved_query_version": 1})
}

/// See [`Area::query`].
fn query(_: &World, operation: &str) -> Option<String> {
    Some(match operation {
        "diff_dashboard_versions" | "diff_saved_query_versions" => "?from=1&to=2".to_owned(),
        _ => return None,
    })
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_dashboard" => {
            json!({"name": "walk", "document": {"version": 1, "title": "Walk"}})
        }
        "update_dashboard" => json!({"document": {"version": 1, "title": "Walk"}}),
        "create_saved_query" => json!({
            "name": "walk", "document": {"version": 1, "title": "Walk", "sql": "SELECT 1"},
        }),
        "update_saved_query" => json!({
            "document": {"version": 1, "title": "Walk", "sql": "SELECT 1"},
        }),
        "restore_dashboard" | "restore_saved_query" => json!({"number": 1}),
        "run_dashboard" => json!({}),
        "create_alert" => alert("walked"),
        "update_alert" => json!({"enabled": false}),
        _ => return None,
    })
}
