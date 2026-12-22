// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the browse routes answer from an Iceberg document: the columns of its current schema with their types as
//! Spark SQL writes them, and each snapshot's operation.

use std::collections::BTreeMap;

use serde_json::Value;

use super::wire::{CatalogColumn, dotted};
use crate::iceberg::commit::metadata::TableMetadata;

/// The columns of the metadata's current schema; `None` when it holds no such schema.
pub(super) fn of_table(metadata: &TableMetadata) -> Option<Vec<CatalogColumn>> {
    let id = metadata.current_schema_id();
    let map = metadata.as_map();
    let schema = map
        .get("schemas")
        .and_then(Value::as_array)
        .and_then(|all| {
            all.iter()
                .find(|s| s.get("schema-id").and_then(Value::as_i64) == Some(id))
        })
        // Format version 1 may hold the one schema only.
        .or_else(|| map.get("schema"))?;
    of_schema(schema)
}

/// The columns of an Iceberg schema; `None` when it is not one.
pub(super) fn of_schema(schema: &Value) -> Option<Vec<CatalogColumn>> {
    schema
        .get("fields")?
        .as_array()?
        .iter()
        .map(|field| {
            Some(CatalogColumn {
                name: field.get("name")?.as_str()?.to_owned(),
                data_type: spark_type(field.get("type")?)?,
                nullable: field.get("required").and_then(Value::as_bool) != Some(true),
                comment: field.get("doc").and_then(Value::as_str).map(str::to_owned),
                masked: false,
                field: None,
                measure: None,
            })
        })
        .collect()
}

/// Says of each column which of a metric view's fields it is: the columns are its dimensions, then its measures, in
/// the order of `details`, whatever names the view gave them.
pub(super) fn name_fields(columns: &mut [CatalogColumn], details: &Value) {
    let of = |key: &str| {
        details
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let fields = of("dimensions")
        .map(|f| (f, false))
        .chain(of("measures").map(|f| (f, true)));
    for (column, (field, measure)) in columns.iter_mut().zip(fields) {
        column.field = field.get("name").and_then(Value::as_str).map(str::to_owned);
        column.measure = measure.then_some(true);
    }
}

/// The type as Spark's Iceberg connector reads it (`TypeToSparkType`); a type it does not read keeps Iceberg's word.
fn spark_type(of: &Value) -> Option<String> {
    if let Some(word) = of.as_str() {
        return Some(match word {
            "long" => "bigint".to_owned(),
            "timestamp" => "timestamp_ntz".to_owned(),
            "timestamptz" => "timestamp".to_owned(),
            "uuid" => "string".to_owned(),
            "unknown" => "void".to_owned(),
            w if w.starts_with("fixed[") => "binary".to_owned(),
            w if w.starts_with("decimal(") => w.replace(' ', ""),
            w => w.to_owned(),
        });
    }
    match of.get("type")?.as_str()? {
        "struct" => {
            let fields: Option<Vec<String>> = of
                .get("fields")?
                .as_array()?
                .iter()
                .map(|f| {
                    let name = dotted(&[f.get("name")?.as_str()?.to_owned()]);
                    Some(format!("{name}:{}", spark_type(f.get("type")?)?))
                })
                .collect();
            Some(format!("struct<{}>", fields?.join(",")))
        }
        "list" => Some(format!("array<{}>", spark_type(of.get("element")?)?)),
        "map" => Some(format!(
            "map<{},{}>",
            spark_type(of.get("key")?)?,
            spark_type(of.get("value")?)?
        )),
        _ => None,
    }
}

/// The operation of each snapshot the metadata still holds, by snapshot id.
pub(super) fn operations(metadata: &TableMetadata) -> BTreeMap<i64, String> {
    metadata
        .as_map()
        .get("snapshots")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let operation = s.get("summary")?.get("operation")?.as_str()?;
            Some((s.get("snapshot-id")?.as_i64()?, operation.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_columns_are_the_current_schemas_in_spark_types() {
        let field =
            |name: &str, of: Value| json!({"id": 1, "name": name, "required": false, "type": of});
        let metadata = TableMetadata::from_value(json!({
            "current-schema-id": 1,
            "schemas": [
                {"schema-id": 0, "fields": [field("old", json!("int"))]},
                {"schema-id": 1, "fields": [
                    {"id": 1, "name": "id", "required": true, "type": "long", "doc": "the key"},
                    field("d", json!("decimal(10, 2)")),
                    field("n", json!("timestamp")),
                    field("z", json!("timestamptz")),
                    field("u", json!("uuid")),
                    field("f", json!("fixed[16]")),
                    field("v", json!("unknown")),
                    field("l", json!({"type": "list", "element": "string"})),
                    field("m", json!({"type": "map", "key": "string", "value": "double"})),
                    field("s", json!({"type": "struct", "fields": [
                        field("a b", json!("int")), field("c", json!("date"))]})),
                ]},
            ],
        }));
        let columns = metadata.as_ref().and_then(of_table).unwrap_or_default();
        let types: Vec<&str> = columns.iter().map(|c| c.data_type.as_str()).collect();
        assert_eq!(
            types,
            [
                "bigint",
                "decimal(10,2)",
                "timestamp_ntz",
                "timestamp",
                "string",
                "binary",
                "void",
                "array<string>",
                "map<string,double>",
                "struct<`a b`:int,c:date>",
            ]
        );
        assert!(!columns[0].nullable && columns[1].nullable);
        assert_eq!(columns[0].comment.as_deref(), Some("the key"));
    }

    #[test]
    fn a_version_1_file_may_hold_one_schema_and_a_broken_one_none() {
        let one = TableMetadata::from_value(json!({
            "schema": {"fields": [{"id": 1, "name": "a", "required": true, "type": "int"}]},
        }));
        assert_eq!(one.as_ref().and_then(of_table).map(|c| c.len()), Some(1));
        let broken = json!({"fields": [{"id": 1, "name": "a", "type": {"type": "tuple"}}]});
        assert_eq!(of_schema(&broken), None);
        assert_eq!(of_schema(&json!({})), None);
    }

    #[test]
    fn an_operation_is_its_snapshots() {
        let metadata = TableMetadata::from_value(json!({"snapshots": [
            {"snapshot-id": 7, "summary": {"operation": "append"}}, {"snapshot-id": 8},
        ]}));
        let all = metadata.as_ref().map(operations).unwrap_or_default();
        assert_eq!(all, BTreeMap::from([(7, "append".to_owned())]));
    }
}
