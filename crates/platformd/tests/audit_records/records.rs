// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The audit trail and the alert rules.

use krishiv_platform_store::records::audit::RecordTable;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "records",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        let (ravi, _) = run.w.ravi().await?;
        trail(run, ravi).await?;
        alert_rule(run).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 7] = [
    "create_alert_rule",
    "delete_alert_rule",
    "get_audit_record",
    "get_org_audit_record",
    "search_audit",
    "search_org_audit",
    "update_alert_rule",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 4] = [
    // A read that fails answered nothing and leaves no record.
    "get_audit_record",
    "get_org_audit_record",
    // As `get_audit_record`.
    "search_audit",
    "search_org_audit",
];

/// The trail, and a record of it that is another person's: Ravi's, of the calls about him.
async fn trail(run: &mut Run<'_>, ravi: Uuid) -> TestResult {
    run.w.new_records().await?;
    for (table, search, get) in [
        (RecordTable::Workspace, "search_audit", "get_audit_record"),
        (
            RecordTable::Organization,
            "search_org_audit",
            "get_org_audit_record",
        ),
    ] {
        let his = run.w.record_of(ravi, table).await?;
        let listed = run.made(search, to("")).await?;
        let found = listed["items"]
            .as_array()
            .and_then(|all| {
                all.iter()
                    .find(|r| r["id"].as_str().is_some_and(|id| id.ends_with(&his)))
            })
            .ok_or_else(|| format!("no record of Ravi's: {listed}"))?;
        assert_eq!(found["principal"]["name"], "Ravi");
        run.made(get, to(&text(found, "id")?)).await?;
    }
    Ok(())
}

/// An alert rule.
async fn alert_rule(run: &mut Run<'_>) -> TestResult {
    let rule = json!({"name": "Slow", "kind": "query_long", "params": {"seconds": 60}});
    let made = run.made("create_alert_rule", with("", rule)).await?;
    let rule = text(&made, "id")?;
    run.fails(
        "create_alert_rule",
        with("", json!({"name": "", "kind": "query_long"})),
    )
    .await?;
    run.made("update_alert_rule", with(&rule, json!({"enabled": false})))
        .await?;
    run.fails("update_alert_rule", stale(&rule, json!({"enabled": true})))
        .await?;
    run.fails("delete_alert_rule", stale(&rule, Value::Null))
        .await?;
    run.made("delete_alert_rule", to(&rule)).await?;
    Ok(())
}
