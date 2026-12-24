// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table's metadata file (Iceberg table spec, "Table Metadata Fields") as the commit path reads and changes
//! it. The document is kept whole as JSON, so a round trip loses no field this module does not know; the
//! accessors read the fields the requirements (step 3) and the updates (step 4) need, with the defaults Iceberg's
//! own parser gives a format-version 1 file that lacks them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The partition field id Iceberg counts from when a table has no partition field yet.
const PARTITION_DATA_ID_START_MINUS_ONE: i64 = 999;

/// The metadata of one table, whole.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TableMetadata(Map<String, Value>);

impl From<Map<String, Value>> for TableMetadata {
    fn from(map: Map<String, Value>) -> Self {
        Self(map)
    }
}

impl TableMetadata {
    /// Reads a metadata document; `None` when it is not a JSON object.
    #[must_use]
    pub fn from_value(value: Value) -> Option<Self> {
        match value {
            Value::Object(map) => Some(Self(map)),
            _ => None,
        }
    }

    /// The document as JSON.
    #[must_use]
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    /// The document as JSON, to change.
    pub fn as_map_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.0
    }

    fn int(&self, key: &str) -> Option<i64> {
        self.0.get(key).and_then(Value::as_i64)
    }

    /// `table-uuid`.
    #[must_use]
    pub fn table_uuid(&self) -> Option<&str> {
        self.0.get("table-uuid").and_then(Value::as_str)
    }

    /// `location`.
    #[must_use]
    pub fn location(&self) -> Option<&str> {
        self.0.get("location").and_then(Value::as_str)
    }

    /// `last-column-id`.
    #[must_use]
    pub fn last_column_id(&self) -> Option<i64> {
        self.int("last-column-id")
    }

    /// `current-schema-id`; a version 1 file without it has its single `schema`'s id, or 0.
    #[must_use]
    pub fn current_schema_id(&self) -> i64 {
        self.int("current-schema-id").unwrap_or_else(|| {
            self.0
                .get("schema")
                .and_then(|s| s.get("schema-id"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
        })
    }

    /// The field ids of the current schema, nested fields, list elements and map keys and values included.
    #[must_use]
    pub fn current_field_ids(&self) -> BTreeSet<i64> {
        self.current_field_types().into_keys().collect()
    }

    /// The type of every field of the current schema by field id, as [`TableMetadata::current_field_ids`] walks it:
    /// a primitive type's name as written, or `struct`, `list` or `map`.
    #[must_use]
    pub fn current_field_types(&self) -> BTreeMap<i64, String> {
        let mut types = BTreeMap::new();
        if let Some(Value::Object(schema)) = self.current_schema() {
            collect_field_types(schema, &mut types);
        }
        types
    }

    fn current_schema(&self) -> Option<&Value> {
        let current = self.current_schema_id();
        self.0
            .get("schemas")
            .and_then(Value::as_array)
            .and_then(|all| {
                all.iter()
                    .find(|s| s.get("schema-id").and_then(Value::as_i64).unwrap_or(0) == current)
            })
            .or_else(|| self.0.get("schema"))
    }

    /// The columns of the current schema, nested ones included: names, types and order, without nullability,
    /// docs or field ids.
    #[must_use]
    pub fn current_shape(&self) -> Value {
        self.current_schema()
            .and_then(|schema| schema.get("fields"))
            .map_or(Value::Null, shape)
    }

    /// `last-partition-id`; without it, the highest field id of the partition specs, or 999.
    #[must_use]
    pub fn last_partition_id(&self) -> i64 {
        self.int("last-partition-id").unwrap_or_else(|| {
            let specs = self
                .0
                .get("partition-specs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| s.get("fields").and_then(Value::as_array))
                .flatten();
            let single = self
                .0
                .get("partition-spec")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            specs
                .chain(single)
                .filter_map(|f| f.get("field-id").and_then(Value::as_i64))
                .fold(PARTITION_DATA_ID_START_MINUS_ONE, i64::max)
        })
    }

    /// `default-spec-id`; 0 without it.
    #[must_use]
    pub fn default_spec_id(&self) -> i64 {
        self.int("default-spec-id").unwrap_or(0)
    }

    /// `default-sort-order-id`; 0 without it.
    #[must_use]
    pub fn default_sort_order_id(&self) -> i64 {
        self.int("default-sort-order-id").unwrap_or(0)
    }

    /// `current-snapshot-id`; `None` for a table without one (absent, null or -1).
    #[must_use]
    pub fn current_snapshot_id(&self) -> Option<i64> {
        self.int("current-snapshot-id").filter(|id| *id != -1)
    }

    /// The snapshot a branch or tag points at. A file without `refs` has a `main` branch at the current
    /// snapshot, as Iceberg's parser reads it.
    #[must_use]
    pub fn ref_snapshot_id(&self, name: &str) -> Option<i64> {
        match self.0.get("refs").and_then(Value::as_object) {
            Some(refs) => refs
                .get(name)
                .and_then(|r| r.get("snapshot-id"))
                .and_then(Value::as_i64),
            None if name == "main" => self.current_snapshot_id(),
            None => None,
        }
    }
}

fn type_name(ty: Option<&Value>) -> String {
    match ty {
        Some(Value::String(name)) => name.clone(),
        Some(Value::Object(nested)) => type_name(nested.get("type")),
        _ => String::new(),
    }
}

fn collect_field_types(ty: &Map<String, Value>, types: &mut BTreeMap<i64, String>) {
    for (id_key, key) in [
        ("element-id", "element"),
        ("key-id", "key"),
        ("value-id", "value"),
    ] {
        if let Some(id) = ty.get(id_key).and_then(Value::as_i64) {
            types.insert(id, type_name(ty.get(key)));
        }
        if let Some(Value::Object(inner)) = ty.get(key) {
            collect_field_types(inner, types);
        }
    }
    for field in ty
        .get("fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        if let Some(id) = field.get("id").and_then(Value::as_i64) {
            types.insert(id, type_name(field.get("type")));
        }
        if let Some(Value::Object(inner)) = field.get("type") {
            collect_field_types(inner, types);
        }
    }
}

/// A schema's `fields` or a type, with only what [`TableMetadata::current_shape`] compares.
fn shape(of: &Value) -> Value {
    const COMPARED: [&str; 6] = ["name", "type", "fields", "element", "key", "value"];
    match of {
        Value::Array(all) => Value::Array(all.iter().map(shape).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| COMPARED.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), shape(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn md(value: Value) -> TableMetadata {
        TableMetadata::from_value(value).unwrap_or_else(|| TableMetadata(Map::new()))
    }

    #[test]
    fn a_round_trip_keeps_every_field() {
        let doc = json!({"format-version": 2, "table-uuid": "u", "x-unknown": {"a": [1, 2]}});
        let m: TableMetadata =
            serde_json::from_value(doc.clone()).unwrap_or_else(|_| md(json!({})));
        assert_eq!(serde_json::to_value(&m).ok(), Some(doc));
        assert_eq!(m.table_uuid(), Some("u"));
        assert!(TableMetadata::from_value(json!([1])).is_none());
    }

    #[test]
    fn version_2_fields_are_read_as_written() {
        let m = md(json!({
            "location": "s3://b/t", "last-column-id": 7, "current-schema-id": 3, "last-partition-id": 1004,
            "default-spec-id": 2, "default-sort-order-id": 1, "current-snapshot-id": 55,
            "refs": {"main": {"snapshot-id": 55, "type": "branch"}, "t1": {"snapshot-id": 9, "type": "tag"}}
        }));
        assert_eq!(m.location(), Some("s3://b/t"));
        assert_eq!(m.last_column_id(), Some(7));
        assert_eq!(m.current_schema_id(), 3);
        assert_eq!(m.last_partition_id(), 1004);
        assert_eq!(m.default_spec_id(), 2);
        assert_eq!(m.default_sort_order_id(), 1);
        assert_eq!(m.current_snapshot_id(), Some(55));
        assert_eq!(m.ref_snapshot_id("main"), Some(55));
        assert_eq!(m.ref_snapshot_id("t1"), Some(9));
        assert_eq!(m.ref_snapshot_id("nope"), None);
    }

    #[test]
    fn version_1_files_get_the_parsers_defaults() {
        let m = md(json!({
            "schema": {"schema-id": 4}, "current-snapshot-id": -1,
            "partition-spec": [{"field-id": 1001}, {"field-id": 1000}]
        }));
        assert_eq!(m.current_schema_id(), 4);
        assert_eq!(m.last_partition_id(), 1001);
        assert_eq!(m.default_spec_id(), 0);
        assert_eq!(m.default_sort_order_id(), 0);
        assert_eq!(m.current_snapshot_id(), None);
        assert_eq!(m.ref_snapshot_id("main"), None);

        let m = md(
            json!({"current-snapshot-id": 8, "partition-specs": [{"fields": [{"field-id": 1002}]}]}),
        );
        assert_eq!(m.current_schema_id(), 0);
        assert_eq!(m.last_partition_id(), 1002);
        assert_eq!(m.ref_snapshot_id("main"), Some(8));
        assert_eq!(md(json!({})).last_partition_id(), 999);
    }

    #[test]
    fn the_map_can_be_changed() {
        let mut m = md(json!({}));
        m.as_map_mut().insert("location".into(), json!("s3://b/u"));
        assert_eq!(m.as_map().len(), 1);
        assert_eq!(m.location(), Some("s3://b/u"));
    }

    #[test]
    fn the_shape_is_names_types_and_order() {
        let of = |fields: Value| {
            TableMetadata::from_value(json!({"schemas": [{"schema-id": 0, "fields": fields}]}))
                .map(|m| m.current_shape())
        };
        let a = json!({"id": 1, "name": "a", "required": true, "type": "int"});
        let b = json!({"id": 2, "name": "b", "required": false,
                       "type": {"type": "list", "element-id": 3, "element": "int", "element-required": true}});
        let base = of(json!([a, b]));
        let relaxed = json!({"id": 9, "name": "a", "required": false, "type": "int", "doc": "d"});
        assert_eq!(base, of(json!([relaxed, b])));
        assert_ne!(base, of(json!([b, a])));
        assert_ne!(base, of(json!([a])));
        let renamed = json!({"id": 1, "name": "c", "required": true, "type": "int"});
        assert_ne!(base, of(json!([renamed, b])));
        let widened = json!({"id": 2, "name": "b", "required": false,
                             "type": {"type": "list", "element-id": 3, "element": "long", "element-required": true}});
        assert_ne!(base, of(json!([a, widened])));
    }
}
