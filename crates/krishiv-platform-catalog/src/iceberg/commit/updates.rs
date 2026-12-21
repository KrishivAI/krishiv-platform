// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Step 4 of the commit path: the Iceberg REST updates (`TableUpdate` of the REST specification) applied **in memory** to the stored
//! metadata. Nothing is written here; step 6a writes the file after steps 5 and 6 accepted it. The rules follow Iceberg's
//! `TableMetadata.Builder`: an added schema, spec or sort order equal to one the table has takes that one's id, otherwise the next;
//! `-1` in a `set-*` names the one added earlier in the same commit; a snapshot is added once, with a sequence number above the
//! table's; the `main` branch is the current snapshot. A snapshot's time lies near the server's clock. A v3 table keeps row lineage;
//! `next-row-id` becomes `first-row-id + added-rows`, not Java's `next-row-id + added-rows`, which would give out ids of a later
//! snapshot again after a gap. A partition field without a `field-id` gets the next one, and a spec or sort order binds to the
//! current schema's fields. The `location` never moves (a managed table's folder is its identity). The builder is ours over JSON,
//! not the iceberg crate's, so that fields this catalog does not know survive a commit. A refused update is `400
//! BadRequestException`; an action this catalog does not know is refused the same way, never skipped.

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::iceberg::commit::location::TableLocation;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::requirements::CommitFailed;
use crate::iceberg::error::IcebergError;

/// The highest table format version this catalog writes.
pub const MAX_FORMAT_VERSION: i64 = 3;

/// The first format version with row lineage.
const ROW_LINEAGE_VERSION: i64 = 3;

/// How far a snapshot's time may lie before the table's last update or after the server's clock, and a `main` log
/// entry before the one it follows (Iceberg's builder and parser allow the same).
const SNAPSHOT_CLOCK_SKEW_MS: i64 = 60_000;

/// How far a snapshot's time may lie before the server's clock: room for a transaction that made its snapshot and
/// committed later, far below any time-travel period.
const SNAPSHOT_AGE_MS: i64 = 3_600_000;

/// One update of a commit request.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Update {
    /// Sets the table UUID; only to the UUID it has (or on a table that has none).
    AssignUuid {
        /// The UUID.
        uuid: String,
    },
    /// Raises the format version.
    UpgradeFormatVersion {
        /// The new version.
        #[serde(rename = "format-version")]
        format_version: i64,
    },
    /// Adds a schema.
    AddSchema {
        /// The schema (Iceberg JSON).
        schema: Map<String, Value>,
    },
    /// Sets the current schema; `-1` is the schema added in this commit.
    SetCurrentSchema {
        /// The schema id.
        #[serde(rename = "schema-id")]
        schema_id: i64,
    },
    /// Adds a partition spec.
    AddSpec {
        /// The spec (Iceberg JSON).
        spec: Map<String, Value>,
    },
    /// Sets the default partition spec; `-1` is the spec added in this commit.
    SetDefaultSpec {
        /// The spec id.
        #[serde(rename = "spec-id")]
        spec_id: i64,
    },
    /// Adds a sort order.
    AddSortOrder {
        /// The sort order (Iceberg JSON).
        #[serde(rename = "sort-order")]
        sort_order: Map<String, Value>,
    },
    /// Sets the default sort order; `-1` is the order added in this commit.
    SetDefaultSortOrder {
        /// The sort order id.
        #[serde(rename = "sort-order-id")]
        sort_order_id: i64,
    },
    /// Adds a snapshot.
    AddSnapshot {
        /// The snapshot (Iceberg JSON).
        snapshot: Map<String, Value>,
    },
    /// Points a branch or tag at a snapshot.
    SetSnapshotRef {
        /// The branch or tag.
        #[serde(rename = "ref-name")]
        name: String,
        /// `branch` or `tag`.
        #[serde(rename = "type")]
        kind: String,
        /// The snapshot.
        #[serde(rename = "snapshot-id")]
        snapshot_id: i64,
        /// Retention: how long the ref is kept.
        #[serde(rename = "max-ref-age-ms", default)]
        max_ref_age_ms: Option<i64>,
        /// Retention (branches only): how long its snapshots are kept.
        #[serde(rename = "max-snapshot-age-ms", default)]
        max_snapshot_age_ms: Option<i64>,
        /// Retention (branches only): how many snapshots are kept.
        #[serde(rename = "min-snapshots-to-keep", default)]
        min_snapshots_to_keep: Option<i64>,
    },
    /// Removes a branch or tag.
    RemoveSnapshotRef {
        /// The branch or tag.
        #[serde(rename = "ref-name")]
        name: String,
    },
    /// Removes snapshots (expiry).
    RemoveSnapshots {
        /// The snapshots.
        #[serde(rename = "snapshot-ids")]
        snapshot_ids: Vec<i64>,
    },
    /// Sets the table location.
    SetLocation {
        /// The location.
        location: String,
    },
    /// Sets table properties.
    SetProperties {
        /// The keys and values.
        updates: Map<String, Value>,
    },
    /// Removes table properties.
    RemoveProperties {
        /// The keys.
        removals: Vec<String>,
    },
    /// Sets the statistics file of a snapshot.
    SetStatistics {
        /// The statistics file (Iceberg JSON, with its `snapshot-id`).
        statistics: Map<String, Value>,
    },
    /// Removes the statistics file of a snapshot.
    RemoveStatistics {
        /// The snapshot.
        #[serde(rename = "snapshot-id")]
        snapshot_id: i64,
    },
    /// Sets the partition statistics file of a snapshot.
    SetPartitionStatistics {
        /// The partition statistics file (Iceberg JSON, with its `snapshot-id`).
        #[serde(rename = "partition-statistics")]
        partition_statistics: Map<String, Value>,
    },
    /// Removes the partition statistics file of a snapshot.
    RemovePartitionStatistics {
        /// The snapshot.
        #[serde(rename = "snapshot-id")]
        snapshot_id: i64,
    },
}

/// An update the metadata cannot take (`400 BadRequestException`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidUpdate(pub String);

impl From<InvalidUpdate> for IcebergError {
    fn from(e: InvalidUpdate) -> Self {
        Self::BadRequest(e.0)
    }
}

fn invalid(msg: impl Into<String>) -> InvalidUpdate {
    InvalidUpdate(msg.into())
}

impl Update {
    /// Reads one update of a request body; an unknown `action` or a malformed field is refused.
    ///
    /// # Errors
    /// [`InvalidUpdate`] for an update this catalog cannot read.
    pub fn from_value(value: Value) -> Result<Self, InvalidUpdate> {
        serde_json::from_value(value).map_err(|e| invalid(format!("invalid table update: {e}")))
    }
}

/// The ids added earlier in the same commit, for `-1`.
#[derive(Debug, Default)]
struct Added {
    schema: Option<i64>,
    spec: Option<i64>,
    sort_order: Option<i64>,
    snapshots: Vec<i64>,
}

/// Applies `updates` in order to a copy of `base` and returns the new metadata. `now_ms` is the commit's time
/// (`last-updated-ms`, and the snapshot log entry of a ref moved to a snapshot not added in this commit).
///
/// # Errors
/// [`InvalidUpdate`] for the first update the metadata cannot take; nothing of the commit applies then.
pub fn apply(
    base: &TableMetadata,
    updates: &[Update],
    now_ms: i64,
) -> Result<TableMetadata, InvalidUpdate> {
    let mut meta = base.clone();
    let mut added = Added::default();
    for update in updates {
        apply_one(&mut meta, update, &mut added, now_ms)?;
    }
    if updates
        .iter()
        .any(|u| matches!(u, Update::RemoveSnapshots { .. }))
    {
        prune_snapshot_log(&mut meta);
    }
    if !updates.is_empty() {
        let last = meta.as_map().get("last-updated-ms").and_then(Value::as_i64);
        let stamp = last.map_or(now_ms, |l| l.max(now_ms));
        meta.as_map_mut()
            .insert("last-updated-ms".to_owned(), Value::from(stamp));
    }
    Ok(meta)
}

fn apply_one(
    meta: &mut TableMetadata,
    update: &Update,
    added: &mut Added,
    now_ms: i64,
) -> Result<(), InvalidUpdate> {
    match update {
        Update::AssignUuid { uuid } => match meta.table_uuid() {
            Some(found) if found.eq_ignore_ascii_case(uuid) => Ok(()),
            Some(found) => Err(invalid(format!("Cannot reassign uuid {found} to {uuid}"))),
            None => {
                set(meta, "table-uuid", Value::from(uuid.clone()));
                Ok(())
            }
        },
        Update::UpgradeFormatVersion { format_version } => {
            upgrade_format_version(meta, *format_version)
        }
        Update::AddSchema { schema } => {
            let id = add_schema(meta, schema)?;
            added.schema = Some(id);
            Ok(())
        }
        Update::SetCurrentSchema { schema_id } => {
            let id = resolve_last(*schema_id, added.schema, "schema")?;
            let schema = find_by_id(meta, "schemas", "schema-id", id).ok_or_else(|| {
                invalid(format!("Cannot set current schema to unknown schema: {id}"))
            })?;
            if meta.as_map().contains_key("schema") {
                set(meta, "schema", Value::Object(schema));
            }
            set(meta, "current-schema-id", Value::from(id));
            Ok(())
        }
        Update::AddSpec { spec } => {
            let id = add_spec(meta, spec)?;
            added.spec = Some(id);
            Ok(())
        }
        Update::SetDefaultSpec { spec_id } => {
            let id = resolve_last(*spec_id, added.spec, "spec")?;
            let spec = find_by_id(meta, "partition-specs", "spec-id", id).ok_or_else(|| {
                invalid(format!(
                    "Cannot set default partition spec to unknown spec: {id}"
                ))
            })?;
            if meta.as_map().contains_key("partition-spec") {
                let fields = spec
                    .get("fields")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new()));
                set(meta, "partition-spec", fields);
            }
            set(meta, "default-spec-id", Value::from(id));
            Ok(())
        }
        Update::AddSortOrder { sort_order } => {
            let id = add_sort_order(meta, sort_order)?;
            added.sort_order = Some(id);
            Ok(())
        }
        Update::SetDefaultSortOrder { sort_order_id } => {
            let id = resolve_last(*sort_order_id, added.sort_order, "sort order")?;
            if find_by_id(meta, "sort-orders", "order-id", id).is_none() {
                return Err(invalid(format!(
                    "Cannot set default sort order to unknown order: {id}"
                )));
            }
            set(meta, "default-sort-order-id", Value::from(id));
            Ok(())
        }
        Update::AddSnapshot { snapshot } => {
            let id = add_snapshot(meta, snapshot, now_ms)?;
            added.snapshots.push(id);
            Ok(())
        }
        Update::SetSnapshotRef {
            name,
            kind,
            snapshot_id,
            max_ref_age_ms,
            max_snapshot_age_ms,
            min_snapshots_to_keep,
        } => {
            let mut reference = Map::new();
            reference.insert("snapshot-id".to_owned(), Value::from(*snapshot_id));
            reference.insert("type".to_owned(), Value::from(kind.clone()));
            match kind.as_str() {
                "branch" => {
                    insert_opt(
                        &mut reference,
                        "min-snapshots-to-keep",
                        *min_snapshots_to_keep,
                    );
                    insert_opt(&mut reference, "max-snapshot-age-ms", *max_snapshot_age_ms);
                }
                "tag" if min_snapshots_to_keep.is_some() => {
                    return Err(invalid("Tags do not support setting minSnapshotsToKeep"));
                }
                "tag" if max_snapshot_age_ms.is_some() => {
                    return Err(invalid("Tags do not support setting maxSnapshotAgeMs"));
                }
                "tag" => {}
                other => return Err(invalid(format!("Invalid snapshot ref type: {other}"))),
            }
            insert_opt(&mut reference, "max-ref-age-ms", *max_ref_age_ms);
            set_snapshot_ref(meta, name, reference, *snapshot_id, added, now_ms)
        }
        Update::RemoveSnapshotRef { name } => {
            if let Some(refs) = meta
                .as_map_mut()
                .get_mut("refs")
                .and_then(Value::as_object_mut)
            {
                refs.remove(name);
            }
            if name == "main" {
                set(meta, "current-snapshot-id", Value::from(-1));
            }
            Ok(())
        }
        Update::RemoveSnapshots { snapshot_ids } => {
            remove_snapshots(meta, snapshot_ids);
            Ok(())
        }
        Update::SetLocation { location } => set_location(meta, location),
        Update::SetProperties { updates } => {
            let props = object_entry(meta, "properties")?;
            for (key, value) in updates {
                let Value::String(_) = value else {
                    return Err(invalid(format!("property `{key}` is not a string")));
                };
                props.insert(key.clone(), value.clone());
            }
            Ok(())
        }
        Update::RemoveProperties { removals } => {
            let props = object_entry(meta, "properties")?;
            for key in removals {
                props.remove(key);
            }
            Ok(())
        }
        Update::SetStatistics { statistics } => set_statistics(meta, "statistics", statistics),
        Update::RemoveStatistics { snapshot_id } => {
            remove_statistics(meta, "statistics", *snapshot_id);
            Ok(())
        }
        Update::SetPartitionStatistics {
            partition_statistics,
        } => set_statistics(meta, "partition-statistics", partition_statistics),
        Update::RemovePartitionStatistics { snapshot_id } => {
            remove_statistics(meta, "partition-statistics", *snapshot_id);
            Ok(())
        }
    }
}

fn set(meta: &mut TableMetadata, key: &str, value: Value) {
    meta.as_map_mut().insert(key.to_owned(), value);
}

fn insert_opt(map: &mut Map<String, Value>, key: &str, value: Option<i64>) {
    if let Some(v) = value {
        map.insert(key.to_owned(), Value::from(v));
    }
}

/// The object under `key`, made when absent; malformed metadata (another JSON type there) is refused.
fn object_entry<'a>(
    meta: &'a mut TableMetadata,
    key: &str,
) -> Result<&'a mut Map<String, Value>, InvalidUpdate> {
    meta.as_map_mut()
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| invalid(format!("the table metadata's `{key}` is not an object")))
}

/// The array under `key`, made when absent; malformed metadata (another JSON type there) is refused.
fn array_entry<'a>(
    meta: &'a mut TableMetadata,
    key: &str,
) -> Result<&'a mut Vec<Value>, InvalidUpdate> {
    meta.as_map_mut()
        .entry(key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| invalid(format!("the table metadata's `{key}` is not an array")))
}

fn items<'a>(meta: &'a TableMetadata, key: &str) -> impl Iterator<Item = &'a Map<String, Value>> {
    meta.as_map()
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

fn find_by_id(
    meta: &TableMetadata,
    list: &str,
    id_key: &str,
    id: i64,
) -> Option<Map<String, Value>> {
    items(meta, list)
        .find(|item| item.get(id_key).and_then(Value::as_i64) == Some(id))
        .cloned()
}

fn resolve_last(id: i64, last: Option<i64>, what: &str) -> Result<i64, InvalidUpdate> {
    if id == -1 {
        last.ok_or_else(|| {
            invalid(format!(
                "Cannot set last added {what}: no {what} has been added"
            ))
        })
    } else {
        Ok(id)
    }
}

/// The item's content without its id, for "an equal one already exists".
fn without(item: &Map<String, Value>, id_key: &str) -> Map<String, Value> {
    let mut copy = item.clone();
    copy.remove(id_key);
    copy
}

/// Adds `item` to `list` unless an equal one (ignoring ids) is there; returns the id it has.
fn add_or_reuse(
    meta: &mut TableMetadata,
    list: &str,
    id_key: &str,
    item: &Map<String, Value>,
    first_id: i64,
) -> Result<i64, InvalidUpdate> {
    let content = without(item, id_key);
    if let Some(found) = items(meta, list)
        .find(|existing| without(existing, id_key) == content)
        .and_then(|existing| existing.get(id_key).and_then(Value::as_i64))
    {
        return Ok(found);
    }
    let id = items(meta, list)
        .filter_map(|existing| existing.get(id_key).and_then(Value::as_i64))
        .map(|existing| existing + 1)
        .fold(first_id, i64::max);
    let mut new = content;
    new.insert(id_key.to_owned(), Value::from(id));
    array_entry(meta, list)?.push(Value::Object(new));
    Ok(id)
}

fn max_field_id(fields: Option<&Value>, id_key: &str) -> Option<i64> {
    fields
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| f.get(id_key).and_then(Value::as_i64))
        .max()
}

fn add_schema(meta: &mut TableMetadata, schema: &Map<String, Value>) -> Result<i64, InvalidUpdate> {
    if !schema.get("fields").is_some_and(Value::is_array) {
        return Err(invalid("add-schema: the schema has no `fields`"));
    }
    let id = add_or_reuse(meta, "schemas", "schema-id", schema, 0)?;
    // Nested fields count too: their ids are assigned from the same counter.
    let highest = highest_nested_field_id(schema.get("fields"));
    let last = meta.last_column_id().unwrap_or(0).max(highest);
    set(meta, "last-column-id", Value::from(last));
    Ok(id)
}

fn highest_nested_field_id(fields: Option<&Value>) -> i64 {
    let mut highest = 0;
    let mut stack: Vec<&Value> = fields.into_iter().collect();
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(values) => stack.extend(values),
            Value::Object(map) => {
                for key in ["id", "element-id", "key-id", "value-id"] {
                    if let Some(id) = map.get(key).and_then(Value::as_i64) {
                        highest = highest.max(id);
                    }
                }
                stack.extend(map.values().filter(|v| v.is_array() || v.is_object()));
            }
            _ => {}
        }
    }
    highest
}

fn add_spec(meta: &mut TableMetadata, spec: &Map<String, Value>) -> Result<i64, InvalidUpdate> {
    if !spec.get("fields").is_some_and(Value::is_array) {
        return Err(invalid("add-spec: the spec has no `fields`"));
    }
    check_sources(meta, spec, "partition")?;
    let last = meta.last_partition_id();
    let (spec, highest) = with_field_ids(meta, spec, last);
    let id = add_or_reuse(meta, "partition-specs", "spec-id", &spec, 0)?;
    set(meta, "last-partition-id", Value::from(highest));
    Ok(id)
}

/// `spec` with a `field-id` on every field, and the highest partition field id after it. An existing spec equal
/// but for the ids `spec` leaves out gives them (so the add reuses it); otherwise they count on from the highest.
fn with_field_ids(
    meta: &TableMetadata,
    spec: &Map<String, Value>,
    last: i64,
) -> (Map<String, Value>, i64) {
    let fields = |s: &Map<String, Value>| {
        s.get("fields")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut wanted = fields(spec);
    let equal = items(meta, "partition-specs").map(&fields).find(|have| {
        have.len() == wanted.len()
            && have.iter().zip(&wanted).all(|(h, w)| {
                let (Some(h), Some(w)) = (h.as_object(), w.as_object()) else {
                    return false;
                };
                if w.contains_key("field-id") {
                    h == w
                } else {
                    without(h, "field-id") == *w
                }
            })
    });
    let mut highest = max_field_id(spec.get("fields"), "field-id").map_or(last, |m| m.max(last));
    if let Some(equal) = equal {
        wanted = equal;
    } else {
        for field in wanted.iter_mut().filter_map(Value::as_object_mut) {
            if !field.contains_key("field-id") {
                highest += 1;
                field.insert("field-id".to_owned(), Value::from(highest));
            }
        }
    }
    let mut spec = spec.clone();
    spec.insert("fields".to_owned(), Value::Array(wanted));
    (spec, highest)
}

/// Every source column of a spec's or sort order's fields is in the current schema. A `void` partition field may
/// name a dropped column, as in Iceberg's `PartitionSpec.checkCompatibility`.
fn check_sources(
    meta: &TableMetadata,
    item: &Map<String, Value>,
    what: &str,
) -> Result<(), InvalidUpdate> {
    let types = meta.current_field_types();
    let fields = item.get("fields").and_then(Value::as_array);
    for field in fields.into_iter().flatten() {
        let Some(transform) = field.get("transform").and_then(Value::as_str) else {
            return Err(invalid(format!("a {what} field has no transform")));
        };
        if what == "partition" && transform == "void" {
            continue;
        }
        // A v3 multi-argument transform names `source-ids`; every other field one `source-id`.
        let sources: Vec<Option<i64>> = match field.get("source-ids").and_then(Value::as_array) {
            Some(many) => many.iter().map(Value::as_i64).collect(),
            None => vec![field.get("source-id").and_then(Value::as_i64)],
        };
        if sources.is_empty() {
            return Err(invalid(format!("a {what} field has no source column")));
        }
        for source in sources {
            match source {
                Some(id) => {
                    let ty = types.get(&id).ok_or_else(|| {
                        invalid(format!("Cannot find source column for {what} field: {id}"))
                    })?;
                    if !can_transform(transform, ty) {
                        return Err(invalid(format!(
                            "Invalid source type {ty} for transform: {transform}"
                        )));
                    }
                }
                None => return Err(invalid(format!("a {what} field has no source column"))),
            }
        }
    }
    Ok(())
}

/// Whether `transform` takes a column of type `ty` (Iceberg's `Transform.canTransform`). A nested type takes none;
/// `identity` takes the primitive types, so no `variant`; a transform this catalog does not know takes any type that
/// is not nested (stricter than Iceberg's `UnknownTransform`, which takes nested types too).
fn can_transform(transform: &str, ty: &str) -> bool {
    let name = transform.split('[').next().unwrap_or("");
    let base = ty.split(['(', '[']).next().unwrap_or("").trim();
    let timestamp = matches!(
        base,
        "timestamp" | "timestamptz" | "timestamp_ns" | "timestamptz_ns"
    );
    let nested = matches!(base, "struct" | "list" | "map");
    match name {
        "year" | "month" | "day" => timestamp || base == "date",
        "hour" => timestamp,
        "truncate" => matches!(base, "int" | "long" | "decimal" | "string" | "binary"),
        "bucket" => {
            timestamp
                || matches!(
                    base,
                    "int"
                        | "long"
                        | "decimal"
                        | "date"
                        | "time"
                        | "string"
                        | "uuid"
                        | "fixed"
                        | "binary"
                )
        }
        "void" => true,
        "identity" => !nested && base != "variant",
        _ => !nested,
    }
}

fn add_sort_order(
    meta: &mut TableMetadata,
    order: &Map<String, Value>,
) -> Result<i64, InvalidUpdate> {
    let Some(fields) = order.get("fields").and_then(Value::as_array) else {
        return Err(invalid("add-sort-order: the sort order has no `fields`"));
    };
    // The unsorted order is always id 0 (Iceberg's `SortOrder.unsorted()`); a sorted one counts from 1.
    if fields.is_empty() {
        let has_unsorted = find_by_id(meta, "sort-orders", "order-id", 0).is_some();
        if !has_unsorted {
            let mut unsorted = without(order, "order-id");
            unsorted.insert("order-id".to_owned(), Value::from(0));
            array_entry(meta, "sort-orders")?.push(Value::Object(unsorted));
        }
        return Ok(0);
    }
    check_sources(meta, order, "sort")?;
    add_or_reuse(meta, "sort-orders", "order-id", order, 1)
}

fn upgrade_format_version(meta: &mut TableMetadata, version: i64) -> Result<(), InvalidUpdate> {
    let current = meta
        .as_map()
        .get("format-version")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    if version > MAX_FORMAT_VERSION {
        return Err(invalid(format!(
            "Cannot upgrade table to unsupported format version: v{version} (supported: v{MAX_FORMAT_VERSION})"
        )));
    }
    if version < current {
        return Err(invalid(format!(
            "Cannot downgrade v{current} table to v{version}"
        )));
    }
    if version > current {
        set(meta, "format-version", Value::from(version));
        if current < ROW_LINEAGE_VERSION && version >= ROW_LINEAGE_VERSION {
            set(meta, "next-row-id", Value::from(0));
        }
    }
    Ok(())
}

/// Refuses, with a `409` the client retries on fresh metadata, a snapshot numbered for an older version of the table: its
/// sequence number or its first row id was given out since the client read it. The refs a commit asserts do not say so,
/// because a commit to another ref moves both numbers. Iceberg's reference catalog answers the same way (its
/// `RetryableValidationException`).
///
/// # Errors
/// [`CommitFailed`], naming the number.
pub fn check_numbers(stored: &TableMetadata, updates: &[Update]) -> Result<(), CommitFailed> {
    let of = |map: &Map<String, Value>, key: &str| map.get(key).and_then(Value::as_i64);
    let table = stored.as_map();
    let format = of(table, "format-version").unwrap_or(1);
    for update in updates {
        let Update::AddSnapshot { snapshot } = update else {
            continue;
        };
        let last = of(table, "last-sequence-number").unwrap_or(0);
        if format > 1
            && of(snapshot, "parent-snapshot-id").is_some()
            && let Some(number) = of(snapshot, "sequence-number").filter(|n| *n <= last)
        {
            return Err(CommitFailed(format!(
                "snapshot sequence number {number} is not after the table's {last}"
            )));
        }
        if format >= ROW_LINEAGE_VERSION
            && let (Some(first), Some(next)) =
                (of(snapshot, "first-row-id"), of(table, "next-row-id"))
            && first < next
        {
            return Err(CommitFailed(format!(
                "snapshot first-row-id {first} is behind the table's next-row-id {next}"
            )));
        }
    }
    Ok(())
}

fn add_snapshot(
    meta: &mut TableMetadata,
    snapshot: &Map<String, Value>,
    now_ms: i64,
) -> Result<i64, InvalidUpdate> {
    let id = snapshot
        .get("snapshot-id")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("add-snapshot: the snapshot has no `snapshot-id`"))?;
    if find_by_id(meta, "snapshots", "snapshot-id", id).is_some() {
        return Err(invalid(format!("Snapshot already exists for id: {id}")));
    }
    let format = meta
        .as_map()
        .get("format-version")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let last_seq = meta
        .as_map()
        .get("last-sequence-number")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let seq = snapshot
        .get("sequence-number")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let has_parent = snapshot
        .get("parent-snapshot-id")
        .is_some_and(|p| !p.is_null());
    if format > 1 && seq <= last_seq && has_parent {
        return Err(invalid(format!(
            "Cannot add snapshot with sequence number {seq} older than last sequence number {last_seq}"
        )));
    }
    check_snapshot_time(meta, snapshot, now_ms)?;
    if format >= ROW_LINEAGE_VERSION {
        let next = next_row_id_after(meta, snapshot)?;
        set(meta, "next-row-id", Value::from(next));
    }
    array_entry(meta, "snapshots")?.push(Value::Object(snapshot.clone()));
    if format > 1 {
        set(meta, "last-sequence-number", Value::from(seq.max(last_seq)));
    }
    if let Some(ts) = snapshot.get("timestamp-ms").and_then(Value::as_i64) {
        set(meta, "last-updated-ms", Value::from(ts));
    }
    Ok(id)
}

/// A snapshot's time lies near the server's clock, and not before the table's last update. A time ahead would block
/// every other writer until the clock catches up; a time back would move the snapshot log that the expiry floor
/// (step 6 (b)) reads.
fn check_snapshot_time(
    meta: &TableMetadata,
    snapshot: &Map<String, Value>,
    now_ms: i64,
) -> Result<(), InvalidUpdate> {
    let taken = snapshot
        .get("timestamp-ms")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("add-snapshot: the snapshot has no `timestamp-ms`"))?;
    let updated = meta.as_map().get("last-updated-ms").and_then(Value::as_i64);
    if let Some(updated) = updated
        && taken < updated.saturating_sub(SNAPSHOT_CLOCK_SKEW_MS)
    {
        return Err(invalid(format!(
            "Invalid snapshot timestamp {taken}: before last updated timestamp {updated}"
        )));
    }
    if taken > now_ms.saturating_add(SNAPSHOT_CLOCK_SKEW_MS)
        || taken < now_ms.saturating_sub(SNAPSHOT_AGE_MS)
    {
        return Err(invalid(format!(
            "Invalid snapshot timestamp {taken}: too far from the server's time {now_ms}"
        )));
    }
    Ok(())
}

/// The table's `next-row-id` after `snapshot` is added (Iceberg spec v3, "Row Lineage"): its `first-row-id` is not
/// below the table's, so no row id is given out twice, and the next one lies past its `added-rows`.
fn next_row_id_after(
    meta: &TableMetadata,
    snapshot: &Map<String, Value>,
) -> Result<i64, InvalidUpdate> {
    let next = meta
        .as_map()
        .get("next-row-id")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("the v3 table metadata has no `next-row-id`"))?;
    let field = |key: &str| snapshot.get(key).and_then(Value::as_i64);
    let first = field("first-row-id")
        .ok_or_else(|| invalid("Cannot add a snapshot: first-row-id is null"))?;
    let rows = field("added-rows")
        .filter(|rows| *rows >= 0)
        .ok_or_else(|| invalid("Cannot add a snapshot: added-rows is missing or negative"))?;
    if first < next {
        return Err(invalid(format!(
            "Cannot add a snapshot with first-row-id behind table next-row-id: {first} < {next}"
        )));
    }
    first
        .checked_add(rows)
        .ok_or_else(|| invalid("Cannot add a snapshot: its row ids exceed the range"))
}

/// Accepts the location the table has, in any spelling; a table's folder never moves by a commit.
fn set_location(meta: &mut TableMetadata, location: &str) -> Result<(), InvalidUpdate> {
    let Some(current) = meta.location() else {
        set(meta, "location", Value::from(location));
        return Ok(());
    };
    let same = current == location
        || TableLocation::parse(current).is_some_and(|l| l.check_location(location).is_ok());
    if same {
        Ok(())
    } else {
        Err(invalid(format!(
            "Cannot move the table from {current} to {location}"
        )))
    }
}

/// Drops the snapshot log up to and including its last entry whose snapshot is gone, as Iceberg's builder does:
/// time travel before that point has no answer, rather than a missing snapshot.
fn prune_snapshot_log(meta: &mut TableMetadata) {
    let kept: Vec<i64> = items(meta, "snapshots")
        .filter_map(|s| s.get("snapshot-id").and_then(Value::as_i64))
        .collect();
    if let Some(log) = meta
        .as_map_mut()
        .get_mut("snapshot-log")
        .and_then(Value::as_array_mut)
    {
        let gone = |entry: &Value| {
            !entry
                .get("snapshot-id")
                .and_then(Value::as_i64)
                .is_some_and(|id| kept.contains(&id))
        };
        if let Some(last) = log.iter().rposition(gone) {
            log.drain(..=last);
        }
    }
}

fn set_snapshot_ref(
    meta: &mut TableMetadata,
    name: &str,
    reference: Map<String, Value>,
    snapshot_id: i64,
    added: &Added,
    now_ms: i64,
) -> Result<(), InvalidUpdate> {
    let Some(snapshot) = find_by_id(meta, "snapshots", "snapshot-id", snapshot_id) else {
        return Err(invalid(format!(
            "Cannot set {name} to unknown snapshot: {snapshot_id}"
        )));
    };
    // A file without `refs` has `main` at the current snapshot (metadata.rs); keep it when refs are made.
    if !meta.as_map().contains_key("refs")
        && let Some(current) = meta.current_snapshot_id()
    {
        let mut main = Map::new();
        main.insert("snapshot-id".to_owned(), Value::from(current));
        main.insert("type".to_owned(), Value::from("branch"));
        object_entry(meta, "refs")?.insert("main".to_owned(), Value::Object(main));
    }
    let unchanged = meta.ref_snapshot_id(name) == Some(snapshot_id);
    object_entry(meta, "refs")?.insert(name.to_owned(), Value::Object(reference));
    if name == "main" && !unchanged {
        set(meta, "current-snapshot-id", Value::from(snapshot_id));
        let ts = if added.snapshots.contains(&snapshot_id) {
            snapshot
                .get("timestamp-ms")
                .and_then(Value::as_i64)
                .unwrap_or(now_ms)
        } else {
            now_ms
        };
        let last = items(meta, "snapshot-log")
            .last()
            .and_then(|e| e.get("timestamp-ms").and_then(Value::as_i64));
        // Java's parser refuses a file whose log is not sorted within a minute, so none is written.
        if let Some(last) = last
            && ts < last.saturating_sub(SNAPSHOT_CLOCK_SKEW_MS)
        {
            return Err(invalid(format!(
                "Cannot move main at {ts}: the snapshot log's last entry is at {last}"
            )));
        }
        let mut entry = Map::new();
        entry.insert("snapshot-id".to_owned(), Value::from(snapshot_id));
        entry.insert("timestamp-ms".to_owned(), Value::from(ts));
        array_entry(meta, "snapshot-log")?.push(Value::Object(entry));
    }
    Ok(())
}

fn remove_snapshots(meta: &mut TableMetadata, ids: &[i64]) {
    let gone = |v: &Value| {
        v.get("snapshot-id")
            .and_then(Value::as_i64)
            .is_some_and(|id| ids.contains(&id))
    };
    for list in ["snapshots", "statistics", "partition-statistics"] {
        if let Some(items) = meta
            .as_map_mut()
            .get_mut(list)
            .and_then(Value::as_array_mut)
        {
            items.retain(|v| !gone(v));
        }
    }
    let mut lost_main = false;
    if let Some(refs) = meta
        .as_map_mut()
        .get_mut("refs")
        .and_then(Value::as_object_mut)
    {
        lost_main = refs.get("main").is_some_and(gone);
        refs.retain(|_, r| !gone(r));
    }
    if lost_main || meta.current_snapshot_id().is_some_and(|c| ids.contains(&c)) {
        set(meta, "current-snapshot-id", Value::from(-1));
    }
}

fn set_statistics(
    meta: &mut TableMetadata,
    list: &str,
    file: &Map<String, Value>,
) -> Result<(), InvalidUpdate> {
    let Some(id) = file.get("snapshot-id").and_then(Value::as_i64) else {
        return Err(invalid(format!(
            "set-{list}: the file has no `snapshot-id`"
        )));
    };
    remove_statistics(meta, list, id);
    array_entry(meta, list)?.push(Value::Object(file.clone()));
    Ok(())
}

fn remove_statistics(meta: &mut TableMetadata, list: &str, snapshot_id: i64) {
    if let Some(items) = meta
        .as_map_mut()
        .get_mut(list)
        .and_then(Value::as_array_mut)
    {
        items.retain(|v| v.get("snapshot-id").and_then(Value::as_i64) != Some(snapshot_id));
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use serde_json::json;

    use super::*;

    fn base() -> TableMetadata {
        TableMetadata::from_value(json!({
            "format-version": 2,
            "table-uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1",
            "location": "s3://b/t",
            "last-sequence-number": 1,
            "last-updated-ms": 1000,
            "last-column-id": 2,
            "current-schema-id": 0,
            "schemas": [{"type": "struct", "schema-id": 0, "fields": [
                {"id": 1, "name": "a", "required": true, "type": "long"},
                {"id": 2, "name": "b", "required": false, "type": "string"}]}],
            "default-spec-id": 0,
            "partition-specs": [{"spec-id": 0, "fields": []}],
            "last-partition-id": 999,
            "default-sort-order-id": 0,
            "sort-orders": [{"order-id": 0, "fields": []}],
            "properties": {"k": "v"},
            "current-snapshot-id": 1,
            "refs": {"main": {"snapshot-id": 1, "type": "branch"}},
            "snapshots": [{"snapshot-id": 1, "sequence-number": 1, "timestamp-ms": 1000,
                           "manifest-list": "s3://b/t/metadata/snap-1.avro", "summary": {"operation": "append"}}],
            "snapshot-log": [{"snapshot-id": 1, "timestamp-ms": 1000}]
        }))
        .expect("object")
    }

    fn updates(values: Value) -> Vec<Update> {
        values
            .as_array()
            .expect("array")
            .iter()
            .map(|v| Update::from_value(v.clone()).expect("update"))
            .collect()
    }

    fn get<'a>(meta: &'a TableMetadata, key: &str) -> &'a Value {
        meta.as_map().get(key).expect(key)
    }

    #[test]
    fn unknown_action_is_refused() {
        let err =
            Update::from_value(json!({"action": "set-encryption-keys"})).expect_err("refused");
        assert!(err.0.contains("invalid table update"), "{}", err.0);
        let err = IcebergError::from(err);
        assert_eq!(err.status(), 400);
    }

    #[test]
    fn append_moves_main_and_logs_it() {
        let ups = updates(json!([
            {"action": "add-snapshot", "snapshot": {"snapshot-id": 2, "parent-snapshot-id": 1,
                "sequence-number": 2, "timestamp-ms": 2000, "manifest-list": "s3://b/t/metadata/snap-2.avro",
                "summary": {"operation": "append"}}},
            {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": 2}
        ]));
        let meta = apply(&base(), &ups, 5000).expect("applies");
        assert_eq!(meta.current_snapshot_id(), Some(2));
        assert_eq!(meta.ref_snapshot_id("main"), Some(2));
        assert_eq!(get(&meta, "last-sequence-number"), &json!(2));
        assert_eq!(get(&meta, "last-updated-ms"), &json!(5000));
        assert_eq!(
            get(&meta, "snapshot-log").as_array().expect("log").last(),
            Some(&json!({"snapshot-id": 2, "timestamp-ms": 2000}))
        );
        // The base is untouched (in memory only).
        assert_eq!(base().current_snapshot_id(), Some(1));
    }

    #[test]
    fn a_number_given_out_meanwhile_is_a_conflict() {
        let add = |parent: Value, seq: i64, first: i64| {
            updates(
                json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 3, "timestamp-ms": 1,
                "parent-snapshot-id": parent, "sequence-number": seq, "first-row-id": first}}]),
            )
        };
        let refused =
            |meta: &TableMetadata, u: &[Update]| check_numbers(meta, u).err().map(|e| e.0);
        let v2 = base();
        assert_eq!(refused(&v2, &add(json!(1), 2, 0)), None);
        assert!(
            refused(&v2, &add(json!(1), 1, 0)).is_some_and(|m| m.contains("sequence number 1"))
        );
        // As Iceberg: a snapshot with no parent may have any number.
        assert_eq!(refused(&v2, &add(Value::Null, 1, 0)), None);
        let mut v3 = base();
        set(&mut v3, "format-version", json!(3));
        set(&mut v3, "next-row-id", json!(10));
        assert_eq!(refused(&v3, &add(json!(1), 2, 10)), None);
        assert!(refused(&v3, &add(json!(1), 2, 9)).is_some_and(|m| m.contains("first-row-id 9")));
    }

    #[test]
    fn snapshot_rules() {
        let dup = updates(
            json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 1, "sequence-number": 2, "timestamp-ms": 1}}]),
        );
        assert!(
            apply(&base(), &dup, 0)
                .expect_err("dup")
                .0
                .contains("already exists")
        );
        let old = updates(
            json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 3,
            "parent-snapshot-id": 1, "sequence-number": 1, "timestamp-ms": 1}}]),
        );
        assert!(
            apply(&base(), &old, 0)
                .expect_err("old")
                .0
                .contains("sequence number")
        );
        let back = updates(
            json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 3, "parent-snapshot-id": 1,
            "sequence-number": 2, "timestamp-ms": -59_001}}]),
        );
        assert!(
            apply(&base(), &back, 0)
                .expect_err("dated back")
                .0
                .contains("Invalid snapshot timestamp")
        );
        let undated = updates(
            json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 3, "sequence-number": 2}}]),
        );
        assert!(
            apply(&base(), &undated, 0)
                .expect_err("undated")
                .0
                .contains("no `timestamp-ms`")
        );
        let unknown = updates(
            json!([{"action": "set-snapshot-ref", "ref-name": "b", "type": "branch", "snapshot-id": 9}]),
        );
        assert!(
            apply(&base(), &unknown, 0)
                .expect_err("unknown")
                .0
                .contains("unknown snapshot")
        );
        let tag = updates(
            json!([{"action": "set-snapshot-ref", "ref-name": "t", "type": "tag",
            "snapshot-id": 1, "min-snapshots-to-keep": 2}]),
        );
        assert!(
            apply(&base(), &tag, 0)
                .expect_err("tag")
                .0
                .contains("Tags do not support")
        );
        let kind = updates(
            json!([{"action": "set-snapshot-ref", "ref-name": "t", "type": "twig", "snapshot-id": 1}]),
        );
        assert!(
            apply(&base(), &kind, 0)
                .expect_err("kind")
                .0
                .contains("ref type")
        );
    }

    #[test]
    fn a_snapshots_time_lies_near_the_servers_clock() {
        const DAY: i64 = 86_400_000;
        let now = 30 * DAY;
        let at = |taken: i64| {
            updates(json!([
                {"action": "add-snapshot", "snapshot": {"snapshot-id": 2, "parent-snapshot-id": 1,
                    "sequence-number": 2, "timestamp-ms": taken}},
                {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": 2}
            ]))
        };
        // Ahead by more than the skew, and the table's last update (day 0) plus 1 ms on day 30.
        for taken in [now + 60_001, now + DAY, 1_001, now - 3_600_001] {
            let err = apply(&base(), &at(taken), now).expect_err("far from now");
            assert!(
                err.0.contains("too far from the server's time"),
                "{}",
                err.0
            );
        }
        for taken in [now + 60_000, now, now - 3_600_000] {
            assert!(apply(&base(), &at(taken), now).is_ok(), "{taken}");
        }
        // A file that has a later log entry already: main does not move to before it.
        let mut ahead = base();
        ahead.as_map_mut().insert(
            "snapshot-log".into(),
            json!([{"snapshot-id": 1, "timestamp-ms": now + DAY}]),
        );
        let err = apply(&ahead, &at(now), now).expect_err("unsorted");
        assert!(err.0.contains("Cannot move main"), "{}", err.0);
    }

    #[test]
    fn tag_and_branch_refs_and_removal() {
        let ups = updates(json!([
            {"action": "set-snapshot-ref", "ref-name": "t", "type": "tag", "snapshot-id": 1, "max-ref-age-ms": 10},
            {"action": "set-snapshot-ref", "ref-name": "dev", "type": "branch", "snapshot-id": 1,
             "min-snapshots-to-keep": 3, "max-snapshot-age-ms": 7}
        ]));
        let meta = apply(&base(), &ups, 9).expect("applies");
        let refs = get(&meta, "refs");
        assert_eq!(
            refs["t"],
            json!({"snapshot-id": 1, "type": "tag", "max-ref-age-ms": 10})
        );
        assert_eq!(refs["dev"]["min-snapshots-to-keep"], json!(3));
        assert_eq!(
            get(&meta, "snapshot-log").as_array().expect("log").len(),
            1,
            "main not moved"
        );
        let removed = apply(
            &meta,
            &updates(json!([{"action": "remove-snapshot-ref", "ref-name": "main"}])),
            9,
        )
        .expect("applies");
        assert_eq!(removed.current_snapshot_id(), None);
        assert_eq!(removed.ref_snapshot_id("main"), None);
        assert_eq!(removed.ref_snapshot_id("dev"), Some(1));
    }

    #[test]
    fn refs_less_file_keeps_main_when_a_ref_is_added() {
        let mut v1 = base();
        v1.as_map_mut().remove("refs");
        let ups = updates(
            json!([{"action": "set-snapshot-ref", "ref-name": "t", "type": "tag", "snapshot-id": 1}]),
        );
        let meta = apply(&v1, &ups, 0).expect("applies");
        assert_eq!(meta.ref_snapshot_id("main"), Some(1));
        assert_eq!(meta.ref_snapshot_id("t"), Some(1));
    }

    #[test]
    fn remove_snapshots_drops_refs_and_statistics() {
        let ups = updates(json!([
            {"action": "set-statistics", "statistics": {"snapshot-id": 1, "statistics-path": "s3://b/t/s.puffin"}},
            {"action": "set-partition-statistics", "partition-statistics": {"snapshot-id": 1, "statistics-path": "s3://b/t/p.parquet"}},
            {"action": "remove-snapshots", "snapshot-ids": [1]}
        ]));
        let meta = apply(&base(), &ups, 0).expect("applies");
        assert_eq!(get(&meta, "snapshots"), &json!([]));
        assert_eq!(get(&meta, "statistics"), &json!([]));
        assert_eq!(get(&meta, "partition-statistics"), &json!([]));
        assert_eq!(meta.current_snapshot_id(), None);
        assert_eq!(meta.ref_snapshot_id("main"), None);
    }

    #[test]
    fn schema_reuse_next_id_and_last_added() {
        let same = updates(json!([
            {"action": "add-schema", "schema": {"type": "struct", "schema-id": 7, "fields": [
                {"id": 1, "name": "a", "required": true, "type": "long"},
                {"id": 2, "name": "b", "required": false, "type": "string"}]}},
            {"action": "set-current-schema", "schema-id": -1}
        ]));
        let meta = apply(&base(), &same, 0).expect("applies");
        assert_eq!(
            get(&meta, "schemas").as_array().expect("schemas").len(),
            1,
            "equal schema reused"
        );
        let new = updates(json!([
            {"action": "add-schema", "schema": {"type": "struct", "schema-id": 0, "fields": [
                {"id": 1, "name": "a", "required": true, "type": "long"},
                {"id": 3, "name": "c", "required": false, "type": {"type": "list", "element-id": 4,
                 "element": "int", "element-required": false}}]}},
            {"action": "set-current-schema", "schema-id": -1}
        ]));
        let meta = apply(&base(), &new, 0).expect("applies");
        assert_eq!(meta.current_schema_id(), 1);
        assert_eq!(meta.last_column_id(), Some(4));
        let none = updates(json!([{"action": "set-current-schema", "schema-id": -1}]));
        assert!(
            apply(&base(), &none, 0)
                .expect_err("none")
                .0
                .contains("no schema has been added")
        );
        let unknown = updates(json!([{"action": "set-current-schema", "schema-id": 5}]));
        assert!(
            apply(&base(), &unknown, 0)
                .expect_err("unknown")
                .0
                .contains("unknown schema")
        );
    }

    #[test]
    fn spec_and_sort_order() {
        let ups = updates(json!([
            {"action": "add-spec", "spec": {"spec-id": 0, "fields": [
                {"source-id": 1, "field-id": 1000, "name": "a_bucket", "transform": "bucket[4]"}]}},
            {"action": "set-default-spec", "spec-id": -1},
            {"action": "add-sort-order", "sort-order": {"order-id": 0, "fields": [
                {"source-id": 1, "transform": "identity", "direction": "asc", "null-order": "nulls-first"}]}},
            {"action": "set-default-sort-order", "sort-order-id": -1},
            {"action": "add-sort-order", "sort-order": {"order-id": 5, "fields": []}}
        ]));
        let meta = apply(&base(), &ups, 0).expect("applies");
        assert_eq!(meta.default_spec_id(), 1);
        assert_eq!(meta.last_partition_id(), 1000);
        assert_eq!(meta.default_sort_order_id(), 1);
        assert_eq!(
            get(&meta, "sort-orders").as_array().expect("orders").len(),
            2,
            "unsorted is 0, reused"
        );
        let bad = updates(json!([{"action": "set-default-sort-order", "sort-order-id": 9}]));
        assert!(apply(&base(), &bad, 0).is_err());
        let bad = updates(json!([{"action": "set-default-spec", "spec-id": 9}]));
        assert!(apply(&base(), &bad, 0).is_err());
        let bad = updates(json!([{"action": "add-spec", "spec": {"spec-id": 1}}]));
        assert!(apply(&base(), &bad, 0).is_err());
    }

    #[test]
    fn v1_single_fields_follow() {
        let mut v1 = base();
        v1.as_map_mut().insert("format-version".into(), json!(1));
        v1.as_map_mut().insert(
            "schema".into(),
            json!({"type": "struct", "schema-id": 0, "fields": []}),
        );
        v1.as_map_mut().insert("partition-spec".into(), json!([]));
        let ups = updates(json!([
            {"action": "add-schema", "schema": {"type": "struct", "fields": [{"id": 1, "name": "z", "required": false, "type": "int"}]}},
            {"action": "set-current-schema", "schema-id": -1},
            {"action": "add-spec", "spec": {"fields": [{"source-id": 1, "field-id": 1000, "name": "z", "transform": "identity"}]}},
            {"action": "set-default-spec", "spec-id": -1},
            {"action": "add-snapshot", "snapshot": {"snapshot-id": 2, "parent-snapshot-id": 1, "timestamp-ms": 3}}
        ]));
        let meta = apply(&v1, &ups, 0).expect("applies");
        assert_eq!(get(&meta, "schema")["schema-id"], json!(1));
        assert_eq!(get(&meta, "partition-spec")[0]["name"], json!("z"));
        assert_eq!(
            get(&meta, "last-sequence-number"),
            &json!(1),
            "v1 has no sequence numbers"
        );
    }

    #[test]
    fn uuid_format_location_and_properties() {
        let same = updates(
            json!([{"action": "assign-uuid", "uuid": "9C12D441-03FE-4693-9A96-A0705DDF69C1"}]),
        );
        assert!(apply(&base(), &same, 0).is_ok());
        let other = updates(
            json!([{"action": "assign-uuid", "uuid": "00000000-0000-0000-0000-000000000000"}]),
        );
        assert!(
            apply(&base(), &other, 0)
                .expect_err("uuid")
                .0
                .contains("reassign")
        );
        let mut fresh = base();
        fresh.as_map_mut().remove("table-uuid");
        assert_eq!(
            apply(&fresh, &other, 0).expect("set").table_uuid(),
            Some("00000000-0000-0000-0000-000000000000")
        );

        let up = updates(json!([{"action": "upgrade-format-version", "format-version": 3}]));
        assert_eq!(
            get(&apply(&base(), &up, 0).expect("up"), "format-version"),
            &json!(3)
        );
        let down = updates(json!([{"action": "upgrade-format-version", "format-version": 1}]));
        assert!(
            apply(&base(), &down, 0)
                .expect_err("down")
                .0
                .contains("downgrade")
        );
        let high = updates(json!([{"action": "upgrade-format-version", "format-version": 4}]));
        assert!(
            apply(&base(), &high, 0)
                .expect_err("high")
                .0
                .contains("unsupported")
        );

        let ups = updates(json!([
            {"action": "set-location", "location": "s3a://b/t/"},
            {"action": "set-properties", "updates": {"a": "1", "k": "w"}},
            {"action": "remove-properties", "removals": ["a", "missing"]}
        ]));
        let meta = apply(&base(), &ups, 0).expect("applies");
        assert_eq!(
            meta.location(),
            Some("s3://b/t"),
            "the stored spelling stays"
        );
        let moved = updates(json!([{"action": "set-location", "location": "s3://b/t2"}]));
        assert!(
            apply(&base(), &moved, 0)
                .expect_err("moved")
                .0
                .contains("Cannot move")
        );
        let mut unplaced = base();
        unplaced.as_map_mut().remove("location");
        let placed = apply(&unplaced, &moved, 0).expect("a table without one takes it");
        assert_eq!(placed.location(), Some("s3://b/t2"));
        assert_eq!(get(&meta, "properties"), &json!({"k": "w"}));
        let bad = updates(json!([{"action": "set-properties", "updates": {"a": 1}}]));
        assert!(
            apply(&base(), &bad, 0)
                .expect_err("int")
                .0
                .contains("not a string")
        );
    }

    #[test]
    fn v3_keeps_row_lineage() {
        let snap = |id: i64, seq: i64, first: Value, rows: Value| {
            json!({"action": "add-snapshot", "snapshot": {"snapshot-id": id, "parent-snapshot-id": 1,
                "sequence-number": seq, "timestamp-ms": 2, "first-row-id": first, "added-rows": rows}})
        };
        let up = json!({"action": "upgrade-format-version", "format-version": 3});
        let v3 = apply(&base(), &updates(json!([up])), 0).expect("up");
        assert_eq!(get(&v3, "next-row-id"), &json!(0));
        let one = apply(&v3, &updates(json!([snap(2, 2, json!(0), json!(10))])), 0).expect("adds");
        assert_eq!(get(&one, "next-row-id"), &json!(10));
        // Upgrading again to the same version does not restart the ids.
        let again = apply(&one, &updates(json!([up])), 0).expect("same version");
        assert_eq!(get(&again, "next-row-id"), &json!(10));
        // A gap is passed over, so its ids are not given out later.
        let gap = apply(&one, &updates(json!([snap(3, 3, json!(15), json!(5))])), 0).expect("adds");
        assert_eq!(get(&gap, "next-row-id"), &json!(20));
        for (first, rows, message) in [
            (json!(0), json!(5), "behind table next-row-id"),
            (Value::Null, json!(5), "first-row-id is null"),
            (json!(10), Value::Null, "added-rows"),
            (json!(10), json!(-1), "added-rows"),
            (json!(i64::MAX), json!(1), "exceed"),
        ] {
            let err =
                apply(&one, &updates(json!([snap(3, 3, first, rows)])), 0).expect_err(message);
            assert!(err.0.contains(message), "{}", err.0);
        }
        let mut broken = v3.clone();
        broken.as_map_mut().remove("next-row-id");
        assert!(
            apply(
                &broken,
                &updates(json!([snap(2, 2, json!(0), json!(1))])),
                0
            )
            .is_err()
        );
    }

    #[test]
    fn removing_snapshots_prunes_the_log_through_the_last_gone_one() {
        let mut meta = base();
        let three = |key: &str| json!([{"snapshot-id": 1, key: 1}, {"snapshot-id": 2, key: 2}, {"snapshot-id": 3, key: 3}]);
        meta.as_map_mut()
            .insert("snapshots".into(), three("timestamp-ms"));
        meta.as_map_mut()
            .insert("snapshot-log".into(), three("timestamp-ms"));
        meta.as_map_mut()
            .insert("current-snapshot-id".into(), json!(3));
        meta.as_map_mut().insert(
            "refs".into(),
            json!({"main": {"snapshot-id": 3, "type": "branch"}}),
        );
        let ids = |ups: Value| -> Vec<i64> {
            get(
                &apply(&meta, &updates(ups), 0).expect("applies"),
                "snapshot-log",
            )
            .as_array()
            .expect("log")
            .iter()
            .filter_map(|e| e["snapshot-id"].as_i64())
            .collect()
        };
        assert_eq!(
            ids(json!([{"action": "remove-snapshots", "snapshot-ids": [1]}])),
            [2, 3]
        );
        assert_eq!(
            ids(json!([{"action": "remove-snapshots", "snapshot-ids": [2]}])),
            [3]
        );
        assert_eq!(
            ids(json!([{"action": "remove-snapshots", "snapshot-ids": [9]}])),
            [1, 2, 3]
        );
    }

    #[test]
    fn spec_field_ids_are_assigned_and_sources_checked() {
        let spec = |fields: Value| json!({"action": "add-spec", "spec": {"fields": fields}});
        let a = json!({"source-id": 1, "name": "a", "transform": "identity"});
        let b = json!({"source-id": 2, "name": "b", "transform": "identity"});
        let meta = apply(&base(), &updates(json!([spec(json!([a, b]))])), 0).expect("applies");
        let fields = &get(&meta, "partition-specs")[1]["fields"];
        assert_eq!(fields[0]["field-id"], json!(1000));
        assert_eq!(fields[1]["field-id"], json!(1001));
        assert_eq!(meta.last_partition_id(), 1001);
        // The same spec without ids is the one the table has; another one counts on.
        let same = apply(&meta, &updates(json!([spec(json!([a, b]))])), 0).expect("applies");
        assert_eq!(get(&same, "partition-specs"), get(&meta, "partition-specs"));
        assert_eq!(same.last_partition_id(), 1001);
        let next = apply(&meta, &updates(json!([spec(json!([b]))])), 0).expect("applies");
        assert_eq!(
            get(&next, "partition-specs")[2]["fields"][0]["field-id"],
            json!(1002)
        );
        for bad in [
            json!({"source-id": 9, "name": "z", "transform": "identity"}),
            json!({"name": "z", "transform": "identity"}),
            json!({"source-ids": [1, 9], "name": "z", "transform": "bucket[4]"}),
            json!({"source-ids": [], "name": "z", "transform": "bucket[4]"}),
        ] {
            let err = apply(&base(), &updates(json!([spec(json!([bad]))])), 0).expect_err("bad");
            assert!(err.0.contains("source column"), "{}", err.0);
        }
        for (transform, source, ok) in [
            ("day", 2, false),
            ("hour", 1, false),
            ("truncate[4]", 2, true),
            ("bucket[4]", 2, true),
            ("future", 2, true),
        ] {
            let field = json!({"source-id": source, "name": "z", "transform": transform});
            let got = apply(&base(), &updates(json!([spec(json!([field]))])), 0);
            assert_eq!(got.is_ok(), ok, "{transform}");
        }
        for (transform, ty, ok) in [
            ("day", "timestamptz_ns", true),
            ("month", "date", true),
            ("hour", "date", false),
            ("hour", "timestamp", true),
            ("truncate[4]", "decimal(9,2)", true),
            ("truncate[4]", "fixed[16]", false),
            ("bucket[4]", "fixed[16]", true),
            ("bucket[4]", "double", false),
            ("identity", "double", true),
            ("identity", "struct", false),
            ("identity", "variant", false),
            ("future", "list", false),
        ] {
            assert_eq!(can_transform(transform, ty), ok, "{transform} on {ty}");
        }
        let untransformed = json!({"source-id": 2, "name": "z"});
        let err = apply(&base(), &updates(json!([spec(json!([untransformed]))])), 0).err();
        assert!(err.is_some_and(|e| e.0.contains("no transform")));
        let void = json!({"source-id": 9, "name": "z", "transform": "void"});
        assert!(apply(&base(), &updates(json!([spec(json!([void]))])), 0).is_ok());
        let many = json!({"source-ids": [1, 2], "name": "z", "transform": "bucket[4]"});
        assert!(apply(&base(), &updates(json!([spec(json!([many]))])), 0).is_ok());
        let order = updates(
            json!([{"action": "add-sort-order", "sort-order": {"fields": [
            {"source-id": 9, "transform": "identity", "direction": "asc", "null-order": "nulls-first"}]}}]),
        );
        assert!(
            apply(&base(), &order, 0)
                .expect_err("sort")
                .0
                .contains("sort field: 9")
        );
    }

    #[test]
    fn statistics_replace_and_remove() {
        let ups = updates(json!([
            {"action": "set-statistics", "statistics": {"snapshot-id": 1, "statistics-path": "s3://b/t/a.puffin"}},
            {"action": "set-statistics", "statistics": {"snapshot-id": 1, "statistics-path": "s3://b/t/b.puffin"}}
        ]));
        let meta = apply(&base(), &ups, 0).expect("applies");
        assert_eq!(
            get(&meta, "statistics"),
            &json!([{"snapshot-id": 1, "statistics-path": "s3://b/t/b.puffin"}])
        );
        let meta = apply(
            &meta,
            &updates(json!([
                {"action": "remove-statistics", "snapshot-id": 1},
                {"action": "remove-partition-statistics", "snapshot-id": 1}
            ])),
            0,
        )
        .expect("applies");
        assert_eq!(get(&meta, "statistics"), &json!([]));
        let bad =
            updates(json!([{"action": "set-statistics", "statistics": {"statistics-path": "x"}}]));
        assert!(apply(&base(), &bad, 0).is_err());
    }

    #[test]
    fn malformed_metadata_is_refused_not_overwritten() {
        let mut bad = base();
        bad.as_map_mut().insert("properties".into(), json!("text"));
        let ups = updates(json!([{"action": "set-properties", "updates": {"a": "1"}}]));
        assert!(
            apply(&bad, &ups, 0)
                .expect_err("bad")
                .0
                .contains("not an object")
        );
        bad.as_map_mut().insert("snapshots".into(), json!({}));
        let ups = updates(
            json!([{"action": "add-snapshot", "snapshot": {"snapshot-id": 2, "timestamp-ms": 0}}]),
        );
        assert!(
            apply(&bad, &ups, 0)
                .expect_err("bad")
                .0
                .contains("not an array")
        );
    }

    #[test]
    fn no_updates_changes_nothing() {
        assert_eq!(apply(&base(), &[], 77).expect("applies"), base());
    }
}
