// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Computes, their policies and tokens, and the statements they run.

use krishiv_platform_types::{ComputePolicyId, PlatformId as _, ReportTokenId};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("cancel_statement", [404, 404, 404, 200]),
    ("close_compute_session", [403, 409, 404, 409]),
    ("cancel_compute_query", [403, 409, 404, 409]),
    ("create_compute_policy", [403, 403, 404, 201]),
    ("delete_compute_policy", [403, 403, 404, 404]),
    ("get_compute_policy", [403, 403, 404, 404]),
    ("get_compute_capabilities", [200, 200, 404, 200]),
    ("get_compute_workload", [409, 409, 404, 409]),
    // The served install has no install authority here.
    ("get_trust_roots", [503, 503, 404, 503]),
    ("get_network_allowlist", [403, 403, 404, 200]),
    // The walk's `If-Match` is no version of the list.
    ("put_network_allowlist", [403, 403, 404, 412]),
    ("test_network_allowlist", [403, 403, 404, 200]),
    ("list_compute_policies", [403, 403, 404, 200]),
    ("list_compute_policy_compliance", [403, 403, 404, 200]),
    ("update_compute_policy", [403, 403, 404, 404]),
    ("create_compute", [403, 403, 404, 201]),
    // A compute the platform runs reports nothing itself.
    ("create_compute_report_token", [403, 403, 404, 409]),
    ("list_compute_report_tokens", [403, 403, 404, 409]),
    ("revoke_compute_report_token", [403, 403, 404, 409]),
    ("create_compute_token", [404, 503, 404, 503]),
    // No member of the compute runs, so the admin's answer is `409 STATEMENTS_UNAVAILABLE` (reason `no_member`).
    ("create_statement_token", [404, 409, 404, 409]),
    ("delete_compute", [403, 403, 404, 412]),
    ("get_compute", [200, 200, 404, 200]),
    ("get_statement", [404, 404, 404, 200]),
    ("get_statement_result", [404, 404, 404, 409]),
    ("list_compute_auto_decisions", [200, 200, 404, 200]),
    ("list_compute_events", [200, 200, 404, 200]),
    ("list_compute_queries", [403, 409, 404, 409]),
    ("list_compute_sessions", [403, 409, 404, 409]),
    ("list_compute_sizes", [200, 200, 404, 200]),
    ("list_computes", [200, 200, 404, 200]),
    ("resize_compute", [403, 403, 404, 202]),
    ("restart_compute", [403, 403, 404, 409]),
    ("run_statement", [404, 200, 404, 200]),
    ("start_compute", [403, 202, 404, 202]),
    ("stop_compute", [403, 403, 404, 202]),
    ("update_compute", [403, 403, 404, 412]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    let compute = w
        .make(
            boss,
            "/w/{ws}/computes",
            json!({"name": "etl", "size": "XS"}),
        )
        .await?;
    w.name("compute", "etl");
    // The statement token's path names the compute by its id only.
    let compute = compute["id"].as_str().ok_or("a compute without an id")?;
    w.name("create_statement_token.compute", compute);
    let ran = w
        .make(
            boss,
            "/w/{ws}/statements",
            json!({"compute": "etl", "text": "SELECT 1", "wait_timeout": 0}),
        )
        .await?;
    w.name(
        "statement",
        ran["id"].as_str().ok_or_else(|| ran.to_string())?,
    );
    w.name("query", Uuid::new_v4());
    w.name("policy", ComputePolicyId::from_uuid(Uuid::new_v4()));
    w.name(
        "revoke_compute_report_token.token",
        ReportTokenId::from_uuid(Uuid::new_v4()),
    );
    Ok(())
}

/// See [`Area::body`].
fn body(w: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_compute" => json!({"name": "mine", "size": "XS"}),
        "update_compute" => json!({"idle_timeout": 120}),
        "resize_compute" => json!({"size": "S"}),
        // The compute has no member here: waiting for the statement would spend the default 10 seconds on each
        // caller it takes, of the 60 the test has.
        "run_statement" => json!({"compute": "etl", "text": "SELECT 1", "wait_timeout": 0}),
        "create_compute_report_token" => json!({}),
        "create_compute_policy" => json!({"subject": w.named["person"], "max_size": "S"}),
        "update_compute_policy" => json!({"max_size": "XS"}),
        "put_network_allowlist" => json!({"mode": "off", "entries": []}),
        "test_network_allowlist" => json!({"address": "203.0.113.7"}),
        _ => return None,
    })
}
