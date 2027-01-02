// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes of live securables: `DELETE` of a catalog, a schema and an object, `POST` of a catalog, a schema
//! and a volume, `PATCH` of a catalog's and a schema's comment and `:rename` of an object (the access rules are in [`super::routes`]).
//!
//! Each runs as the trash's routes do ([`crate::api::trash_routes`]): one transaction under the workspace's
//! permission lock, the row locked before it is read for the decision, a hidden securable answered as an absent one
//! (`404`), a refusal of a caller who sees it recorded, and the change's record, event and idempotency answer
//! committed with it. Nobody changes what lies in the `system` catalog: that `403` has no record, since no grant is
//! missing.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::idempotency::{self, Reservation, StoredAnswer};
use krishiv_platform_api::{Caller, IfMatch, RouteEntry};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId};
use serde_json::Value;
use uuid::Uuid;

use super::super::trash_gate::Need;
use super::super::wire::{
    CatalogCreate, DropAnswer, ObjectPatch, RenameRequest, SchemaCreate, SecurableKind,
    VolumeCreate,
};
use super::{
    BrowseRoutes, Denial, LOCK_WAIT, Level, MAX_COMMENT, Rights, Row, Stop, foreign, internal,
    refused,
};
use crate::iceberg::error::IcebergError;
use crate::iceberg::store::{
    COMMENT_PROPERTY, Writer, catalog_by_id, create_foreign_catalog, create_managed_catalog,
    create_schema, find_schema,
};
use crate::trash::{OPEN_EDITION_PERIOD, TrashError};
use crate::volumes::create::{CreateVolumeError, create_volume};
use crate::{Name, NameLevel};

/// One write's request, read.
pub(super) struct Write<'a> {
    pub(super) caller: &'a Caller,
    pub(super) workspace: Uuid,
    pub(super) id: Uuid,
    pub(super) entry: &'static RouteEntry,
    pub(super) recorder: &'a Recorder,
    pub(super) reservation: Option<&'a Reservation>,
}

impl Write<'_> {
    pub(super) fn action(&self) -> &'static str {
        match self.entry.audit {
            krishiv_platform_api::Audit::Action(a)
            | krishiv_platform_api::Audit::AuditedRead(a) => a,
            krishiv_platform_api::Audit::ReadNotRecorded => "",
        }
    }
}

pub(super) const SYSTEM: &str = "Nobody changes what lies in the `system` catalog.";

impl BrowseRoutes {
    /// A transaction for a write, its locks waiting [`LOCK_WAIT`] at most, and the caller's rights read under the
    /// workspace's permission lock.
    pub(super) async fn locked(&self, write: &Write<'_>) -> Result<(TenantTx, Rights), Stop> {
        let mut tx = self
            .store
            .workspace(write.caller.org_id, write.workspace)
            .await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(LOCK_WAIT)
            .execute(&mut *tx)
            .await?;
        let rights = self
            .gate
            .rights(&mut tx, write.caller, write.workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((tx, rights))
    }

    /// The live securable `id` of `level` the caller sees, its row locked; else `404`.
    pub(super) async fn held(
        tx: &mut TenantTx,
        rights: &Rights,
        level: Level,
        id: Uuid,
    ) -> Result<Row, Stop> {
        // A hidden securable is absent also while another request holds its lock.
        super::seen(tx, rights.as_ref(), level, id).await?;
        sqlx::query(match level {
            Level::Catalog => "SELECT 1 FROM catalogs WHERE id = $1 FOR UPDATE",
            Level::Schema => "SELECT 1 FROM schemas WHERE id = $1 FOR UPDATE",
            Level::Object => "SELECT 1 FROM objects WHERE id = $1 FOR UPDATE",
        })
        .bind(id)
        .execute(&mut **tx)
        .await?;
        super::seen(tx, rights.as_ref(), level, id).await
    }

    /// `DELETE` of the securable of `level`: to the trash (or deleted, by [`Trash`]'s rules), `cascade` taking what
    /// lies in it along.
    pub(super) async fn drop(
        &self,
        write: &Write<'_>,
        level: Level,
        cascade: Option<bool>,
        if_match: &IfMatch,
    ) -> Result<Response, Stop> {
        if level == Level::Object && cascade.is_some() {
            return Err(refused(
                "cascade",
                "is for a catalog or a schema; an object holds nothing",
            )
            .into());
        }
        let cascade = cascade.unwrap_or(false);
        let now = self.clock.now();
        let (mut tx, rights) = self.locked(write).await?;
        let row = Self::held(&mut tx, &rights, level, write.id).await?;
        let kind = row.kind()?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        // What every workspace and every person has is never dropped, not even by an admin: nothing would make it
        // again. Nobody has the right, so no grant is missing and nothing is recorded.
        let default: Option<String> = match level {
            Level::Catalog => {
                sqlx::query_scalar("SELECT role FROM catalogs WHERE id = $1")
                    .bind(write.id)
                    .fetch_one(&mut *tx)
                    .await?
            }
            Level::Schema | Level::Object => None,
        };
        if default.is_some() {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "A workspace's default catalog is never dropped.",
            )
            .into());
        }
        if level == Level::Schema && row.personal_of.is_some() {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "A person's own schema is never dropped.",
            )
            .into());
        }
        if !rights.admin() && !rights.may_drop(&row.path()?, row.c_kind == "foreign") {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                write.action(),
                "MANAGE",
                "You may not drop this securable.",
            ));
        }
        if_match.check(version_of(&row)?)?;
        let by = write.caller.principal_id;
        let trash = &self.trash;
        match level {
            Level::Catalog => {
                trash
                    .drop_catalog(&mut tx, write.id, cascade, by, now, OPEN_EDITION_PERIOD)
                    .await
            }
            Level::Schema => {
                trash
                    .drop_schema(&mut tx, write.id, cascade, by, now, OPEN_EDITION_PERIOD)
                    .await
            }
            Level::Object => {
                trash
                    .drop_object(&mut tx, write.id, by, now, OPEN_EDITION_PERIOD)
                    .await
            }
        }
        .map_err(|e| drop_refused(&e))?;
        let version: Option<i64> = sqlx::query_scalar(match level {
            Level::Catalog => "SELECT version FROM catalogs WHERE id = $1",
            Level::Schema => "SELECT version FROM schemas WHERE id = $1",
            Level::Object => "SELECT version FROM objects WHERE id = $1",
        })
        .bind(write.id)
        .fetch_optional(&mut *tx)
        .await?;
        let answer = DropAnswer {
            id: write.id.to_string(),
            kind,
            full_name: row.full_name(),
            in_trash: version.is_some(),
        };
        let cascade = cascade.to_string();
        let in_trash = answer.in_trash.to_string();
        let mut details = vec![("in_trash", in_trash.as_str())];
        if level != Level::Object {
            details.push(("cascade", cascade.as_str()));
        }
        let facts = serde_json::json!({ "in_trash": answer.in_trash });
        trace(
            &mut tx,
            write,
            Traced {
                event: "object.dropped",
                kind,
                id: write.id,
                full_name: &answer.full_name,
                seq: version.unwrap_or(row.version + 1),
                details: &details,
                facts,
            },
        )
        .await?;
        stored(tx, write, StatusCode::OK, &answer).await
    }

    /// `POST /catalogs`: a managed or a foreign catalog of the workspace, owned by the caller.
    pub(super) async fn create_catalog(
        &self,
        write: &Write<'_>,
        body: CatalogCreate,
    ) -> Result<Response, Stop> {
        Name::new(NameLevel::Catalog, &body.name).map_err(|e| refused("name", &e.to_string()))?;
        if let Some(text) = &body.comment {
            checked(text)?;
        }
        let foreign = foreign::wanted(body.kind, body.connection.as_deref(), body.options)?;
        let (mut tx, rights) = self.locked(write).await?;
        if !rights.admin() && !rights.may_create(&[], SecurableKind::Catalog) {
            let (id, principal) = rights.party();
            return Err(Stop::Denied(Box::new(Denial {
                message: "You may not create a catalog in this workspace.",
                action: write.action(),
                privilege: "CREATE CATALOG",
                policies: Vec::new(),
                party: (id.to_owned(), principal),
                kind: "workspace",
                on: None,
            })));
        }
        let writer = Writer {
            org_id: write.caller.org_id,
            workspace_id: write.workspace,
            principal: write.caller.principal_id,
        };
        let foreign_connection = foreign.as_ref().map(|(connection, _)| *connection);
        let made = match foreign {
            None => create_managed_catalog(&mut tx, writer, &body.name).await,
            Some((connection, options)) => {
                foreign::register(self, &mut tx, &rights, write, connection, &options).await?;
                create_foreign_catalog(
                    &mut tx,
                    writer,
                    &body.name,
                    connection.as_uuid(),
                    &foreign::json_of(&options)?,
                )
                .await
            }
        };
        let catalog = made.map_err(|e| create_refused(&e))?;
        if let Some(comment) = &body.comment {
            sqlx::query("UPDATE catalogs SET comment = $2 WHERE id = $1")
                .bind(catalog.id)
                .bind(comment)
                .execute(&mut *tx)
                .await?;
        }
        let created = super::live(&mut tx, Level::Catalog, catalog.id).await?;
        let full_name = created.full_name();
        let connection = foreign_connection.map(|c| c.to_string());
        let details: Vec<(&str, &str)> = connection
            .iter()
            .map(|c| ("connection", c.as_str()))
            .collect();
        trace(
            &mut tx,
            write,
            Traced {
                event: "catalog.created",
                kind: SecurableKind::Catalog,
                id: catalog.id,
                full_name: &full_name,
                seq: created.version,
                details: &details,
                facts: serde_json::json!({}),
            },
        )
        .await?;
        let item = created.catalog()?;
        stored(tx, write, StatusCode::CREATED, &item).await
    }

    /// `POST /catalogs/{cat}/schemas`.
    pub(super) async fn create_schema(
        &self,
        write: &Write<'_>,
        body: SchemaCreate,
    ) -> Result<Response, Stop> {
        let name = Name::new(NameLevel::Schema, &body.name)
            .map_err(|e| refused("name", &e.to_string()))?;
        if let Some(text) = &body.comment {
            checked(text)?;
        }
        let (mut tx, rights) = self.locked(write).await?;
        let row = super::seen(&mut tx, rights.as_ref(), Level::Catalog, write.id).await?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        if row.c_kind == "foreign" {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "This catalog takes no schema: it shows the schemas of its database.",
            )
            .into());
        }
        let path = row.path()?;
        if !rights.admin() && !rights.may_create(&path, SecurableKind::Schema) {
            return Err(Stop::denied(
                rights.as_ref(),
                SecurableKind::Catalog,
                write.action(),
                "CREATE SCHEMA",
                "You may not create a schema in this catalog.",
            ));
        }
        let catalog = catalog_by_id(&mut tx, write.id)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let writer = Writer {
            org_id: write.caller.org_id,
            workspace_id: write.workspace,
            principal: write.caller.principal_id,
        };
        let properties = body
            .comment
            .map(|c| (COMMENT_PROPERTY.to_owned(), c))
            .into_iter()
            .collect();
        let schema = create_schema(&mut tx, writer, &catalog, &name.name, properties)
            .await
            .map_err(|e| create_refused(&e))?;
        let created = super::live(&mut tx, Level::Schema, schema.id).await?;
        let full_name = created.full_name();
        trace(
            &mut tx,
            write,
            Traced {
                event: "schema.created",
                kind: SecurableKind::Schema,
                id: schema.id,
                full_name: &full_name,
                seq: created.version,
                details: &[],
                facts: serde_json::json!({}),
            },
        )
        .await?;
        let item = created.schema()?;
        stored(tx, write, StatusCode::CREATED, &item).await
    }

    /// `POST /schemas/{sch}/volumes`: a managed volume of the schema, owned by the caller.
    pub(super) async fn create_volume(
        &self,
        write: &Write<'_>,
        body: VolumeCreate,
    ) -> Result<Response, Stop> {
        Name::new(NameLevel::Object, &body.name).map_err(|e| refused("name", &e.to_string()))?;
        if let Some(text) = &body.comment {
            checked(text)?;
        }
        let (mut tx, rights) = self.locked(write).await?;
        let row = super::seen(&mut tx, rights.as_ref(), Level::Schema, write.id).await?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        let path = row.path()?;
        if !rights.admin() && !rights.may_create(&path, SecurableKind::Volume) {
            return Err(Stop::denied(
                rights.as_ref(),
                SecurableKind::Schema,
                write.action(),
                "CREATE VOLUME",
                "You may not create a volume in this schema.",
            ));
        }
        let catalog = catalog_by_id(&mut tx, row.c_id)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let schema_name = row.s_name.as_deref().ok_or_else(ApiError::not_found)?;
        // Found by name: it must be the schema the rights were checked on, not one made under that name since.
        let schema = find_schema(&mut tx, catalog.id, schema_name)
            .await?
            .filter(|s| s.id == write.id)
            .ok_or_else(ApiError::not_found)?;
        let writer = Writer {
            org_id: write.caller.org_id,
            workspace_id: write.workspace,
            principal: write.caller.principal_id,
        };
        let volume = create_volume(
            &mut tx,
            writer,
            &catalog,
            &schema,
            &body.name,
            body.versions,
        )
        .await
        .map_err(|e| volume_refused(&e))?;
        if let Some(comment) = &body.comment {
            sqlx::query("UPDATE objects SET comment = $2 WHERE id = $1")
                .bind(volume.id)
                .bind(comment)
                .execute(&mut *tx)
                .await?;
        }
        let created = super::live(&mut tx, Level::Object, volume.id).await?;
        let full_name = created.full_name();
        trace(
            &mut tx,
            write,
            Traced {
                event: "object.created",
                kind: SecurableKind::Volume,
                id: volume.id,
                full_name: &full_name,
                seq: created.version,
                details: &[],
                facts: serde_json::json!({}),
            },
        )
        .await?;
        let item = created.object()?;
        stored(tx, write, StatusCode::CREATED, &item).await
    }

    /// `PATCH` of a schema's comment.
    pub(super) async fn comment(
        &self,
        write: &Write<'_>,
        patch: ObjectPatch,
        if_match: &IfMatch,
    ) -> Result<Row, Stop> {
        if let Some(Some(text)) = &patch.comment {
            checked(text)?;
        }
        let (mut tx, rights) = self.locked(write).await?;
        let mut row = Self::held(&mut tx, &rights, Level::Schema, write.id).await?;
        let kind = row.kind()?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                write.action(),
                "MANAGE",
                "You may not change this securable.",
            ));
        }
        if_match.check(version_of(&row)?)?;
        if let Some(comment) = patch.comment {
            let (version, updated_at): (i64, i64) = sqlx::query_as(
                "UPDATE schemas SET comment = $2, updated_at = now(), version = version + 1 WHERE id = $1 \
                 RETURNING version, (extract(epoch FROM updated_at) * 1000000)::bigint",
            )
            .bind(write.id)
            .bind(&comment)
            .fetch_one(&mut *tx)
            .await?;
            row.comment = comment;
            row.version = version;
            row.updated_at = updated_at;
            let full_name = row.full_name();
            trace(
                &mut tx,
                write,
                Traced {
                    event: "object.altered",
                    kind,
                    id: write.id,
                    full_name: &full_name,
                    seq: version,
                    details: &[("changed", "comment")],
                    facts: serde_json::json!({ "changed": ["comment"] }),
                },
            )
            .await?;
        }
        tx.commit().await?;
        Ok(row)
    }

    /// `POST /objects/{id}:rename`: a new name, in another schema of the same catalog too. The id, and so every
    /// grant and edge, stays.
    pub(super) async fn rename(
        &self,
        write: &Write<'_>,
        body: RenameRequest,
        if_match: &IfMatch,
    ) -> Result<Response, Stop> {
        let name = Name::new(NameLevel::Object, &body.name)
            .map_err(|e| refused("name", &e.to_string()))?;
        let target = body
            .schema_id
            .as_deref()
            .map(|id| Uuid::try_parse(id).map_err(|_| refused("schema_id", "is not a schema's id")))
            .transpose()?;
        let (mut tx, rights) = self.locked(write).await?;
        // The target schema first, held against a drop, then the object: a schema's drop takes its own lock before
        // its objects', so both take them in that order.
        let into = match target {
            Some(to) => {
                let absent = |stop| absent_as(stop, "schema_id", "is no schema the caller sees");
                super::seen(&mut tx, rights.as_ref(), Level::Schema, to)
                    .await
                    .map_err(absent)?;
                sqlx::query("SELECT 1 FROM schemas WHERE id = $1 FOR SHARE")
                    .bind(to)
                    .execute(&mut *tx)
                    .await?;
                Some(
                    super::seen(&mut tx, rights.as_ref(), Level::Schema, to)
                        .await
                        .map_err(absent)?,
                )
            }
            None => None,
        };
        let row = Self::held(&mut tx, &rights, Level::Object, write.id).await?;
        let kind = row.kind()?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                write.action(),
                "MANAGE",
                "You may not rename this object.",
            ));
        }
        let from = row
            .s_id
            .ok_or_else(|| internal(Cause::new("an object's row has no schema")))?;
        let to = match into {
            Some(into) if into.id != from => {
                if into.c_id != row.c_id {
                    return Err(refused("schema_id", "is a schema of another catalog").into());
                }
                if !rights.admin() && !rights.may_create(&into.path()?, kind) {
                    return Err(Stop::denied(
                        rights.as_ref(),
                        SecurableKind::Schema,
                        write.action(),
                        "CREATE",
                        "You may not create this kind of object in the target schema.",
                    ));
                }
                into.id
            }
            _ => from,
        };
        if_match.check(version_of(&row)?)?;
        let before = row.full_name();
        let done: Result<i64, sqlx::Error> = sqlx::query_scalar(
            "UPDATE objects SET schema_id = $2, name = $3, name_key = $4, updated_at = now(), \
                    version = version + 1 WHERE id = $1 AND deleted_at IS NULL RETURNING version",
        )
        .bind(write.id)
        .bind(to)
        .bind(&name.name)
        .bind(&name.key)
        .fetch_one(&mut *tx)
        .await;
        let version = match done {
            Ok(version) => version,
            Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "A live object of the target schema has this name.",
                )
                .with_hint("Choose a free name, or rename the other object first.")
                .into());
            }
            Err(e) => return Err(e.into()),
        };
        let renamed = super::live(&mut tx, Level::Object, write.id).await?;
        let full_name = renamed.full_name();
        trace(
            &mut tx,
            write,
            Traced {
                event: "object.renamed",
                kind,
                id: write.id,
                full_name: &before,
                seq: version,
                details: &[("new_name", full_name.as_str())],
                facts: serde_json::json!({ "new_name": full_name }),
            },
        )
        .await?;
        // Its row and plain facts; what it says (columns, a view's text) is `GET /objects/{id}`'s.
        let item = renamed.object()?;
        stored(tx, write, StatusCode::OK, &item).await
    }
}

/// `404` from a look at a securable the body names, as a refusal of the body's `field`; any other stop (a lock that
/// waited too long, a failed store) keeps its own answer.
fn absent_as(stop: Stop, field: &str, problem: &str) -> Stop {
    match stop {
        Stop::Answer(e) if e.0.code() == ErrorCode::NotFound => refused(field, problem).into(),
        other => other,
    }
}

/// A comment's rules: 4,000 characters at most and no U+0000.
pub(super) fn checked(text: &str) -> Result<(), ApiError> {
    if text.contains('\0') || text.chars().count() > MAX_COMMENT {
        return Err(refused(
            "comment",
            "has at most 4,000 characters and no U+0000",
        ));
    }
    Ok(())
}

pub(super) fn version_of(row: &Row) -> Result<u64, ApiError> {
    u64::try_from(row.version).map_err(|_| internal(Cause::new("a row's version is negative")))
}

fn drop_refused(refused: &TrashError) -> ApiError {
    match refused {
        TrashError::NotFound => ApiError::not_found(),
        TrashError::NotEmpty(what) => ApiError::new(
            ErrorCode::Conflict,
            format!("The {what} holds live securables. Nothing was dropped."),
        )
        .with_hint("Drop them first, or send `cascade=true` to drop them with it."),
        TrashError::Store(e) => super::failure(e),
        _ => internal(Cause::new(
            "a drop was refused for a reason only an undrop has",
        )),
    }
}

fn create_refused(refused: &IcebergError) -> ApiError {
    match refused {
        IcebergError::ReadOnlyCatalog => ApiError::new(ErrorCode::PermissionDenied, SYSTEM),
        IcebergError::BadName(e) => super::refused("name", &e.to_string()),
        IcebergError::NoSuchWarehouse(_) => ApiError::not_found(),
        IcebergError::CatalogExists(_) => ApiError::new(
            ErrorCode::Conflict,
            "A live catalog of the workspace has this name.",
        )
        .with_hint("Choose a free name."),
        IcebergError::NamespaceExists(_) => ApiError::new(
            ErrorCode::Conflict,
            "A live schema of the catalog has this name.",
        )
        .with_hint("Choose a free name."),
        IcebergError::Transaction(e) => super::failure(e),
        // A lock waited too long, a deadlock: `503`, as every write here.
        IcebergError::Store(sqlx::Error::Database(db))
            if matches!(db.code().as_deref(), Some("55P03" | "40P01")) =>
        {
            super::super::trash_routes::busy()
        }
        _ => internal(Cause::new("a catalog's or schema's create failed")),
    }
}

fn volume_refused(refusal: &CreateVolumeError) -> ApiError {
    match refusal {
        CreateVolumeError::NotManaged(_) => ApiError::new(
            ErrorCode::InvalidRequest,
            "This catalog takes no managed volume.",
        ),
        CreateVolumeError::BadName(e) => refused("name", &e.to_string()),
        CreateVolumeError::NoSuchSchema(_) => ApiError::not_found(),
        CreateVolumeError::Exists(_) => ApiError::new(
            ErrorCode::Conflict,
            "A live volume of the schema has this name.",
        )
        .with_hint("Choose a free name."),
        // A lock waited too long, a deadlock: `503`, as every write here.
        CreateVolumeError::Store(sqlx::Error::Database(db))
            if matches!(db.code().as_deref(), Some("55P03" | "40P01")) =>
        {
            super::super::trash_routes::busy()
        }
        CreateVolumeError::NotHiddenSchema(_) | CreateVolumeError::Store(_) => {
            internal(Cause::new("a volume's create failed"))
        }
    }
}

/// What a write leaves behind.
pub(super) struct Traced<'a> {
    pub(super) event: &'static str,
    pub(super) kind: SecurableKind,
    pub(super) id: Uuid,
    /// The securable's name before the write.
    pub(super) full_name: &'a str,
    pub(super) seq: i64,
    pub(super) details: &'a [(&'a str, &'a str)],
    /// The event's fields beside `id`, `kind` and `full_name`.
    pub(super) facts: Value,
}

/// The write's record and event, in its transaction.
pub(super) async fn trace(
    tx: &mut TenantTx,
    write: &Write<'_>,
    traced: Traced<'_>,
) -> Result<(), Stop> {
    let id = traced.id.to_string();
    write
        .recorder
        .record(
            tx,
            write.entry,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: traced.kind.word(),
                    id: Some(&id),
                    name: Some(traced.full_name),
                },
                changes: &[],
                details: traced.details,
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    let mut data = serde_json::json!({
        "id": id, "kind": traced.kind.word(), "full_name": traced.full_name,
    });
    if let Value::Object(facts) = traced.facts {
        for (key, value) in facts {
            data[key] = value;
        }
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: traced.event.to_owned(),
            workspace_id: Some(write.workspace),
            subject_type: "object".to_owned(),
            subject_id: traced.id,
            seq: traced.seq,
            actor: serde_json::json!({ "principal_id": write.caller.principal_id.to_string() })
                .to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

/// Commits `tx` with the request's idempotency answer.
pub(super) async fn stored<T: serde::Serialize>(
    tx: TenantTx,
    write: &Write<'_>,
    status: StatusCode,
    body: &T,
) -> Result<Response, Stop> {
    let body = serde_json::to_value(body)
        .map_err(|_| internal(Cause::new("a write's answer does not serialise")))?;
    let answer = StoredAnswer::new(status, body);
    idempotency::commit(tx, write.reservation, &answer).await?;
    Ok(answer.into_response())
}

#[cfg(test)]
mod tests {
    use super::{checked, drop_refused};
    use crate::trash::TrashError;

    #[test]
    fn a_comment_over_the_limit_or_with_a_nul_is_refused() {
        assert!(checked(&"a".repeat(4_000)).is_ok());
        assert!(checked(&"a".repeat(4_001)).is_err());
        assert!(checked("a\0b").is_err());
    }

    #[test]
    fn a_schema_with_live_objects_is_a_conflict_that_names_cascade() {
        let e = drop_refused(&TrashError::NotEmpty("schema"));
        assert_eq!(e.code(), krishiv_platform_types::ErrorCode::Conflict);
        assert!(format!("{e:?}").contains("cascade=true"));
    }
}
