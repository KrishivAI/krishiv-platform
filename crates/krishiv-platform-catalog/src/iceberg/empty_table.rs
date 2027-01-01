// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`create_empty_table`]: a managed table with columns and no rows, made by the platform for one of its features
//! (a pipeline's table at deploy, an ingest's target) and owned by the principal the feature runs as.
//!
//! - **Every column is nullable at every level** (`nullable`): a struct's fields, a list's elements and a map's
//!   values too, whatever the caller sent. Iceberg requires map keys, so those stay required. No constraint is made: a
//!   run that finds a missing value must be able to write it.
//! - **It runs as the owner**: the owner needs `CREATE TABLE` on the schema, and the first commit is the owner's, so
//!   quotas and freezes hold it as they hold the owner's own `createTable`.
//! - **A pipeline's table carries [`PIPELINE_ID`] and [`PIPELINE_MEMBER`]**, set by the first commit. The step can be
//!   repeated: a table of that name with both tags and the same owner is left as it is, and any other table keeps the
//!   name ([`IcebergError::TableExists`]). Nothing here drops a table.
//! - **The tags alone prove nothing**: they are ordinary table properties, which whoever may write to a table can set
//!   on it, and the engine sets them on the tables it makes. So the owner must match too. A pipeline that gets another
//!   owner needs its tables handed over with it. The columns are not compared: a later run may have changed them.
//!
//! Two calls at once for one table: one makes it and the other may answer `TableExists`, because a staged table holds
//! its name without tags; the caller repeats the step. A first commit that may have left a file nothing records keeps
//! the name until housekeeping has swept the stage ([`crate::iceberg::create_table`]).

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_api::Caller;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::iceberg::cap::Cap;
use crate::iceberg::commit::create::{self, NewTable};
use crate::iceberg::commit::route::read_for_work;
use crate::iceberg::create_table::{first_commit, may_create};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Verb};
use crate::iceberg::routes::{IcebergState, Want, open_for};
use crate::iceberg::store::{self, TableRow};
use crate::iceberg::trace::Act;

/// The table property that names the pipeline a table belongs to (its id).
pub const PIPELINE_ID: &str = "krishiv.pipeline.id";
/// The table property that names the dataset of that pipeline the table holds.
pub const PIPELINE_MEMBER: &str = "krishiv.pipeline.member";

/// The name the read of an existing table's tags goes by.
const NAME: &str = "empty-table";
/// How long that read may take.
const FILE_WITHIN: Duration = Duration::from_secs(30);

/// Where the table goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The workspace.
    pub workspace_id: Uuid,
    /// The catalog, which must be a managed one.
    pub catalog_id: Uuid,
    /// The schema's name.
    pub schema: String,
    /// The table's name.
    pub name: String,
}

/// A column. It is always nullable.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// Its Iceberg type, as in a table's metadata: `"long"`, or an object for a struct, a list or a map. Field ids and
    /// `required` marks in it are ignored.
    pub data_type: Value,
    /// Its comment.
    pub doc: Option<String>,
}

/// The pipeline a table belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The pipeline's id.
    pub pipeline_id: Uuid,
    /// The dataset's name in the pipeline.
    pub member: String,
}

impl Member {
    fn tags(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (PIPELINE_ID.to_owned(), self.pipeline_id.to_string()),
            (PIPELINE_MEMBER.to_owned(), self.member.clone()),
        ])
    }
}

/// The table, made now or by an earlier call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyTable {
    /// Its id.
    pub id: Uuid,
    /// Its folder.
    pub location: String,
    /// False when it was already there, with the member's tags and the same owner.
    pub made: bool,
}

/// Makes an empty table owned by `owner`, or finds the one an earlier call made for the same `member_of`. It runs in a
/// task of its own, so a caller that goes away does not leave a table half made.
///
/// # Errors
/// - [`IcebergError::TableExists`]: the name is taken by a table that is not this member's, or not `owner`'s.
/// - The owner may not create a table there, the catalog is read-only or not managed, the schema is not there, a
///   column's type cannot be read, or the commit was refused.
pub async fn create_empty_table(
    state: &IcebergState,
    owner: Caller,
    at: Place,
    columns: Vec<Column>,
    member_of: Option<Member>,
    support_id: &str,
) -> Result<EmptyTable, IcebergError> {
    let (state, support_id) = (state.clone(), support_id.to_owned());
    tokio::spawn(async move {
        make(
            &state,
            owner,
            &at,
            &columns,
            member_of.as_ref(),
            &support_id,
        )
        .await
    })
    .await
    .unwrap_or(Err(IcebergError::Store(sqlx::Error::WorkerCrashed)))
}

async fn make(
    state: &IcebergState,
    owner: Caller,
    at: &Place,
    columns: &[Column],
    member_of: Option<&Member>,
    support_id: &str,
) -> Result<EmptyTable, IcebergError> {
    let new = NewTable {
        schema: schema(columns)?,
        spec: None,
        order: None,
        properties: member_of.map(Member::tags).unwrap_or_default(),
    };
    let version = create::format_version(&new.properties)?;
    let prefix = format!("{}.{}", at.workspace_id, at.catalog_id);
    // No token asked for this: the feature's own route applied a token's cap.
    // As for a `createTable`, a catalog or a schema that the owner does not see leaves a record.
    let want = Want {
        state,
        support_id,
        act: Act::CreateTable,
        verb: Verb::Create(Kind::Table),
    };
    let scope = open_for(&want, owner, &Cap::default(), &prefix).await?;
    let (scope, schema) = scope.schema_for(&want, &at.schema).await?;
    let mut scope = may_create(state, scope, &schema, support_id).await?;
    if let Some(table) = store::find_table(&mut scope.tx, schema.id, &at.name).await? {
        scope.tx.rollback().await?;
        return existing(state, &owner, at, table, member_of).await;
    }
    let root = state
        .commits
        .managed_root(scope.writer.org_id, scope.writer.workspace_id);
    let stage = store::stage_table(
        &mut scope.tx,
        scope.writer,
        &scope.catalog,
        &schema,
        &at.name,
        &root,
        None,
    )
    .await?;
    let updates = create::creation_updates(&new, &stage.table_uuid.to_string(), &stage.location)?;
    let first = (version, updates.as_slice());
    first_commit(state, scope, &owner, &schema, &stage, first, support_id).await?;
    Ok(EmptyTable {
        id: stage.id,
        location: stage.location,
        made: true,
    })
}

/// The live table that has the name, when it is `owner`'s and its tags are the member's.
async fn existing(
    state: &IcebergState,
    owner: &Caller,
    at: &Place,
    table: TableRow,
    member_of: Option<&Member>,
) -> Result<EmptyTable, IcebergError> {
    let taken = || IcebergError::TableExists(format!("{}.{}", at.schema, at.name));
    let member = member_of.ok_or_else(taken)?;
    if !is_member_table(state, owner, at.workspace_id, &table, member).await? {
        return Err(taken());
    }
    Ok(EmptyTable {
        id: table.id,
        location: table.location,
        made: false,
    })
}

/// Whether `table` is the member's: `owner`'s, with both tags.
///
/// # Errors
/// The table's metadata could not be read.
pub async fn is_member_table(
    state: &IcebergState,
    owner: &Caller,
    workspace_id: Uuid,
    table: &TableRow,
    member: &Member,
) -> Result<bool, IcebergError> {
    if table.owner_id != owner.principal_id {
        return Ok(false);
    }
    let place = (owner.org_id, workspace_id);
    let Some((_, metadata)) =
        read_for_work(state, place, NAME, table.id, None, FILE_WITHIN).await?
    else {
        return Ok(false);
    };
    let metadata = metadata.map_err(IcebergError::ObjectStore)?;
    let properties = metadata.as_map().get("properties");
    Ok(member.tags().iter().all(|(key, value)| {
        properties
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .is_some_and(|stored| stored == value)
    }))
}

/// The Iceberg schema of the columns; the commit gives the fields their ids.
fn schema(columns: &[Column]) -> Result<Map<String, Value>, IcebergError> {
    let fields = columns
        .iter()
        .map(|c| field(&c.name, &c.data_type, c.doc.as_deref()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(object(json!({"type": "struct", "fields": fields})))
}

fn field(name: &str, data_type: &Value, doc: Option<&str>) -> Result<Value, IcebergError> {
    let data_type = nullable(data_type)
        .map_err(|what| IcebergError::BadRequest(format!("`{name}`: {what}")))?;
    let mut field = object(json!({"name": name, "required": false, "type": data_type}));
    if let Some(doc) = doc {
        field.insert("doc".to_owned(), Value::from(doc));
    }
    Ok(Value::Object(field))
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The type with everything in it optional, map keys excepted, and without field ids.
fn nullable(data_type: &Value) -> Result<Value, String> {
    let Value::Object(nested) = data_type else {
        return match data_type {
            Value::String(_) => Ok(data_type.clone()),
            _ => Err("a type is a name or an object".to_owned()),
        };
    };
    let part = |key: &str| {
        nested
            .get(key)
            .ok_or_else(|| format!("a nested type has no `{key}`"))
            .and_then(nullable)
    };
    match nested.get("type").and_then(Value::as_str) {
        Some("struct") => {
            let fields = nested
                .get("fields")
                .and_then(Value::as_array)
                .ok_or("a struct has no `fields`")?
                .iter()
                .map(struct_field)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"type": "struct", "fields": fields}))
        }
        Some("list") => Ok(json!({
            "type": "list", "element": part("element")?, "element-required": false,
        })),
        Some("map") => Ok(json!({
            "type": "map", "key": part("key")?, "value": part("value")?, "value-required": false,
        })),
        _ => Err("a nested type is a struct, a list or a map".to_owned()),
    }
}

fn struct_field(field: &Value) -> Result<Value, String> {
    let name = field
        .get("name")
        .and_then(Value::as_str)
        .ok_or("a struct's field has no `name`")?;
    let data_type = field
        .get("type")
        .ok_or_else(|| format!("`{name}` has no `type`"))?;
    let mut made = object(json!({
        "name": name, "required": false, "type": nullable(data_type)?,
    }));
    if let Some(doc) = field.get("doc") {
        made.insert("doc".to_owned(), doc.clone());
    }
    Ok(Value::Object(made))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_in_a_type_is_optional_but_a_maps_key() {
        let sent = json!({"type": "struct", "fields": [
            {"id": 7, "name": "a", "required": true, "type": "long", "doc": "an a"},
            {"id": 8, "name": "l", "required": true, "type": {
                "type": "list", "element-id": 9, "element-required": true, "element": {
                    "type": "map", "key-id": 1, "value-id": 2, "value-required": true, "key": "string",
                    "value": {"type": "struct", "fields": [{"id": 3, "name": "b", "required": true, "type": "date"}]},
                },
            }},
        ]});
        let made = json!({"type": "struct", "fields": [
            {"name": "a", "required": false, "type": "long", "doc": "an a"},
            {"name": "l", "required": false, "type": {
                "type": "list", "element-required": false, "element": {
                    "type": "map", "value-required": false, "key": "string",
                    "value": {"type": "struct", "fields": [{"name": "b", "required": false, "type": "date"}]},
                },
            }},
        ]});
        assert_eq!(nullable(&sent), Ok(made));
    }

    #[test]
    fn a_type_that_cannot_be_read_is_a_bad_request_that_names_the_column() {
        for bad in [
            json!(3),
            json!({"type": "set"}),
            json!({"type": "struct"}),
            json!({"type": "struct", "fields": [{"type": "long"}]}),
            json!({"type": "struct", "fields": [{"name": "x"}]}),
            json!({"type": "list"}),
            json!({"type": "map", "key": "string"}),
        ] {
            let column = Column {
                name: "c".to_owned(),
                data_type: bad.clone(),
                doc: None,
            };
            let message = match schema(&[column]) {
                Err(IcebergError::BadRequest(message)) => message,
                _ => String::new(),
            };
            assert!(message.starts_with("`c`: "), "{bad}: {message:?}");
        }
    }
}
