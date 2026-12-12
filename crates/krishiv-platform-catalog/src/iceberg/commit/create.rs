// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A new table's first metadata, by the rules of Iceberg's `TableMetadata.newTableMetadata`: the client's schema
//! gets fresh field ids from 1 (`AssignFreshIds`: a struct's fields first, then each field's type in order; a
//! map's key and value ids both before either type), its partition spec and sort order follow their source columns
//! to the new ids (spec fields from 1000, the unsorted order id 0, a sorted one 1), `format-version` comes from
//! the property of that name (default 2) and the reserved properties are not kept.
//!
//! Both creates are expressed as the updates a client sends for a staged create's first commit
//! ([`creation_updates`]), applied by [`super::updates::apply`] to [`empty`], so there is one builder; [`finish`]
//! then refuses metadata a table cannot have (no current schema, spec or sort order) and fills the fields a first
//! metadata file carries.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::updates::{InvalidUpdate, MAX_FORMAT_VERSION, Update};

/// The format version of a table whose create names none (Iceberg 1.10's `DEFAULT_TABLE_FORMAT_VERSION`).
pub const DEFAULT_FORMAT_VERSION: i64 = 2;

/// The Parquet codec property a new table persists when its create names none (Iceberg 1.4.0 and later).
const PARQUET_COMPRESSION: &str = "write.parquet.compression-codec";
/// Its value: `PARQUET_COMPRESSION_DEFAULT_SINCE_1_4_0`.
const PARQUET_COMPRESSION_DEFAULT: &str = "zstd";

/// The first field id of a new schema.
const FIRST_FIELD_ID: i64 = 1;

/// Properties a table's metadata answers from its own fields, never from `properties` (Iceberg's
/// `TableProperties.RESERVED_PROPERTIES`).
const RESERVED_PROPERTIES: &[&str] = &[
    "format-version",
    "uuid",
    "snapshot-count",
    "current-snapshot-id",
    "current-snapshot-summary",
    "current-snapshot-timestamp-ms",
    "current-schema",
    "default-partition-spec",
    "default-sort-order",
];

/// What `createTable` asks for, as the request carries it.
#[derive(Debug, Clone, Default)]
pub struct NewTable {
    /// The schema (Iceberg JSON); its field ids are the client's and are replaced.
    pub schema: Map<String, Value>,
    /// The partition spec; `None` is unpartitioned.
    pub spec: Option<Map<String, Value>>,
    /// The sort order; `None` is unsorted.
    pub order: Option<Map<String, Value>>,
    /// The table properties.
    pub properties: BTreeMap<String, String>,
}

fn invalid(what: impl Into<String>) -> InvalidUpdate {
    InvalidUpdate(what.into())
}

/// The format version a create asks for: the `format-version` property, else [`DEFAULT_FORMAT_VERSION`].
///
/// # Errors
/// [`InvalidUpdate`] for a value that is no version this catalog writes.
pub fn format_version(properties: &BTreeMap<String, String>) -> Result<i64, InvalidUpdate> {
    let Some(text) = properties.get("format-version") else {
        return Ok(DEFAULT_FORMAT_VERSION);
    };
    match text.trim().parse::<i64>() {
        Ok(v) if (1..=MAX_FORMAT_VERSION).contains(&v) => Ok(v),
        _ => Err(invalid(format!(
            "Unsupported format version: v{text} (supported: v1 to v{MAX_FORMAT_VERSION})"
        ))),
    }
}

/// The metadata a first commit starts from: no schema, spec, order or snapshot; the table's id and folder as the
/// catalog gave them (a staged create's client asks for the same ones, or is refused).
#[must_use]
pub fn empty(format_version: i64, table_uuid: &str, location: &str) -> TableMetadata {
    let mut map = Map::new();
    map.insert("format-version".to_owned(), Value::from(format_version));
    map.insert("table-uuid".to_owned(), Value::from(table_uuid));
    map.insert("location".to_owned(), Value::from(location));
    map.insert("last-sequence-number".to_owned(), Value::from(0));
    map.insert("last-column-id".to_owned(), Value::from(0));
    map.insert("schemas".to_owned(), json!([]));
    map.insert("partition-specs".to_owned(), json!([]));
    map.insert("last-partition-id".to_owned(), Value::from(999));
    map.insert("sort-orders".to_owned(), json!([]));
    map.insert("properties".to_owned(), json!({}));
    map.insert("snapshots".to_owned(), json!([]));
    map.insert("snapshot-log".to_owned(), json!([]));
    map.insert("metadata-log".to_owned(), json!([]));
    map.insert("refs".to_owned(), json!({}));
    if format_version >= 3 {
        map.insert("next-row-id".to_owned(), Value::from(0));
    }
    TableMetadata::from(map)
}

/// The format version a staged create's first commit starts from: its `upgrade-format-version`, else
/// [`DEFAULT_FORMAT_VERSION`] (Iceberg's `CatalogHandlers.create`).
#[must_use]
pub fn first_commit_version(updates: &[Update]) -> i64 {
    updates
        .iter()
        .find_map(|u| match u {
            Update::UpgradeFormatVersion { format_version } => Some(*format_version),
            _ => None,
        })
        .unwrap_or(DEFAULT_FORMAT_VERSION)
}

/// The updates that make `table` from [`empty`]: the same list a client sends for a staged create's first
/// commit, with fresh ids.
///
/// # Errors
/// [`InvalidUpdate`] for a schema, spec or sort order that cannot be read, or that names a column the schema does
/// not have.
pub fn creation_updates(
    table: &NewTable,
    table_uuid: &str,
    location: &str,
) -> Result<Vec<Update>, InvalidUpdate> {
    let mut ids = FreshIds::default();
    let schema = ids.schema(&table.schema)?;
    let spec = match &table.spec {
        Some(spec) => ids.spec(spec)?,
        None => json!({"fields": []})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    let order = match &table.order {
        Some(order) => ids.order(order)?,
        None => json!({"fields": []})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    // As Iceberg's `TableMetadata.persistedProperties`: the codec default first, the client's properties over it.
    let mut properties = serde_json::Map::new();
    properties.insert(
        PARQUET_COMPRESSION.to_owned(),
        Value::from(PARQUET_COMPRESSION_DEFAULT),
    );
    properties.extend(
        table
            .properties
            .iter()
            .filter(|(k, _)| !RESERVED_PROPERTIES.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), Value::from(v.clone()))),
    );
    Ok(vec![
        Update::AssignUuid {
            uuid: table_uuid.to_owned(),
        },
        Update::AddSchema { schema },
        Update::SetCurrentSchema { schema_id: -1 },
        Update::AddSpec { spec },
        Update::SetDefaultSpec { spec_id: -1 },
        Update::AddSortOrder { sort_order: order },
        Update::SetDefaultSortOrder { sort_order_id: -1 },
        Update::SetLocation {
            location: location.to_owned(),
        },
        Update::SetProperties {
            updates: properties,
        },
    ])
}

/// Checks that a first commit made a table and fills what its first file carries: `current-snapshot-id` `-1`
/// when no snapshot is current and, in a v1 table, the single `schema` and `partition-spec` fields v1 readers
/// need.
///
/// # Errors
/// [`InvalidUpdate`] when the metadata has no current schema, default spec or default sort order among its own.
pub fn finish(mut meta: TableMetadata) -> Result<TableMetadata, InvalidUpdate> {
    let schema = member(&meta, "schemas", "schema-id", "current-schema-id")
        .ok_or_else(|| invalid("Cannot create a table without a current schema"))?;
    let spec = member(&meta, "partition-specs", "spec-id", "default-spec-id")
        .ok_or_else(|| invalid("Cannot create a table without a default partition spec"))?;
    member(&meta, "sort-orders", "order-id", "default-sort-order-id")
        .ok_or_else(|| invalid("Cannot create a table without a default sort order"))?;
    let v1 = meta
        .as_map()
        .get("format-version")
        .and_then(Value::as_i64)
        .is_some_and(|v| v == 1);
    let map = meta.as_map_mut();
    if !map.get("current-snapshot-id").is_some_and(Value::is_i64) {
        map.insert("current-snapshot-id".to_owned(), Value::from(-1));
    }
    if v1 {
        map.insert("schema".to_owned(), Value::Object(schema));
        let fields = spec.get("fields").cloned().unwrap_or_else(|| json!([]));
        map.insert("partition-spec".to_owned(), fields);
    }
    Ok(meta)
}

/// The item of `list` whose `id_key` is the metadata's `current` id.
fn member(
    meta: &TableMetadata,
    list: &str,
    id_key: &str,
    current: &str,
) -> Option<Map<String, Value>> {
    let id = meta.as_map().get(current)?.as_i64()?;
    meta.as_map()
        .get(list)?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .find(|item| item.get(id_key).and_then(Value::as_i64) == Some(id))
        .cloned()
}

/// The client's field ids to the new ones.
#[derive(Debug, Default)]
struct FreshIds {
    next: i64,
    map: BTreeMap<i64, i64>,
}

impl FreshIds {
    fn take(&mut self, old: Option<i64>) -> Result<i64, InvalidUpdate> {
        if self.next == 0 {
            self.next = FIRST_FIELD_ID;
        }
        let id = self.next;
        self.next += 1;
        if let Some(old) = old
            && self.map.insert(old, id).is_some()
        {
            return Err(invalid(format!("the schema uses field id {old} twice")));
        }
        Ok(id)
    }

    fn schema(&mut self, schema: &Map<String, Value>) -> Result<Map<String, Value>, InvalidUpdate> {
        let Some(Value::Array(fields)) = schema.get("fields") else {
            return Err(invalid("the schema has no `fields`"));
        };
        let mut fresh = schema.clone();
        fresh.remove("schema-id");
        fresh.insert("type".to_owned(), Value::from("struct"));
        fresh.insert("fields".to_owned(), Value::Array(self.fields(fields)?));
        if let Some(Value::Array(old)) = schema.get("identifier-field-ids") {
            let new = old
                .iter()
                .map(|id| {
                    id.as_i64()
                        .and_then(|id| self.map.get(&id).copied())
                        .map(Value::from)
                        .ok_or_else(|| {
                            invalid(format!("identifier field id {id} is not in the schema"))
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            fresh.insert("identifier-field-ids".to_owned(), Value::Array(new));
        }
        Ok(fresh)
    }

    /// A struct's fields: every field's id first, then each field's type.
    fn fields(&mut self, fields: &[Value]) -> Result<Vec<Value>, InvalidUpdate> {
        let mut fresh = Vec::with_capacity(fields.len());
        for field in fields {
            let Value::Object(field) = field else {
                return Err(invalid("a schema field is not an object"));
            };
            let mut field = field.clone();
            let id = self.take(field.get("id").and_then(Value::as_i64))?;
            field.insert("id".to_owned(), Value::from(id));
            fresh.push(field);
        }
        for field in &mut fresh {
            if let Some(kind) = field.get("type").cloned() {
                field.insert("type".to_owned(), self.kind(&kind)?);
            }
        }
        Ok(fresh.into_iter().map(Value::Object).collect())
    }

    fn kind(&mut self, kind: &Value) -> Result<Value, InvalidUpdate> {
        let Value::Object(map) = kind else {
            return Ok(kind.clone());
        };
        let mut map = map.clone();
        match map.get("type").and_then(Value::as_str) {
            Some("struct") => {
                let fields = match map.get("fields") {
                    Some(Value::Array(fields)) => fields.clone(),
                    _ => return Err(invalid("a struct type has no `fields`")),
                };
                map.insert("fields".to_owned(), Value::Array(self.fields(&fields)?));
            }
            Some("list") => {
                let id = self.take(map.get("element-id").and_then(Value::as_i64))?;
                map.insert("element-id".to_owned(), Value::from(id));
                self.nested(&mut map, "element")?;
            }
            Some("map") => {
                let key = self.take(map.get("key-id").and_then(Value::as_i64))?;
                let value = self.take(map.get("value-id").and_then(Value::as_i64))?;
                map.insert("key-id".to_owned(), Value::from(key));
                map.insert("value-id".to_owned(), Value::from(value));
                self.nested(&mut map, "key")?;
                self.nested(&mut map, "value")?;
            }
            _ => return Err(invalid("a nested type is not a struct, list or map")),
        }
        Ok(Value::Object(map))
    }

    fn nested(&mut self, map: &mut Map<String, Value>, key: &str) -> Result<(), InvalidUpdate> {
        let inner = map
            .get(key)
            .cloned()
            .ok_or_else(|| invalid(format!("a nested type has no `{key}`")))?;
        map.insert(key.to_owned(), self.kind(&inner)?);
        Ok(())
    }

    /// A spec or order field's `source-id` (or v3 `source-ids`) moved to the new id.
    fn source(&self, field: &mut Map<String, Value>, what: &str) -> Result<(), InvalidUpdate> {
        let missing = |id: &Value| {
            invalid(format!(
                "Cannot find source column with id {id} for {what} column in schema"
            ))
        };
        let moved = |id: &Value| {
            id.as_i64()
                .and_then(|id| self.map.get(&id).copied())
                .map(Value::from)
                .ok_or_else(|| missing(id))
        };
        if let Some(id) = field.get("source-id").cloned() {
            field.insert("source-id".to_owned(), moved(&id)?);
        }
        if let Some(Value::Array(ids)) = field.get("source-ids").cloned() {
            let ids = ids.iter().map(moved).collect::<Result<Vec<_>, _>>()?;
            field.insert("source-ids".to_owned(), Value::Array(ids));
        }
        Ok(())
    }

    fn spec(&self, spec: &Map<String, Value>) -> Result<Map<String, Value>, InvalidUpdate> {
        let fields = self.items(spec, "partition")?;
        let mut fresh = Map::new();
        let fields = fields
            .into_iter()
            .map(|mut field| {
                field.remove("field-id");
                Value::Object(field)
            })
            .collect();
        fresh.insert("fields".to_owned(), Value::Array(fields));
        Ok(fresh)
    }

    fn order(&self, order: &Map<String, Value>) -> Result<Map<String, Value>, InvalidUpdate> {
        let fields = self.items(order, "sort")?;
        let mut fresh = Map::new();
        fresh.insert(
            "fields".to_owned(),
            Value::Array(fields.into_iter().map(Value::Object).collect()),
        );
        Ok(fresh)
    }

    fn items(
        &self,
        holder: &Map<String, Value>,
        what: &str,
    ) -> Result<Vec<Map<String, Value>>, InvalidUpdate> {
        let Some(Value::Array(fields)) = holder.get("fields") else {
            return Err(invalid(format!("the {what} has no `fields`")));
        };
        fields
            .iter()
            .map(|field| {
                let Value::Object(field) = field else {
                    return Err(invalid(format!("a {what} field is not an object")));
                };
                let mut field = field.clone();
                self.source(&mut field, what)?;
                Ok(field)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use super::*;
    use crate::iceberg::commit::updates::apply;

    fn obj(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    /// Ids 7, 9, 3, 4, 5, 6, 8 as a client numbered them; Iceberg's order gives 1 to 7 below.
    fn schema() -> Map<String, Value> {
        obj(
            json!({"type": "struct", "schema-id": 4, "identifier-field-ids": [7], "fields": [
            {"id": 7, "name": "id", "required": true, "type": "long"},
            {"id": 9, "name": "point", "required": false, "type": {"type": "struct", "fields": [
                {"id": 3, "name": "x", "required": false, "type": "double"}]}},
            {"id": 4, "name": "tags", "required": false, "type": {"type": "map",
                "key-id": 5, "key": "string", "value-id": 6, "value-required": false,
                "value": {"type": "list", "element-id": 8, "element": "int", "element-required": false}}}]}),
        )
    }

    fn table() -> NewTable {
        NewTable {
            schema: schema(),
            spec: Some(obj(json!({"spec-id": 3, "fields": [
                {"source-id": 7, "field-id": 1500, "name": "id_bucket", "transform": "bucket[4]"}]}))),
            order: Some(obj(json!({"order-id": 5, "fields": [
                {"source-id": 3, "transform": "identity", "direction": "asc", "null-order": "nulls-first"}]}))),
            properties: BTreeMap::from([
                ("format-version".to_owned(), "1".to_owned()),
                ("owner".to_owned(), "x".to_owned()),
                ("uuid".to_owned(), "no".to_owned()),
            ]),
        }
    }

    fn made(table: &NewTable) -> TableMetadata {
        let version = format_version(&table.properties).expect("a version");
        let updates = creation_updates(table, "u-1", "s3://b/t/1").expect("updates");
        let meta = apply(&empty(version, "u-1", "s3://b/t/1"), &updates, 1_000).expect("applies");
        finish(meta).expect("a table")
    }

    #[test]
    fn a_named_codec_wins_over_the_default() {
        let mut asked = table();
        asked.properties.insert(
            "write.parquet.compression-codec".to_owned(),
            "snappy".to_owned(),
        );
        let meta = made(&asked);
        assert_eq!(
            meta.as_map()["properties"]["write.parquet.compression-codec"],
            json!("snappy")
        );
    }

    #[test]
    fn a_create_gets_fresh_ids_level_by_level_as_iceberg_assigns_them() {
        let meta = made(&table());
        let m = meta.as_map();
        assert_eq!(
            m.get("schemas"),
            Some(
                &json!([{"type": "struct", "schema-id": 0, "identifier-field-ids": [1], "fields": [
                {"id": 1, "name": "id", "required": true, "type": "long"},
                {"id": 2, "name": "point", "required": false, "type": {"type": "struct", "fields": [
                    {"id": 4, "name": "x", "required": false, "type": "double"}]}},
                {"id": 3, "name": "tags", "required": false, "type": {"type": "map",
                    "key-id": 5, "key": "string", "value-id": 6, "value-required": false,
                    "value": {"type": "list", "element-id": 7, "element": "int",
                              "element-required": false}}}]}])
            )
        );
        assert_eq!(m.get("last-column-id"), Some(&json!(7)));
        assert_eq!(m.get("current-schema-id"), Some(&json!(0)));
        assert_eq!(
            m.get("partition-specs"),
            Some(&json!([{"spec-id": 0, "fields": [
                {"source-id": 1, "field-id": 1000, "name": "id_bucket", "transform": "bucket[4]"}]}]))
        );
        assert_eq!(m.get("last-partition-id"), Some(&json!(1000)));
        assert_eq!(
            m.get("sort-orders"),
            Some(&json!([{"order-id": 1, "fields": [
                {"source-id": 4, "transform": "identity", "direction": "asc", "null-order": "nulls-first"}]}]))
        );
        assert_eq!(m.get("default-sort-order-id"), Some(&json!(1)));
        assert_eq!(
            m.get("properties"),
            Some(&json!({"owner": "x", "write.parquet.compression-codec": "zstd"}))
        );
        assert_eq!(m.get("format-version"), Some(&json!(1)));
        assert_eq!(m.get("current-snapshot-id"), Some(&json!(-1)));
        assert_eq!(m.get("table-uuid"), Some(&json!("u-1")));
        assert_eq!(m.get("location"), Some(&json!("s3://b/t/1")));
        // v1 readers need the single schema and spec.
        assert_eq!(
            m.get("schema").and_then(|s| s.get("schema-id")),
            Some(&json!(0))
        );
        assert_eq!(
            m.get("partition-spec"),
            Some(
                &json!([{"source-id": 1, "field-id": 1000, "name": "id_bucket", "transform": "bucket[4]"}])
            )
        );
    }

    #[test]
    fn an_unpartitioned_unsorted_create_is_spec_0_and_order_0_at_the_default_version() {
        let table = NewTable {
            schema: obj(json!({"type": "struct", "fields": [
                {"id": 1, "name": "a", "required": false, "type": "int"}]})),
            ..NewTable::default()
        };
        let meta = made(&table);
        let m = meta.as_map();
        assert_eq!(m.get("format-version"), Some(&json!(2)));
        assert_eq!(
            m.get("partition-specs"),
            Some(&json!([{"spec-id": 0, "fields": []}]))
        );
        assert_eq!(m.get("default-spec-id"), Some(&json!(0)));
        assert_eq!(
            m.get("sort-orders"),
            Some(&json!([{"order-id": 0, "fields": []}]))
        );
        assert_eq!(m.get("default-sort-order-id"), Some(&json!(0)));
        assert_eq!(m.get("last-partition-id"), Some(&json!(999)));
        assert!(!m.contains_key("schema"));
        assert!(!m.contains_key("next-row-id"));
        let v3 = empty(3, "u", "s3://b/t/1");
        assert_eq!(v3.as_map().get("next-row-id"), Some(&json!(0)));
    }

    #[test]
    fn a_create_naming_what_its_schema_lacks_is_refused() {
        let mut bad = table();
        bad.spec = Some(obj(
            json!({"fields": [{"source-id": 99, "name": "p", "transform": "identity"}]}),
        ));
        assert!(creation_updates(&bad, "u", "s3://b/t/1").is_err());
        let mut bad = table();
        bad.order = Some(obj(
            json!({"fields": [{"source-id": 99, "transform": "identity",
            "direction": "asc", "null-order": "nulls-first"}]}),
        ));
        assert!(creation_updates(&bad, "u", "s3://b/t/1").is_err());
        let mut bad = table();
        bad.schema
            .insert("identifier-field-ids".to_owned(), json!([99]));
        assert!(creation_updates(&bad, "u", "s3://b/t/1").is_err());
        let mut twice = table();
        twice.schema = obj(json!({"fields": [
            {"id": 1, "name": "a", "required": false, "type": "int"},
            {"id": 1, "name": "b", "required": false, "type": "int"}]}));
        assert!(creation_updates(&twice, "u", "s3://b/t/1").is_err());
        let mut no_fields = table();
        no_fields.schema = obj(json!({"type": "struct"}));
        assert!(creation_updates(&no_fields, "u", "s3://b/t/1").is_err());
        let mut odd = table();
        odd.schema = obj(json!({"fields": [{"id": 1, "name": "a", "type": {"type": "set"}}]}));
        assert!(creation_updates(&odd, "u", "s3://b/t/1").is_err());
        for v in ["0", "4", "two"] {
            let props = BTreeMap::from([("format-version".to_owned(), v.to_owned())]);
            assert!(format_version(&props).is_err(), "{v}");
        }
    }

    #[test]
    fn a_first_commit_that_makes_no_table_is_refused() {
        assert!(finish(empty(2, "u", "s3://b/t/1")).is_err());
        let updates = vec![
            Update::AddSchema {
                schema: obj(json!({"type": "struct", "fields": []})),
            },
            Update::SetCurrentSchema { schema_id: -1 },
        ];
        let meta = apply(&empty(2, "u", "s3://b/t/1"), &updates, 1).expect("applies");
        assert!(finish(meta).is_err(), "no spec, no order");
        assert_eq!(
            first_commit_version(&[Update::UpgradeFormatVersion { format_version: 3 }]),
            3
        );
        assert_eq!(first_commit_version(&[]), DEFAULT_FORMAT_VERSION);
    }
}
