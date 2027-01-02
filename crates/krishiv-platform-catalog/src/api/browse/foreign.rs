// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes of a foreign catalog's own: which connection and database it is made over, `PATCH` of a catalog (its
//! comment, and a foreign one's schemas and stricter reads) and `:refresh`.
//!
//! **A connection the caller does not see is answered as one that is not there**: the same `400` on `connection`.

use std::collections::BTreeMap;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::idempotency::IdempotentRequest;
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, IfMatch, MountError, time_text};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ConnectionId, ErrorCode, PlatformId as _};
use serde::Deserialize;
use uuid::Uuid;

use super::super::trash_gate::{Need, TrashGate, TrashRights};
use super::super::wire::{
    CatalogPatch, CatalogRefresh, ForeignPatch, NewCatalogKind, SecurableKind,
};
use super::super::{routes, trash_routes::id_of};
use super::writes::{SYSTEM, Traced, Write, checked, stored, trace, version_of};
use super::{
    BrowseRoutes, Denial, Level, Rights, Row, Stop, Who, apart, internal, refused, tagged,
};
use crate::connections::Right;
use crate::connections::check::Manifest;
use crate::connections::foreign::ForeignOptions;
use crate::connections::object::FromObject;
use crate::connections::store::{self as connections, ConnectionRow};
use crate::context::store::Tenant;

/// The kind word of a refusal on a connection.
const CONNECTION: &str = "connection";

/// The refusal of a caller who sees the catalog without `USE` on it: its database is not asked for them.
pub(super) const NO_USE: &str = "You need `USE` on this catalog to read its database.";

/// What a foreign catalog's row holds beside every catalog's columns, as the lists read it.
#[derive(Debug, Deserialize)]
pub(super) struct Stored {
    pub(super) connection: Uuid,
    pub(super) options: ForeignOptions,
    pub(super) refreshed_at: Option<i64>,
}

impl Stored {
    pub(super) fn read(details: &str) -> Result<Self, ApiError> {
        serde_json::from_str(details)
            .map_err(|_| internal(Cause::new("a foreign catalog's options do not read")))
    }
}

pub(super) fn json_of(options: &ForeignOptions) -> Result<String, ApiError> {
    serde_json::to_string(options)
        .map_err(|_| internal(Cause::new("a foreign catalog's options do not serialise")))
}

/// The connection and the options of the foreign catalog a create asks for; `None` for a managed one.
pub(super) fn wanted(
    kind: NewCatalogKind,
    connection: Option<&str>,
    options: Option<ForeignOptions>,
) -> Result<Option<(ConnectionId, ForeignOptions)>, ApiError> {
    match kind {
        NewCatalogKind::Managed => {
            for (field, set) in [
                ("connection", connection.is_some()),
                ("options", options.is_some()),
            ] {
                if set {
                    return Err(refused(field, "is for a `foreign` catalog only"));
                }
            }
            Ok(None)
        }
        NewCatalogKind::Foreign => {
            let id = connection.ok_or_else(|| refused("connection", "is needed"))?;
            let id = id.parse().map_err(|_| no_connection())?;
            let options = options.ok_or_else(|| refused("options", "is needed"))?;
            Ok(Some((id, options)))
        }
    }
}

fn no_connection() -> ApiError {
    refused("connection", "is no connection the caller sees")
}

/// Checks that the caller may make a catalog with `options` over the connection, and holds the connection against a
/// delete until `tx` ends.
pub(super) async fn register(
    browse: &BrowseRoutes,
    tx: &mut TenantTx,
    rights: &Rights,
    write: &Write<'_>,
    connection: ConnectionId,
    options: &ForeignOptions,
) -> Result<(), Stop> {
    let row = held_connection(tx, write, connection.as_uuid())
        .await?
        .ok_or_else(no_connection)?;
    match rights.may_register(row.id, row.owner_id) {
        Right::Hidden => return Err(no_connection().into()),
        Right::Denied => {
            let message = "You may not create a foreign catalog over this connection.";
            return Err(not_over(write, rights.as_ref(), row.id, message));
        }
        Right::Allowed => {}
    }
    if row.kind != "postgres" {
        return Err(refused("connection", "is of a kind that holds no tables").into());
    }
    check(browse.gate.as_ref(), &row, options)?;
    Ok(())
}

/// The refusal of a caller who may not put this foreign catalog over its connection.
fn not_over(
    write: &Write<'_>,
    rights: &dyn TrashRights,
    connection: Uuid,
    message: &'static str,
) -> Stop {
    let (id, principal) = rights.party();
    Stop::Denied(Box::new(Denial {
        message,
        action: write.action(),
        privilege: "CREATE FOREIGN CATALOG",
        policies: Vec::new(),
        party: (id.to_owned(), principal),
        kind: CONNECTION,
        on: Some(connection),
    }))
}

/// Whether `next` shows a schema that `now` does not. `None` shows them all.
fn shows_more(now: Option<&[String]>, next: Option<&[String]>) -> bool {
    match (now, next) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(now), Some(next)) => next.iter().any(|name| !now.contains(name)),
    }
}

/// The connection's row, kept from a delete and a change until `tx` ends.
async fn held_connection(
    tx: &mut TenantTx,
    write: &Write<'_>,
    id: Uuid,
) -> Result<Option<ConnectionRow>, Stop> {
    let tenant = Tenant {
        org_id: write.caller.org_id,
        workspace_id: write.workspace,
    };
    sqlx::query(
        "SELECT 1 FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .execute(&mut **tx)
    .await?;
    Ok(connections::get(tx, tenant, id).await?)
}

/// Refuses options that cannot be used, a setting looser than the connection's among them.
fn check(
    gate: &dyn TrashGate,
    connection: &ConnectionRow,
    options: &ForeignOptions,
) -> Result<(), ApiError> {
    let held: BTreeMap<String, String> = Manifest::of(&connection.kind)
        .map(|manifest| manifest.answered(&connection.options, true))
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, value)| name.starts_with("read.") && !value.is_null())
        .map(|(name, value)| {
            let text = value.as_str().map(str::to_owned);
            (name, text.unwrap_or_else(|| value.to_string()))
        })
        .collect();
    let problems = options.problems(|name, value| {
        // The refusal does not say the connection's value: the caller may not be one who sees it.
        gate.check_setting(name, value, held.get(name).map(String::as_str))
    });
    if problems.is_empty() {
        return Ok(());
    }
    Err(ApiError::invalid_fields(
        "The request is not valid.",
        problems,
    ))
}

/// `options` with `patch` on it.
fn patched(options: &ForeignOptions, patch: ForeignPatch) -> ForeignOptions {
    let mut next = options.clone();
    if let Some(schemas) = patch.schemas {
        next.schemas = schemas;
    }
    for (name, value) in patch.settings {
        match value {
            Some(value) => next.settings.insert(name, value),
            None => next.settings.remove(&name),
        };
    }
    next
}

impl BrowseRoutes {
    /// `PATCH /catalogs/{cat}`.
    async fn patch_catalog(
        &self,
        write: &Write<'_>,
        patch: CatalogPatch,
        if_match: &IfMatch,
    ) -> Result<Row, Stop> {
        if let Some(Some(text)) = &patch.comment {
            checked(text)?;
        }
        let (mut tx, rights) = self.locked(write).await?;
        let row = Self::held(&mut tx, &rights, Level::Catalog, write.id).await?;
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                SecurableKind::Catalog,
                write.action(),
                "MANAGE",
                "You may not change this securable.",
            ));
        }
        if_match.check(version_of(&row)?)?;
        let mut changed = Vec::new();
        if let Some(comment) = &patch.comment {
            sqlx::query("UPDATE catalogs SET comment = $2 WHERE id = $1")
                .bind(write.id)
                .bind(comment)
                .execute(&mut *tx)
                .await?;
            changed.push("comment");
        }
        if let Some(asked) = patch.options {
            if row.c_kind != "foreign" {
                return Err(refused("options", "is for a `foreign` catalog only").into());
            }
            let now = Stored::read(&row.details)?;
            let next = patched(&now.options, asked);
            let connection = held_connection(&mut tx, write, now.connection)
                .await?
                .ok_or_else(|| internal(Cause::new("a foreign catalog has no connection")))?;
            // More of the connection takes what registering a catalog over it takes.
            if shows_more(now.options.schemas.as_deref(), next.schemas.as_deref())
                && rights.may_register(connection.id, connection.owner_id) != Right::Allowed
            {
                let message = "You may not show more schemas of this connection.";
                return Err(not_over(write, rights.as_ref(), connection.id, message));
            }
            check(self.gate.as_ref(), &connection, &next)?;
            if next.schemas != now.options.schemas {
                changed.push("schemas");
            }
            if next.settings != now.options.settings {
                changed.push("settings");
            }
            sqlx::query("UPDATE catalogs SET options = $2::jsonb WHERE id = $1")
                .bind(write.id)
                .bind(json_of(&next)?)
                .execute(&mut *tx)
                .await?;
        }
        if changed.is_empty() {
            tx.commit().await?;
            return Ok(row);
        }
        sqlx::query("UPDATE catalogs SET updated_at = now(), version = version + 1 WHERE id = $1")
            .bind(write.id)
            .execute(&mut *tx)
            .await?;
        let row = super::live(&mut tx, Level::Catalog, write.id).await?;
        let full_name = row.full_name();
        trace(
            &mut tx,
            write,
            Traced {
                event: "object.altered",
                kind: SecurableKind::Catalog,
                id: write.id,
                full_name: &full_name,
                seq: row.version,
                details: &[("changed", &changed.join(","))],
                facts: serde_json::json!({ "changed": changed }),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// `POST /catalogs/{cat}:refresh`. Not a change of the catalog: its version stays.
    async fn refresh(&self, write: &Write<'_>) -> Result<Response, Stop> {
        let (mut tx, rights) = self.locked(write).await?;
        let row = Self::held(&mut tx, &rights, Level::Catalog, write.id).await?;
        if row.c_kind != "foreign" {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "This catalog has nothing to refresh: only a foreign one reads from a database.",
            )
            .into());
        }
        if !row.may(rights.as_ref(), Need::Use)? {
            return Err(Stop::denied(
                rights.as_ref(),
                SecurableKind::Catalog,
                write.action(),
                "USE",
                NO_USE,
            ));
        }
        let bumped: Option<(i64, i64)> = sqlx::query_as(
            "UPDATE catalogs SET generation = generation + 1, refreshed_at = now() \
             WHERE id = $1 AND (refreshed_at IS NULL OR refreshed_at <= now() - interval '10 seconds') \
             RETURNING generation, (extract(epoch FROM refreshed_at) * 1000000)::bigint",
        )
        .bind(write.id)
        .fetch_optional(&mut *tx)
        .await?;
        let refreshed = bumped.is_some();
        let (generation, at) = match bumped {
            Some(now) => now,
            None => {
                sqlx::query_as(
                    "SELECT generation, (extract(epoch FROM refreshed_at) * 1000000)::bigint \
                     FROM catalogs WHERE id = $1",
                )
                .bind(write.id)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        let (id, full_name) = (write.id.to_string(), row.full_name());
        write
            .recorder
            .record(
                &mut tx,
                write.entry,
                &Changed {
                    table: RecordTable::Workspace,
                    object: Object {
                        kind: SecurableKind::Catalog.word(),
                        id: Some(&id),
                        name: Some(&full_name),
                    },
                    changes: &[],
                    details: &[("refreshed", if refreshed { "true" } else { "false" })],
                    compute_id: None,
                },
            )
            .await
            .map_err(|e| e.0)?;
        let answer = CatalogRefresh {
            generation,
            refreshed_at: time_text(at)?,
            refreshed,
        };
        stored(tx, write, StatusCode::OK, &answer).await
    }
}

/// Mounts `PATCH` of a catalog and `:refresh`.
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (patch, refresh) = (browse.clone(), browse.clone());
    router
        .mount(
            &routes::CATALOG_PATCH,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(FromObject(body)): ApiJson<FromObject<CatalogPatch>>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::CATALOG_PATCH,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let row = patch.patch_catalog(&write, body, &if_match).await;
                    let row = patch
                        .answered(row, &caller, workspace, id, &recorder)
                        .await?;
                    let version = row.version;
                    Ok(tagged(version, row.catalog().map_err(HttpError)?))
                })
                .await
            },
        )?
        .mount(
            &routes::CATALOG_REFRESH,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::CATALOG_REFRESH,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = refresh.refresh(&write).await;
                    refresh
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_keeps_what_it_leaves_out() {
        let read = |text: &str| serde_json::from_str::<ForeignPatch>(text);
        let now: ForeignOptions = serde_json::from_str(
            r#"{"database":"db","schemas":["a"],"settings":{"read.x":"1","read.y":"2"}}"#,
        )
        .unwrap_or_default();
        let after = |text: &str| read(text).map(|patch| patched(&now, patch)).ok();
        assert_eq!(after("{}"), Some(now.clone()));
        let all = after(r#"{"schemas":null}"#).map(|o| (o.schemas, o.settings));
        assert_eq!(all, Some((None, now.settings.clone())));
        let set = after(r#"{"settings":{"read.x":null,"read.z":"3"}}"#).map(|o| o.settings);
        let want = [("read.y", "2"), ("read.z", "3")].map(|(k, v)| (k.to_owned(), v.to_owned()));
        assert_eq!(set, Some(BTreeMap::from(want)));
        assert!(read(r#"{"database":"other"}"#).is_err());
    }

    #[test]
    fn a_schema_that_was_not_shown_is_more() {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let (one, other, both) = (names(&["a"]), names(&["b"]), names(&["a", "b"]));
        let (one, other, both) = (Some(&one[..]), Some(&other[..]), Some(&both[..]));
        for (now, next, more) in [
            (None, None, false),
            (None, one, false),
            (one, None, true),
            (one, one, false),
            (one, both, true),
            (one, other, true),
            (both, one, false),
            (one, Some(&[][..]), false),
        ] {
            assert_eq!(shows_more(now, next), more, "{now:?} {next:?}");
        }
    }

    #[test]
    fn a_managed_catalog_takes_no_connection_and_a_foreign_one_needs_it() {
        let options = || Some(ForeignOptions::default());
        let id = ConnectionId::from_uuid(Uuid::from_u128(7)).to_string();
        let ok = |kind, connection, options| wanted(kind, connection, options).is_ok();
        assert!(ok(NewCatalogKind::Managed, None, None));
        assert!(!ok(NewCatalogKind::Managed, Some(&id), None));
        assert!(!ok(NewCatalogKind::Managed, None, options()));
        assert!(ok(NewCatalogKind::Foreign, Some(&id), options()));
        assert!(!ok(NewCatalogKind::Foreign, None, options()));
        assert!(!ok(NewCatalogKind::Foreign, Some(&id), None));
        assert!(!ok(NewCatalogKind::Foreign, Some("nothing"), options()));
    }
}
