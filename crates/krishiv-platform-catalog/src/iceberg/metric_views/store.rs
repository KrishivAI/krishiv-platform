// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Rows of metric views. A metric view is an `objects` row of kind
//! `metric_view` and a `metric_views` row holding its definition.

use serde_json::Value;
use sqlx::{Connection as _, PgConnection, Row};
use uuid::Uuid;

use super::Definition;
use crate::iceberg::error::IcebergError;
use crate::iceberg::store::{SchemaRow, Writer, is_unique_violation, lock_live_schema};
use crate::{Name, NameLevel};

/// The live relation that holds a name in a schema.
pub(crate) struct Holder {
    /// The object id.
    pub(crate) id: Uuid,
    /// The object's kind.
    pub(crate) kind: String,
    /// The object's name.
    pub(crate) name: String,
    /// The object's owner.
    pub(crate) owner_id: Uuid,
    /// The object's version.
    pub(crate) version: i64,
}

/// The relation of `name` in the schema, not locked.
pub(crate) async fn find(
    conn: &mut PgConnection,
    writer: Writer,
    schema_id: Uuid,
    name: &str,
) -> Result<Option<Holder>, sqlx::Error> {
    let Some(name) = Name::lookup(name) else {
        return Ok(None);
    };
    let query = "SELECT id, kind, name, owner_id, version FROM objects WHERE org_id = $3 AND workspace_id = $4 \
                 AND schema_id = $1 AND name_key = $2 AND ns_class = 'relation' AND deleted_at IS NULL \
                 AND state = 'live' AND NOT starts_with(name_key, '__')";
    let row = sqlx::query(query)
        .bind(schema_id)
        .bind(&name.key)
        .bind(writer.org_id)
        .bind(writer.workspace_id)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(|row| {
        Ok(Holder {
            id: row.try_get("id")?,
            kind: row.try_get("kind")?,
            name: row.try_get("name")?,
            owner_id: row.try_get("owner_id")?,
            version: row.try_get("version")?,
        })
    })
    .transpose()
}

/// Locks `held` until the transaction ends. `false`, and no lock, when it is
/// gone or has changed since it was read.
///
/// `FOR UPDATE` keeps the lock of a row that stopped matching while it waited,
/// so the lock is taken in a savepoint: a create that follows waits for the
/// schema, which a drop of the schema locks before its objects.
pub(crate) async fn lock(
    conn: &mut PgConnection,
    writer: Writer,
    held: &Holder,
) -> Result<bool, sqlx::Error> {
    let mut savepoint = conn.begin().await?;
    let version: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM objects WHERE org_id = $2 AND workspace_id = $3 AND id = $1 \
         AND deleted_at IS NULL AND state = 'live' FOR UPDATE",
    )
    .bind(held.id)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .fetch_optional(&mut *savepoint)
    .await?;
    let same = version == Some(held.version);
    if same {
        savepoint.commit().await?;
    } else {
        savepoint.rollback().await?;
    }
    Ok(same)
}

/// Whether `statement` has created or replaced the metric view, last or
/// before.
pub(crate) async fn wrote(
    conn: &mut PgConnection,
    writer: Writer,
    id: Uuid,
    statement: Uuid,
) -> Result<bool, sqlx::Error> {
    let wrote: Option<bool> = sqlx::query_scalar(
        "SELECT created_by_statement = $2 OR $2 = ANY(earlier_statements) FROM metric_views \
         WHERE org_id = $3 AND workspace_id = $4 AND object_id = $1",
    )
    .bind(id)
    .bind(statement)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .fetch_optional(conn)
    .await?;
    Ok(wrote.unwrap_or(false))
}

/// Inserts a metric view and answers its id.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    writer: Writer,
    schema: &SchemaRow,
    name: &str,
    definition: &Definition,
) -> Result<(Uuid, String), IcebergError> {
    let name = Name::new(NameLevel::Object, name)?;
    lock_live_schema(conn, schema).await?;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, comment, \
         state, created_by) VALUES ($1, $2, $3, $4, 'metric_view', 'relation', $5, $6, $7, $8, 'live', $7)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(schema.id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(writer.principal)
    .bind(&definition.comment)
    .execute(&mut *conn)
    .await
    .map_err(|e| {
        if is_unique_violation(&e) {
            IcebergError::NameTaken {
                name: format!("{}.{}", schema.name, name.name),
                existing_kind: None,
            }
        } else {
            e.into()
        }
    })?;
    sqlx::query(
        "INSERT INTO metric_views (org_id, workspace_id, object_id, yaml, spec_version, source_type, source_text, \
         source_ids, resolved_in, parse_options, fields, schema_json, properties, created_by_statement, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(&definition.yaml)
    .bind(&definition.spec_version)
    .bind(&definition.source_type)
    .bind(&definition.source_text)
    .bind(&definition.source_ids)
    .bind(&definition.resolved_in)
    .bind(&definition.parse_options)
    .bind(&definition.fields)
    .bind(&definition.schema_json)
    .bind(&definition.properties)
    .bind(definition.statement_id)
    .bind(writer.principal)
    .execute(&mut *conn)
    .await
    .map_err(stored)?;
    Ok((id, name.name))
}

/// Replaces the definition, keeping the object's id and grants, and answers
/// the new version.
pub(crate) async fn replace(
    conn: &mut PgConnection,
    writer: Writer,
    id: Uuid,
    definition: &Definition,
) -> Result<i64, IcebergError> {
    sqlx::query(
        "UPDATE metric_views SET yaml = $2, spec_version = $3, source_type = $4, source_text = $5, source_ids = $6, \
         resolved_in = $7, parse_options = $8, fields = $9, schema_json = $10, properties = $11, \
         created_by_statement = $12, earlier_statements = (array_prepend(created_by_statement, earlier_statements))[1:100], \
         updated_at = now() WHERE org_id = $13 AND workspace_id = $14 AND object_id = $1",
    )
    .bind(id)
    .bind(&definition.yaml)
    .bind(&definition.spec_version)
    .bind(&definition.source_type)
    .bind(&definition.source_text)
    .bind(&definition.source_ids)
    .bind(&definition.resolved_in)
    .bind(&definition.parse_options)
    .bind(&definition.fields)
    .bind(&definition.schema_json)
    .bind(&definition.properties)
    .bind(definition.statement_id)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .execute(&mut *conn)
    .await
    .map_err(stored)?;
    let version = sqlx::query_scalar(
        "UPDATE objects SET comment = $2, updated_at = now(), version = version + 1 \
         WHERE org_id = $3 AND workspace_id = $4 AND id = $1 RETURNING version",
    )
    .bind(id)
    .bind(&definition.comment)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(version)
}

/// Refuses a definition whose stored text is over a size the `metric_views`
/// table holds, for a write that stores nothing.
pub(crate) async fn fits(
    conn: &mut PgConnection,
    definition: &Definition,
) -> Result<(), IcebergError> {
    let fits: bool = sqlx::query_scalar(
        "SELECT octet_length($1::jsonb::text) <= 16384 AND octet_length($2::jsonb::text) <= 16384 \
         AND octet_length($3::jsonb::text) <= 262144 AND octet_length($4::jsonb::text) <= 262144 \
         AND octet_length($5::jsonb::text) <= 65536",
    )
    .bind(&definition.resolved_in)
    .bind(&definition.parse_options)
    .bind(&definition.fields)
    .bind(&definition.schema_json)
    .bind(&definition.properties)
    .fetch_one(conn)
    .await?;
    if fits {
        Ok(())
    } else {
        Err(IcebergError::MetricViewTooLarge("stored size"))
    }
}

/// The column sizes are of the stored text, which may be longer than what was
/// sent.
fn stored(e: sqlx::Error) -> IcebergError {
    let check = e
        .as_database_error()
        .is_some_and(|db| db.is_check_violation());
    if check {
        IcebergError::MetricViewTooLarge("stored size")
    } else {
        e.into()
    }
}

/// What the load route answers; `None` when the metric view is no longer
/// live.
pub(crate) async fn load(
    conn: &mut PgConnection,
    writer: Writer,
    id: Uuid,
) -> Result<Option<Value>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('id', o.id, 'version', o.version, 'yaml', m.yaml, 'spec_version', m.spec_version, \
         'source_type', m.source_type, 'source_text', m.source_text, 'resolved_in', m.resolved_in, \
         'parse_options', m.parse_options, 'schema_json', m.schema_json) \
         FROM objects o JOIN metric_views m ON m.org_id = o.org_id AND m.workspace_id = o.workspace_id \
         AND m.object_id = o.id WHERE o.org_id = $2 AND o.workspace_id = $3 AND o.id = $1 \
         AND o.deleted_at IS NULL AND o.state = 'live'",
    )
    .bind(id)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .fetch_optional(conn)
    .await
}

/// Moves the metric view to the trash and answers the new version.
pub(crate) async fn trash(
    conn: &mut PgConnection,
    writer: Writer,
    id: Uuid,
    trash_micros: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE objects SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 \
         WHERE org_id = $4 AND workspace_id = $5 AND id = $1 AND deleted_at IS NULL RETURNING version",
    )
    .bind(id)
    .bind(trash_micros)
    .bind(writer.principal)
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .fetch_one(conn)
    .await
}
