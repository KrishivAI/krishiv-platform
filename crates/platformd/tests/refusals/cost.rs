// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Budgets and cost tags.

use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: EMPTY,
    query: |_, _| None,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("create_budget", [403, 403, 404, 201]),
    ("declare_cost_tags", [403, 403, 403, 412]),
    ("delete_budget", [403, 403, 404, 412]),
    ("get_budget", [404, 404, 404, 200]),
    ("get_budget_status", [404, 404, 404, 200]),
    ("get_cost_tags", [200, 200, 200, 200]),
    ("get_size_advice", [403, 403, 404, 200]),
    ("get_usage_forecast", [403, 403, 404, 200]),
    ("list_budgets", [200, 200, 404, 200]),
    ("update_budget", [403, 403, 404, 412]),
];

/// See [`Area::empty`].
const EMPTY: &[(&str, &[usize])] = &[("list_budgets", &[0, 1])];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    let made = w
            .make(
                boss,
                "/w/{ws}/budgets",
                json!({"name": "all", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100}),
            )
            .await?;
    w.name(
        "budget",
        made["id"].as_str().ok_or_else(|| made.to_string())?,
    );
    Ok(())
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "create_budget" => json!({
            "name": "walked", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100,
        }),
        "update_budget" => json!({"amount": 200}),
        "declare_cost_tags" => json!({"keys": [{"key": "team"}]}),
        _ => return None,
    })
}
