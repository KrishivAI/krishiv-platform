// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit trail, the query history, alert rules and lineage.

use krishiv_platform_types::{PersonId, PlatformId as _};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: EMPTY,
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("create_alert_rule", [403, 403, 404, 201]),
    ("delete_alert_rule", [403, 403, 404, 404]),
    ("get_alert_rule", [404, 404, 404, 404]),
    ("get_audit_record", [404, 404, 404, 404]),
    ("get_failure_causes", [200, 200, 404, 200]),
    ("get_install_audit_record", [403, 403, 403, 404]),
    ("get_lineage_graph", [404, 404, 404, 200]),
    ("get_lineage_impact", [404, 404, 404, 200]),
    ("get_lineage_used_by", [404, 404, 404, 200]),
    ("get_org_audit_digests", [403, 403, 403, 404]),
    ("get_org_audit_record", [403, 403, 403, 404]),
    ("get_query", [404, 404, 404, 200]),
    ("list_alert_rules", [200, 200, 404, 200]),
    ("list_queries", [200, 200, 404, 200]),
    ("search_audit", [200, 200, 404, 200]),
    ("search_install_audit", [403, 403, 403, 200]),
    ("search_org_audit", [403, 403, 403, 200]),
    ("update_alert_rule", [403, 403, 404, 404]),
];

/// See [`Area::empty`].
const EMPTY: &[(&str, &[usize])] = &[("list_queries", &[0, 1])];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    w.name(
        "record",
        "aud_20261212_00000000-0000-0000-0000-000000000000",
    );
    let admin = PersonId::from_uuid(w.admin).to_string();
    w.plant(&format!(
            "WITH made AS (INSERT INTO query_history (org_id, workspace_id, compute_id, compute_name, session_id, \
             query_id, ended_at, member_id, principal_id, principal_name, principal_kind, state, wall_ns, seq, \
             ended_by) \
             SELECT $1, $2, id::text, 'etl', 's', 'q1', now(), 'm', '{admin}', 'Asha Rao', 'person', 'finished', 1, 1, \
             'engine' FROM computes WHERE org_id = $1 AND workspace_id = $2 RETURNING 1) \
             SELECT $3::uuid FROM made"
        ))
        .await?;
    w.name("query_id", "q1");
    // A day without digests: the task has not run.
    w.name("day", "2026-12-12");
    // As a webhook: a rule that is not there.
    w.name("rule", krishiv_platform_records::alerts::new_rule_id());
    Ok(())
}

/// See [`Area::query`]. The node is the catalog area's table.
fn query(w: &World, operation: &str) -> Option<String> {
    let table = || w.named.get("id").map_or("", String::as_str);
    Some(match operation {
        "get_lineage_graph" => format!("?node=table:{}", table()),
        "get_lineage_impact" => format!("?node=table:{}&change=drop", table()),
        "get_lineage_used_by" => format!("?node=table:{}", table()),
        _ => return None,
    })
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_alert_rule" => {
            json!({"name": "walked", "kind": "query_long", "params": {"seconds": 60}})
        }
        "update_alert_rule" => json!({"enabled": false}),
        _ => return None,
    })
}
