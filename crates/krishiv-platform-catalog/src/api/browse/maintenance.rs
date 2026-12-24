// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The maintenance settings of a workspace and of a table: `GET` and `PUT` of `/maintenance` and
//! `/tables/{id}/maintenance` (the access rules are in [`super::super::routes`]).
//!
//! A table's setting wins over its workspace's, key by key, and the workspace's over the default. A `PUT` replaces
//! all of one level's settings: a key left out, or `null`, is inherited again. The row stays when it holds nothing
//! any more, so a version is never used twice; without a row the version is 0.
//!
//! Here are only the settings. Nothing in this module deletes a snapshot or a file.

use axum::extract::Path;
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, HttpError, IfMatch, MountError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use uuid::Uuid;

use super::super::routes;
use super::super::trash_gate::Need;
use super::super::wire::{
    Maintenance, MaintenanceExpiry, MaintenanceFlag, MaintenanceNumber, MaintenanceOrphans,
    MaintenanceSource, MaintenanceUpdate, SecurableKind,
};
use super::writes::{SYSTEM, Write};
use super::{
    BrowseRoutes, Level, Row, Stop, Who, apart, id_of, seen, signed_in, tagged, workspace_of,
};
use crate::iceberg::store::table_by_id;
use crate::trash::OPEN_EDITION_PERIOD;

/// A number's default and bounds.
struct Bounds {
    default: i32,
    floor: i32,
    ceiling: i32,
}

const MAX_DAYS: i32 = 3_650;
/// Snapshots are kept as long as dropped tables: the default follows the trash's period, which is the same for
/// every plan today.
const KEEP_DAYS: Bounds = Bounds {
    default: (OPEN_EDITION_PERIOD.as_hours() / 24) as i32,
    floor: 1,
    ceiling: MAX_DAYS,
};
const KEEP_LAST: Bounds = Bounds {
    default: 1,
    floor: 1,
    ceiling: 10_000,
};
/// A file younger than this may belong to a commit still being written, so the floor is the default. It is the
/// only bound: a table may go below its workspace's number, not below this one.
const OLDER_THAN_DAYS: Bounds = Bounds {
    default: 7,
    floor: 7,
    ceiling: MAX_DAYS,
};
const EXPIRY_ENABLED: bool = true;
/// Off until somebody turns it on: a self-hosted store may keep no older versions, and then a deleted file is gone.
const ORPHANS_ENABLED: bool = false;

/// What one level sets itself; `None` is inherited.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
struct Own {
    expiry_enabled: Option<bool>,
    expiry_keep_days: Option<i32>,
    expiry_keep_last: Option<i32>,
    orphans_enabled: Option<bool>,
    orphans_older_than_days: Option<i32>,
}

#[derive(Debug, Clone, Default, sqlx::FromRow)]
struct Held {
    #[sqlx(flatten)]
    own: Own,
    version: i64,
}

impl Own {
    /// The settings `body` asks for, each number within its bounds; every one that is not is named.
    fn asked(body: &MaintenanceUpdate) -> Result<Self, ApiError> {
        let mut problems = Vec::new();
        let mut number = |field: &str, asked: Option<i64>, bounds: &Bounds| {
            let asked = asked?;
            let fits = i32::try_from(asked)
                .ok()
                .filter(|n| (bounds.floor..=bounds.ceiling).contains(n));
            if fits.is_none() {
                problems.push(FieldProblem {
                    field: field.to_owned(),
                    problem: format!("must be from {} to {}", bounds.floor, bounds.ceiling),
                });
            }
            fits
        };
        let own = Self {
            expiry_enabled: body.snapshot_expiry.enabled,
            expiry_keep_days: number(
                "snapshot_expiry.keep_days",
                body.snapshot_expiry.keep_days,
                &KEEP_DAYS,
            ),
            expiry_keep_last: number(
                "snapshot_expiry.keep_last",
                body.snapshot_expiry.keep_last,
                &KEEP_LAST,
            ),
            orphans_enabled: body.orphans.enabled,
            orphans_older_than_days: number(
                "orphans.older_than_days",
                body.orphans.older_than_days,
                &OLDER_THAN_DAYS,
            ),
        };
        if problems.is_empty() {
            Ok(own)
        } else {
            Err(ApiError::invalid_fields(
                "The request is not valid.",
                problems,
            ))
        }
    }

    /// Each setting's name in the audit record, with its value.
    fn named(&self) -> [(&'static str, Option<String>); 5] {
        let flag = |v: Option<bool>| v.map(|v| v.to_string());
        let number = |v: Option<i32>| v.map(|v| v.to_string());
        [
            ("expiry_enabled", flag(self.expiry_enabled)),
            ("expiry_keep_days", number(self.expiry_keep_days)),
            ("expiry_keep_last", number(self.expiry_keep_last)),
            ("orphans_enabled", flag(self.orphans_enabled)),
            (
                "orphans_older_than_days",
                number(self.orphans_older_than_days),
            ),
        ]
    }
}

/// The settings of a level as they apply: `table` is `None` for the workspace's own.
fn answer(workspace: &Held, table: Option<&Held>, can_change: bool, applies: bool) -> Maintenance {
    let shown = table.unwrap_or(workspace);
    Maintenance {
        version: shown.version,
        can_change,
        applies,
        snapshot_expiry: MaintenanceExpiry {
            enabled: flag(workspace, table, |o| o.expiry_enabled, EXPIRY_ENABLED),
            keep_days: number(workspace, table, |o| o.expiry_keep_days, &KEEP_DAYS),
            keep_last: number(workspace, table, |o| o.expiry_keep_last, &KEEP_LAST),
        },
        orphans: MaintenanceOrphans {
            enabled: flag(workspace, table, |o| o.orphans_enabled, ORPHANS_ENABLED),
            older_than_days: number(
                workspace,
                table,
                |o| o.orphans_older_than_days,
                &OLDER_THAN_DAYS,
            ),
        },
    }
}

/// The value that applies, where it is set, and the value that applies without this level's own.
fn resolved<T: Copy>(
    workspace: &Held,
    table: Option<&Held>,
    key: impl Fn(&Own) -> Option<T>,
    default: T,
) -> (T, MaintenanceSource, T) {
    let of_workspace = key(&workspace.own);
    let Some(table) = table else {
        return match of_workspace {
            Some(v) => (v, MaintenanceSource::Workspace, default),
            None => (default, MaintenanceSource::Default, default),
        };
    };
    let (inherited, from) = match of_workspace {
        Some(v) => (v, MaintenanceSource::Workspace),
        None => (default, MaintenanceSource::Default),
    };
    match key(&table.own) {
        Some(v) => (v, MaintenanceSource::Table, inherited),
        None => (inherited, from, inherited),
    }
}

fn flag(
    workspace: &Held,
    table: Option<&Held>,
    key: impl Fn(&Own) -> Option<bool>,
    default: bool,
) -> MaintenanceFlag {
    let (value, source, inherited) = resolved(workspace, table, key, default);
    MaintenanceFlag {
        value,
        source,
        inherited,
    }
}

fn number(
    workspace: &Held,
    table: Option<&Held>,
    key: impl Fn(&Own) -> Option<i32>,
    bounds: &Bounds,
) -> MaintenanceNumber {
    let (value, source, inherited) = resolved(workspace, table, key, bounds.default);
    MaintenanceNumber {
        value: value.into(),
        source,
        inherited: inherited.into(),
        floor: bounds.floor.into(),
        ceiling: bounds.ceiling.into(),
    }
}

/// The settings of the workspace (`object` is `None`) or of a table; without a row, none, at version 0.
async fn held(tx: &mut TenantTx, workspace: Uuid, object: Option<Uuid>) -> Result<Held, Stop> {
    let held: Option<Held> = sqlx::query_as(
        "SELECT expiry_enabled, expiry_keep_days, expiry_keep_last, orphans_enabled, orphans_older_than_days, \
         version FROM maintenance_policies WHERE workspace_id = $1 AND object_id IS NOT DISTINCT FROM $2",
    )
    .bind(workspace)
    .bind(object)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(held.unwrap_or_default())
}

/// Whether Krishiv cleans this table: one it manages itself, in a catalog of its own.
async fn cleaned(tx: &mut TenantTx, row: &Row, id: Uuid) -> Result<bool, Stop> {
    if matches!(row.c_kind.as_str(), "foreign" | "system") {
        return Ok(false);
    }
    Ok(table_by_id(tx, id).await?.is_some_and(|t| t.managed))
}

/// Writes `asked` over `before` when it differs, with its record. The caller holds the level's lock.
async fn replace(
    tx: &mut TenantTx,
    write: &Write<'_>,
    object: Option<Uuid>,
    subject: Object<'_>,
    before: Held,
    asked: Own,
) -> Result<Held, Stop> {
    if asked == before.own {
        return Ok(before);
    }
    let version: i64 = sqlx::query_scalar(
        "INSERT INTO maintenance_policies (org_id, workspace_id, id, object_id, object_kind, expiry_enabled, \
         expiry_keep_days, expiry_keep_last, orphans_enabled, orphans_older_than_days) \
         VALUES ($1, $2, $3, $4, CASE WHEN $4::uuid IS NULL THEN NULL ELSE 'table' END, $5, $6, $7, $8, $9) \
         ON CONFLICT (org_id, workspace_id, object_id) DO UPDATE SET expiry_enabled = excluded.expiry_enabled, \
         expiry_keep_days = excluded.expiry_keep_days, expiry_keep_last = excluded.expiry_keep_last, \
         orphans_enabled = excluded.orphans_enabled, orphans_older_than_days = excluded.orphans_older_than_days, \
         version = maintenance_policies.version + 1, updated_at = now() RETURNING version",
    )
    .bind(write.caller.org_id)
    .bind(write.workspace)
    .bind(Uuid::new_v4())
    .bind(object)
    .bind(asked.expiry_enabled)
    .bind(asked.expiry_keep_days)
    .bind(asked.expiry_keep_last)
    .bind(asked.orphans_enabled)
    .bind(asked.orphans_older_than_days)
    .fetch_one(&mut **tx)
    .await?;
    let (old, new) = (before.own.named(), asked.named());
    let changes: Vec<Change<'_>> = old
        .iter()
        .zip(&new)
        .filter(|((_, before), (_, after))| before != after)
        .map(|((field, before), (_, after))| Change {
            field,
            before: before.as_deref(),
            after: after.as_deref(),
            secret: false,
        })
        .collect();
    write
        .recorder
        .record(
            tx,
            write.entry,
            &Changed {
                table: RecordTable::Workspace,
                object: subject,
                changes: &changes,
                details: &[],
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    Ok(Held {
        own: asked,
        version,
    })
}

impl BrowseRoutes {
    /// `GET /maintenance`.
    async fn workspace_maintenance(
        &self,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<Maintenance, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let own = held(&mut tx, workspace, None).await?;
        tx.commit().await?;
        Ok(answer(&own, None, rights.admin(), true))
    }

    /// `GET /tables/{id}/maintenance`.
    async fn table_maintenance(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
    ) -> Result<Maintenance, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if !row.may(rights.as_ref(), Need::Read)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                "You may not read this table, so not its maintenance settings either.",
            ));
        }
        let applies = cleaned(&mut tx, &row, id).await?;
        let can_change = applies && row.may(rights.as_ref(), Need::Manage)?;
        let of_workspace = held(&mut tx, workspace, None).await?;
        let own = held(&mut tx, workspace, Some(id)).await?;
        tx.commit().await?;
        Ok(answer(&of_workspace, Some(&own), can_change, applies))
    }

    /// `PUT /maintenance`; `write.id` is the workspace.
    async fn set_workspace_maintenance(
        &self,
        write: &Write<'_>,
        body: &MaintenanceUpdate,
        if_match: &IfMatch,
    ) -> Result<Maintenance, Stop> {
        let (mut tx, rights) = self.locked(write).await?;
        if !rights.admin() {
            let (id, principal) = rights.party();
            return Err(Stop::Denied {
                message: "Only an admin of the workspace changes its maintenance settings.",
                action: write.action(),
                privilege: "MANAGE",
                policies: Vec::new(),
                party: (id.to_owned(), principal),
                kind: "workspace",
            });
        }
        let asked = Own::asked(body)?;
        // The row may not be there yet, so the lock is not on it.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('maintenance:' || $1::text, 0))",
        )
        .bind(write.workspace)
        .execute(&mut *tx)
        .await?;
        let before = held(&mut tx, write.workspace, None).await?;
        if_match.check(u64::try_from(before.version).unwrap_or(0))?;
        let id = write.workspace.to_string();
        let subject = Object {
            kind: "workspace",
            id: Some(&id),
            name: None,
        };
        let own = replace(&mut tx, write, None, subject, before, asked).await?;
        tx.commit().await?;
        Ok(answer(&own, None, true, true))
    }

    /// `PUT /tables/{id}/maintenance`.
    async fn set_table_maintenance(
        &self,
        write: &Write<'_>,
        body: &MaintenanceUpdate,
        if_match: &IfMatch,
    ) -> Result<Maintenance, Stop> {
        let (mut tx, rights) = self.locked(write).await?;
        let row = Self::held(&mut tx, &rights, Level::Object, write.id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if row.c_kind == "system" {
            return Err(ApiError::new(ErrorCode::PermissionDenied, SYSTEM).into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                write.action(),
                "MANAGE",
                "You may not change this table's maintenance settings.",
            ));
        }
        if !cleaned(&mut tx, &row, write.id).await? {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Krishiv does not clean this table, so it has no maintenance settings.",
            )
            .into());
        }
        let asked = Own::asked(body)?;
        let before = held(&mut tx, write.workspace, Some(write.id)).await?;
        if_match.check(u64::try_from(before.version).unwrap_or(0))?;
        let of_workspace = held(&mut tx, write.workspace, None).await?;
        let (id, full_name) = (write.id.to_string(), row.full_name());
        let subject = Object {
            kind: kind.word(),
            id: Some(&id),
            name: Some(&full_name),
        };
        let own = replace(&mut tx, write, Some(write.id), subject, before, asked).await?;
        tx.commit().await?;
        Ok(answer(&of_workspace, Some(&own), true, true))
    }
}

/// Mounts the four routes.
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [of_workspace, of_table, set_workspace, set_table] = [(); 4].map(|()| browse.clone());
    router
        .mount(
            &routes::WORKSPACE_MAINTENANCE,
            move |caller: Who, recorder: Recorder, Path(ws): Path<String>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let browse = of_workspace;
                let shown = browse.workspace_maintenance(&caller, workspace).await;
                let shown = browse
                    .answered(shown, &caller, workspace, workspace, &recorder)
                    .await?;
                Ok::<_, HttpError>(tagged(shown.version, shown))
            },
        )?
        .mount(
            &routes::TABLE_MAINTENANCE,
            move |caller: Who, recorder: Recorder, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let browse = of_table;
                let shown = browse.table_maintenance(&caller, workspace, id).await;
                let shown = browse
                    .answered(shown, &caller, workspace, id, &recorder)
                    .await?;
                Ok::<_, HttpError>(tagged(shown.version, shown))
            },
        )?
        .mount(
            &routes::WORKSPACE_MAINTENANCE_PUT,
            move |caller: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<MaintenanceUpdate>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let browse = set_workspace;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id: workspace,
                        entry: &routes::WORKSPACE_MAINTENANCE_PUT,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let set = browse
                        .set_workspace_maintenance(&write, &body, &if_match)
                        .await;
                    let set = browse
                        .answered(set, &caller, workspace, workspace, &recorder)
                        .await?;
                    Ok(tagged(set.version, set))
                })
                .await
            },
        )?
        .mount(
            &routes::TABLE_MAINTENANCE_PUT,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<MaintenanceUpdate>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let browse = set_table;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::TABLE_MAINTENANCE_PUT,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let set = browse.set_table_maintenance(&write, &body, &if_match).await;
                    let set = browse
                        .answered(set, &caller, workspace, id, &recorder)
                        .await?;
                    Ok(tagged(set.version, set))
                })
                .await
            },
        )
}
