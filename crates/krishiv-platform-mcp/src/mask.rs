// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Literals of the SQL a context tool answers, hidden ([`mask_literals`]) from a caller whose workspace keeps row
//! values back. The SQL of a verified query is stored as written.

use krishiv_platform_types::sql_mask::mask_literals;
use serde_json::Value;

/// Replaces the literals of every `sql` string in `value` with `?`: a context answer names a statement's SQL so.
pub(crate) fn mask_verified_queries(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(sql)) = map.get_mut("sql") {
                *sql = mask_literals(sql);
            }
            map.values_mut().for_each(mask_verified_queries);
        }
        Value::Array(items) => items.iter_mut().for_each(mask_verified_queries),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::mask_verified_queries;
    use serde_json::json;

    #[test]
    fn only_sql_strings_change() {
        let mut answer = json!({ "items": [
            { "question": "Which orders of 2024?", "sql": "SELECT 1", "id": "a" },
            { "name": "churn", "definition": "no order in 90 days" },
            { "sql": "SELECT 'Ann'" },
        ]});
        mask_verified_queries(&mut answer);
        assert_eq!(answer["items"][0]["sql"], "SELECT ?");
        assert_eq!(answer["items"][0]["question"], "Which orders of 2024?");
        assert_eq!(answer["items"][1]["definition"], "no order in 90 days");
        assert_eq!(answer["items"][2]["sql"], "SELECT ?");
    }
}
