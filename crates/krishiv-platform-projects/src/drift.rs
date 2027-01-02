// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What differs in the workspace from what was last deployed to a target: fields edited and objects deleted outside
//! the project. A read: nothing is stored or changed.

use std::collections::BTreeSet;

use krishiv_platform_api::{store_error, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::secret_match::{
    SECRET_NAME_PLACEHOLDER, find_secret, find_secret_argument, is_secret_name,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::compare::Held;
use crate::plan::Kinds;
use crate::planned::declared;
use crate::reads::{Found, ProjectDeployment, current, object_text};

/// What differs in the workspace from what was last deployed to a target.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ProjectDrift {
    /// The deployment in force. Null before the first.
    pub deployment: Option<ProjectDeployment>,
    /// When the workspace was read.
    #[schema(format = DateTime)]
    pub checked_at: String,
    /// The objects that differ, by address.
    pub items: Vec<ProjectDriftItem>,
}

/// An object that was changed outside the project since it was last deployed.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ProjectDriftItem {
    /// Its address in the project, `kind/name`.
    pub address: String,
    /// The object's id, or null when it is gone.
    pub object_id: Option<String>,
    /// `edited`: fields differ. `deleted`: the object is gone.
    pub change: String,
    /// The fields that differ. Empty when the object is gone.
    pub fields: Vec<ProjectDriftField>,
}

/// A field that differs.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ProjectDriftField {
    /// Its name. Where the name itself looks like a secret, a fixed text that several fields of an object can have.
    pub name: String,
    /// Whether the values are left out: both are null then. True for every field of a secret, and wherever either
    /// value, the field's name or a name inside a value is one a plan would refuse as a secret.
    pub hidden: bool,
    /// The value as last deployed. Null when it was not set; a field that is null on one side and absent on the other
    /// is not listed.
    pub deployed: Value,
    /// The value now. Null when it is not set.
    pub now: Value,
}

/// The drift of the target `found`, as `kinds` read its objects now. `tx` is the snapshot `found` was read in, so a
/// deployment that runs meanwhile does not show. An object that the last deployment did not declare is left out: every
/// field of it can be edited.
///
/// # Errors
/// `503` (`unavailable`) for a declared object of a kind this platform does not serve. The store refused.
pub async fn read(
    tx: &mut TenantTx,
    kinds: &Kinds,
    found: &Found,
) -> Result<ProjectDrift, ApiError> {
    let deployment = current(tx, found).await?;
    let micros: i64 = sqlx::query_scalar("SELECT (extract(epoch FROM now()) * 1000000)::bigint")
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| store_error(e.into()))?;
    let items = match (found.row, &deployment) {
        (Some(row), Some(_)) => items(&declared(tx, kinds, row).await?),
        _ => Vec::new(),
    };
    Ok(ProjectDrift {
        deployment,
        checked_at: time_text(micros)?,
        items,
    })
}

/// The objects of `held` that differ, in the order given.
fn items(held: &[Held]) -> Vec<ProjectDriftItem> {
    held.iter().filter_map(item).collect()
}

fn item(h: &Held) -> Option<ProjectDriftItem> {
    let Some(now) = &h.now else {
        return Some(ProjectDriftItem {
            address: h.address.clone(),
            object_id: None,
            change: "deleted".to_owned(),
            fields: Vec::new(),
        });
    };
    let names: BTreeSet<&String> = h.applied.keys().chain(now.fields.keys()).collect();
    let fields: Vec<ProjectDriftField> = names
        .into_iter()
        .filter_map(|name| {
            let deployed = h.applied.get(name).unwrap_or(&Value::Null);
            let now = now.fields.get(name).unwrap_or(&Value::Null);
            (deployed != now).then(|| field(&h.kind, name, deployed, now))
        })
        .collect();
    (!fields.is_empty()).then(|| ProjectDriftItem {
        address: h.address.clone(),
        object_id: Some(object_text(&h.address, h.id)),
        change: "edited".to_owned(),
        fields,
    })
}

fn field(kind: &str, name: &str, deployed: &Value, now: &Value) -> ProjectDriftField {
    let hidden = kind == "secret" || looks_secret(name, deployed) || looks_secret(name, now);
    let shown = |value: &Value| if hidden { Value::Null } else { value.clone() };
    ProjectDriftField {
        name: if find_secret(name).is_some() {
            SECRET_NAME_PLACEHOLDER.to_owned()
        } else {
            name.to_owned()
        },
        hidden,
        deployed: shown(deployed),
        now: shown(now),
    }
}

/// Whether the field `name` with `value` is one to keep back: by its name, or by any name or text inside the value.
fn looks_secret(name: &str, value: &Value) -> bool {
    let argument: Map<String, Value> = [(name.to_owned(), value.clone())].into_iter().collect();
    is_secret_name(name) || names_a_secret(value) || find_secret_argument(&argument).is_some()
}

/// Whether `value` holds, at any depth, a name that says its value is a credential.
fn names_a_secret(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(name, inner)| is_secret_name(name) || names_a_secret(inner)),
        Value::Array(items) => items.iter().any(names_a_secret),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::compare::{Current, Fields};

    fn fields(value: Value) -> Fields {
        value
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect()
    }

    fn held(address: &str, applied: Value, now: Option<Value>) -> Held {
        Held {
            address: address.to_owned(),
            kind: address.split('/').next().unwrap_or_default().to_owned(),
            id: Uuid::from_u128(1),
            declared: true,
            applied: fields(applied),
            now: now.map(|now| Current {
                version: "v".to_owned(),
                fields: fields(now),
            }),
        }
    }

    fn differing(name: &str, deployed: Value, now: Value) -> ProjectDriftField {
        ProjectDriftField {
            name: name.to_owned(),
            hidden: false,
            deployed,
            now,
        }
    }

    #[test]
    fn a_field_that_differs_is_listed_and_null_is_as_good_as_absent() {
        let h = held(
            "schema/w.a",
            json!({"comment": "a", "gone": 1, "null": null, "same": 2}),
            Some(json!({"comment": "b", "new": true, "other": null, "same": 2})),
        );
        let found = items(&[h]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].change, "edited");
        assert_eq!(found[0].object_id, Some(Uuid::from_u128(1).to_string()));
        assert_eq!(
            found[0].fields,
            [
                differing("comment", json!("a"), json!("b")),
                differing("gone", json!(1), Value::Null),
                differing("new", Value::Null, json!(true)),
            ]
        );
    }

    #[test]
    fn a_dropped_object_is_deleted_and_what_is_the_same_is_left_out() {
        let dropped = held("schema/w.dropped", json!({"comment": "a"}), None);
        let same = held("schema/w.same", json!({"c": null}), Some(json!({})));
        assert_eq!(
            items(&[dropped, same]),
            [ProjectDriftItem {
                address: "schema/w.dropped".to_owned(),
                object_id: None,
                change: "deleted".to_owned(),
                fields: Vec::new(),
            }]
        );
    }

    #[test]
    fn values_that_look_secret_are_left_out() {
        let secret = held("secret/s", json!({"note": "a"}), Some(json!({"note": "b"})));
        let named = held(
            "job/j",
            json!({"password": "a", "args": {"api_key": "x"}, "steps": []}),
            Some(json!({"password": "b", "args": {}, "steps": [{"env": {"db_password": "y"}}]})),
        );
        let found = items(&[secret, named]);
        let all: Vec<&ProjectDriftField> = found.iter().flat_map(|i| &i.fields).collect();
        assert_eq!(all.len(), 4);
        for field in all {
            assert!(field.hidden, "{}", field.name);
            assert_eq!(
                (&field.deployed, &field.now),
                (&Value::Null, &Value::Null),
                "{}",
                field.name
            );
        }
    }
}
