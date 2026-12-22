// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dashboards and saved queries.

use krishiv_platform_types::{DashboardId, PlatformId as _, SavedQueryId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("create_dashboard", [403, 403, 404, 201]),
    ("create_saved_query", [403, 403, 404, 201]),
    ("delete_dashboard", [404, 404, 404, 404]),
    ("delete_saved_query", [404, 404, 404, 404]),
    ("diff_dashboard_versions", [404, 404, 404, 404]),
    ("diff_saved_query_versions", [404, 404, 404, 404]),
    ("get_dashboard", [404, 404, 404, 404]),
    ("get_dashboard_version", [404, 404, 404, 404]),
    ("get_saved_query", [404, 404, 404, 404]),
    ("get_saved_query_version", [404, 404, 404, 404]),
    ("list_dashboard_versions", [404, 404, 404, 404]),
    ("list_dashboards", [200, 200, 404, 200]),
    ("list_saved_queries", [200, 200, 404, 200]),
    ("list_saved_query_versions", [404, 404, 404, 404]),
    ("restore_dashboard", [404, 404, 404, 404]),
    ("restore_saved_query", [404, 404, 404, 404]),
    ("update_dashboard", [404, 404, 404, 404]),
    ("update_saved_query", [404, 404, 404, 404]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    // As a webhook: a dashboard, a saved query and the number of one of their versions.
    w.name("dashboard", DashboardId::from_uuid(Uuid::new_v4()));
    w.name("saved_query", SavedQueryId::from_uuid(Uuid::new_v4()));
    w.name("number", 1);
    Ok(())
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
        _ => return None,
    })
}
