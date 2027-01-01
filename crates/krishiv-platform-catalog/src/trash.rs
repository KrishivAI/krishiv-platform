// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The trash and `UNDROP` (CT-T9).
//!
//! A drop is soft or hard by kind. A soft drop stamps `deleted_at`, `deleted_by` and `purge_after` once, from the
//! caller's `now` and period, on the row and, for a `CASCADE` drop, on every live child: **one `deleted_at` and
//! `deleted_by` for the whole tree**, so an `UNDROP` of the parent restores exactly the children dropped with it, never one dropped
//! earlier. `purge_after` follows each row's kind: the fixed-period kinds keep 7 days inside a cascade too, and an
//! undrop of the parent past such a child's `purge_after` restores the parent without it.
//! `purge_after` is fixed at the drop; a later plan change never moves it. Past `purge_after` an object is gone
//! (`404`), whether or not the purge has run.
//!
//! **Locks go in one order** in every drop and undrop: the catalog, the schemas by id, the objects by id, then the
//! hooks' rows (`grant_versions`, `grants`). An undrop reads its row's parent without a lock, locks the parent
//! (`FOR SHARE`: it cannot be dropped before the undrop commits), then the row, and checks the row again. The purge
//! takes each row with `SKIP LOCKED` just before it deletes it, so it waits for no drop, undrop or grant on
//! that row; a row it passes over is taken by a later run. Its hooks do wait: they delete the object's tag assignments
//! without the lock a tag's `DELETE` holds, so the two can deadlock. The step that loses is rolled back whole, and a
//! later run takes its rows again.
//!
//! The purge ([`TrashPurge`], housekeeping work `catalog.trash_purge`) deletes the due rows one organization and
//! workspace at a time under that workspace's settings, through the tables' `tenancy` policy. Rows without files
//! (views, metric views, functions) go at once; rows with files (managed tables, volumes, registered models and the
//! other data kinds) go only through a registered [`FolderPurge`], which removes the files first (`platformd` registers
//! one for managed tables and volumes). A row whose files it cannot remove, and every such row when none is
//! registered, is **held** in the trash past `purge_after`: never visible, never undroppable, counted by
//! [`held_for_files`]. The purge takes a row only [`PURGE_MARGIN`] after its
//! `purge_after`, so no node's clock can still undrop a row whose files it has deleted. It locks a row with files
//! and checks it is still due before the folder purge, and passes over the rows a folder purge holds (asking again
//! for each in a later step; the safety stop bounds them). With a [`FolderPurge`] the run keeps the purge safety
//! stop of `storage.md`, over the rows whose period ended; a `:purge` ([`Trash::request_purge`]) ends the period
//! of a whole tree early and has a stop per workspace ([`held_purges`]). Each purged or hard-deleted object id is given to every [`PurgeHook`] in the same
//! transaction (`platformd` registers the one that deletes the grants).
//!
//! The objects with files of a **deleted workspace** go this way too: the workspace purge (`krishiv_platform_tenancy`)
//! ends their period when the workspace's own has ended. A legal hold of the organization holds everything of its
//! deleted workspaces here as it does there.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
pub use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::records::settings::share_holds;
use krishiv_platform_store::{CrossOrgTx, StoreError};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::names::Name;
use crate::quota::{self, OverQuota};

/// The trash period of the open edition, and of views, functions, metric views and registered models on every
/// plan.
pub const OPEN_EDITION_PERIOD: SignedDuration = SignedDuration::from_hours(7 * 24);

/// How long past `purge_after` the purge waits before it takes a row: well above any clock difference between
/// nodes. An undrop answers `404` from `purge_after` on by its own node's clock, so once a row is taken every node
/// refuses it, also when the purge's step rolls back after a folder purge has deleted the row's files.
pub const PURGE_MARGIN: SignedDuration = SignedDuration::from_hours(1);

/// Kinds deleted hard at the drop: they hold definitions only. The table's `CHECK` keeps them out of the
/// trash.
pub const HARD_KINDS: [&str; 4] = ["model", "mcp_service", "space", "secret"];

/// Kinds in the trash for [`OPEN_EDITION_PERIOD`] whatever the plan.
pub const FIXED_PERIOD_KINDS: [&str; 4] = ["view", "function", "metric_view", "registered_model"];

/// How long a step of the purge goes on before it commits what it deleted.
const STEP_TIME: Duration = Duration::from_secs(60);

/// Kinds whose purge deletes rows only: they hold no files. Every other soft kind goes through a [`FolderPurge`].
pub const ROWS_ONLY_KINDS: [&str; 3] = ["view", "function", "metric_view"];

/// The kinds whose files a [`FolderPurge`] deletes, which are what the install's safety stop counts. A kind that gets
/// files the purge deletes is added here.
pub const PURGED_FILE_KINDS: [&str; 2] = ["table", "volume"];

/// The purge safety stop: a run that would purge more than this many tables or volumes holds.
pub const STOP_OBJECTS: i64 = 50;

/// The purge safety stop's bytes: 5 TB of the due tables' `stored_bytes`.
pub const STOP_BYTES: i64 = 5_000_000_000_000;

/// Why a drop or an `UNDROP` is refused.
#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    /// No live row to drop, or no row in the trash to restore (or past its `purge_after`): `404`.
    #[error("not found")]
    NotFound,
    /// A schema or catalog with live children, dropped without `CASCADE`: `conflict` (Spark's
    /// `SCHEMA_NOT_EMPTY` on the SQL path).
    #[error("the {0} is not empty; drop it with CASCADE")]
    NotEmpty(&'static str),
    /// The name is taken by a live row: `conflict`.
    #[error("{0}")]
    Conflict(String),
    /// The parent is still in the trash and must come back first: `not_ready`.
    #[error("the {0} is in the trash; UNDROP the {0} first")]
    ParentInTrash(&'static str),
    /// With what came back the parent would hold more than a limit of [`Limits`]: `quota_exceeded`.
    #[error("the {parent} would hold more than {limit} {what}")]
    OverLimit {
        /// What holds them: `workspace`, `catalog` or `schema`.
        parent: &'static str,
        /// What is counted: `catalogs`, `schemas` or `objects`.
        what: &'static str,
        /// The limit.
        limit: i64,
    },
    /// What came back would take the holder of a personal schema over its storage limit: `quota_exceeded`.
    #[error(transparent)]
    OverQuota(#[from] OverQuota),
    /// The store.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for TrashError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e
            && db.code().as_deref() == Some("23505")
        {
            return Self::Conflict(format!(
                "the name is taken by a live row ({}); UNDROP ... AS <a free name>",
                db.constraint().unwrap_or("unique")
            ));
        }
        Self::Store(StoreError::Database(e))
    }
}

/// How many live rows a parent may hold after an undrop. Two undrops into one parent at the same
/// moment may each be counted without the other, so a parent can pass its limit by the rows undropped at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Live catalogs of a workspace.
    pub catalogs: i64,
    /// Live schemas of a catalog.
    pub schemas: i64,
    /// Live objects of a schema.
    pub objects: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            catalogs: 1_000,
            schemas: 10_000,
            objects: 100_000,
        }
    }
}

/// What an undrop brought back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Undropped {
    /// Objects restored with the schema or catalog; 0 for an object.
    pub restored: i64,
    /// Objects dropped with it that stay in the trash, because their own `purge_after` had passed or a `:purge`
    /// ended their period.
    pub expired: i64,
    /// The row's version now.
    pub version: i64,
}

/// What a [`PurgeHook`] is told was deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// A row of `objects`.
    Object,
    /// A row of `schemas`.
    Schema,
    /// A row of `catalogs`.
    Catalog,
}

/// The other rows of a purged or hard-deleted object, deleted in the same transaction (identity's `grants` and
/// `grant_versions`). Called under the object's organization and workspace settings.
pub trait PurgeHook: Send + Sync {
    /// Deletes what belongs to the securable `id` (an object, schema or catalog, by `level`) of workspace
    /// `workspace_id`.
    fn purged<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        level: Level,
        id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
}

/// What a [`FolderPurge`] did with one object's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purged {
    /// Nothing of the object is left in the storage that is Krishiv's to delete: its row may go.
    Done,
    /// Some of its files went and some are left. The row stays, the step commits, and the next one goes on with
    /// it: an object of any size is purged without one long transaction. Only after progress, or the run never
    /// ends.
    More,
    /// Its files cannot be deleted now. The row stays in the trash for the next run, and this one goes on with the
    /// rows behind it.
    Held,
}

/// The folder purge of a dropped object with files: remove the object's folder, and answer [`Purged::Done`] only
/// when nothing is left in it.
pub trait FolderPurge: Send + Sync {
    /// Purges object `object_id`'s folder. `conn` is the purge's transaction, under the settings of the object's
    /// workspace, with the object's row locked. The deletion cannot be rolled back with it, so a repeat for the
    /// same object must be safe. An error ends the whole run and undoes the step: a storage that fails is
    /// [`Purged::Held`] instead.
    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        object_id: Uuid,
    ) -> BoxFuture<'a, Result<Purged, StoreError>>;
}

/// What a run of the purge left in the trash past its time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    /// Objects whose files nothing could delete yet ([`held_for_files`]), those of `workspaces` included.
    pub for_files: i64,
    /// What the install's safety stop holds until an operator releases it ([`stopped`]).
    pub stopped: Option<Stopped>,
    /// The workspaces whose requested purges the safety stop holds ([`held_purges`]).
    pub workspaces: Vec<HeldPurges>,
}

/// Hears what each finished run of the purge holds, nothing included, so it sees a hold end. It is called inside the
/// run's transaction: it must not block.
pub type HeldReport = Arc<dyn Fn(&Held) + Send + Sync>;

/// The trash's drops, undrops and purge, with the hooks and the folder purge registered.
#[derive(Clone, Default)]
pub struct Trash {
    hooks: Vec<Arc<dyn PurgeHook>>,
    folders: Option<Arc<dyn FolderPurge>>,
    held: Option<HeldReport>,
    batch: i64,
    limits: Limits,
}

impl fmt::Debug for Trash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Trash")
            .field("hooks", &self.hooks.len())
            .field("folders", &self.folders.is_some())
            .field("held", &self.held.is_some())
            .field("batch", &self.batch())
            .field("limits", &self.limits)
            .finish()
    }
}

/// `$1` microseconds since the epoch as a `timestamptz`, exactly (no floating point). Every statement here is a
/// `&'static str` built with `concat!`, never with `format!`, so none needs an unchecked-SQL assertion.
macro_rules! at {
    () => {
        "(timestamptz 'epoch' + $1::bigint * interval '1 microsecond')"
    };
}

mod release;
mod request;

pub use release::{Stopped, due_at, release, released_through, stopped};
pub use request::{HeldPurges, PurgeRefused, Purger, Requested, held_purges};

/// A drop's stamp of `$table`'s rows matching `$cond` (`$1` now, `$2` the period in microseconds, `$3` ids, `$4` who
/// dropped them).
macro_rules! stamp_sql {
    ($table:literal, $cond:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET deleted_by = $4, deleted_at = ",
            at!(),
            ", purge_after = ",
            at!(),
            " + $2::bigint * interval '1 microsecond', updated_at = ",
            at!(),
            ", version = version + 1 WHERE ",
            $cond
        )
    };
}

/// An undrop of `$table`'s rows matching `$cond` (`$1` now, `$2` the id).
macro_rules! restore_sql {
    ($table:literal, $cond:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET deleted_at = NULL, deleted_by = NULL, purge_after = NULL, updated_at = ",
            at!(),
            ", version = version + 1 WHERE ",
            $cond
        )
    };
}

/// [`lock_for_undrop`]'s statements for a row of `$table` under `$parents` by `$key`: the parent's id (`$1` now,
/// `$2` the row), the parent's lock (`$1` the parent), the row's lock (`$1` now, `$2` the row, `$3` the parent).
macro_rules! undrop_locks {
    ($table:literal, $key:literal, $parents:literal) => {
        [
            concat!(
                "SELECT ",
                $key,
                " FROM ",
                $table,
                " WHERE id = $2 AND deleted_at IS NOT NULL AND purge_after > ",
                at!()
            ),
            concat!(
                "SELECT deleted_at IS NOT NULL FROM ",
                $parents,
                " WHERE id = $1 FOR SHARE"
            ),
            concat!(
                "SELECT id FROM ",
                $table,
                " WHERE id = $2 AND deleted_at IS NOT NULL AND purge_after > ",
                at!(),
                " AND ",
                $key,
                " = $3 FOR UPDATE"
            ),
        ]
    };
}

/// [`TrashPurge::take`]'s statement for `$table`: the row `$2` while it is still in the trash and due at `$1`, unless
/// another transaction holds it.
macro_rules! take_sql {
    ($table:literal) => {
        concat!(
            "SELECT id FROM ",
            $table,
            " WHERE id = $2 AND deleted_at IS NOT NULL AND purge_after <= ",
            at!(),
            " FOR UPDATE SKIP LOCKED"
        )
    };
}

/// The deleted at of the catalog `$2`, for a catalog undrop's children.
macro_rules! catalog_stamp {
    () => {
        "(SELECT deleted_at FROM catalogs WHERE id = $2)"
    };
}

impl Trash {
    /// The purge's rows per step.
    pub const BATCH: i64 = 100;

    /// With other limits than the default ones.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// With a hook called for every purged or hard-deleted object.
    #[must_use]
    pub fn with_hook(mut self, hook: Arc<dyn PurgeHook>) -> Self {
        self.hooks.push(hook);
        self
    }

    /// With the folder purge; without one, objects with files stay held in the trash.
    #[must_use]
    pub fn with_folder_purge(mut self, folders: Arc<dyn FolderPurge>) -> Self {
        self.folders = Some(folders);
        self
    }

    /// With at most `batch` objects purged per step (at least 1).
    #[must_use]
    pub fn with_batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    fn batch(&self) -> i64 {
        if self.batch == 0 {
            Self::BATCH
        } else {
            self.batch
        }
    }

    /// Tells every hook that the securables `ids` are deleted, in the transaction that deletes them.
    pub(crate) async fn run_hooks(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        ws: Uuid,
        level: Level,
        ids: &[Uuid],
    ) -> Result<(), StoreError> {
        for id in ids {
            for hook in &self.hooks {
                hook.purged(conn, org, ws, level, *id).await?;
            }
        }
        Ok(())
    }

    /// Deletes hard every live object of `schemas` that deletes hard (the hard kinds and external tables),
    /// with their hooks.
    async fn delete_hard_children(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        ws: Uuid,
        schemas: &[Uuid],
    ) -> Result<(), TrashError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT o.id FROM objects o LEFT JOIN tables t \
               ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
             WHERE o.schema_id = ANY($1) AND o.deleted_at IS NULL \
               AND (o.kind = ANY($2) OR (o.kind = 'table' AND NOT t.managed)) \
             ORDER BY o.id FOR UPDATE OF o",
        )
        .bind(schemas)
        .bind(&HARD_KINDS[..])
        .fetch_all(&mut *conn)
        .await?;
        self.run_hooks(conn, org, ws, Level::Object, &ids).await?;
        sqlx::query("DELETE FROM objects WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// `DROP` of a live object, in the caller's transaction of its workspace. A hard kind and an external table
    /// are deleted (their kind row with them); every other kind goes to the trash until `now + period`, or
    /// [`OPEN_EDITION_PERIOD`] for [`FIXED_PERIOD_KINDS`]. `by` is the caller's principal (`deleted_by`), `period` the plan's
    /// (billing's lookup).
    ///
    /// # Errors
    /// [`TrashError::NotFound`] when no live object has this id; the store.
    pub async fn drop_object(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        by: Uuid,
        now: Timestamp,
        period: SignedDuration,
    ) -> Result<(), TrashError> {
        let row: Option<(Uuid, Uuid, String, Option<bool>)> = sqlx::query_as(
            "SELECT o.org_id, o.workspace_id, o.kind, \
                    (SELECT t.managed FROM tables t WHERE t.org_id = o.org_id \
                       AND t.workspace_id = o.workspace_id AND t.object_id = o.id) \
             FROM objects o WHERE o.id = $1 AND o.deleted_at IS NULL FOR UPDATE OF o",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((org, ws, kind, managed)) = row else {
            return Err(TrashError::NotFound);
        };
        if HARD_KINDS.contains(&kind.as_str()) || managed == Some(false) {
            self.run_hooks(conn, org, ws, Level::Object, &[id]).await?;
            sqlx::query("DELETE FROM objects WHERE id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            return Ok(());
        }
        let period = if FIXED_PERIOD_KINDS.contains(&kind.as_str()) {
            OPEN_EDITION_PERIOD
        } else {
            period
        };
        stamp(
            conn,
            stamp_sql!("objects", "id = ANY($3)"),
            &[id],
            by,
            now,
            period,
        )
        .await
    }

    /// `DROP SCHEMA [CASCADE]`, in the caller's transaction of its workspace. Without `cascade` a schema with a
    /// live object is refused; with it every live object is dropped with the schema's `deleted_at` and a
    /// `purge_after` by kind (hard kinds and external tables are deleted). Objects already in the trash keep their
    /// own stamps.
    ///
    /// # Errors
    /// [`TrashError::NotFound`], [`TrashError::NotEmpty`]; the store.
    pub async fn drop_schema(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        cascade: bool,
        by: Uuid,
        now: Timestamp,
        period: SignedDuration,
    ) -> Result<(), TrashError> {
        let row: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((org, ws)) = row else {
            return Err(TrashError::NotFound);
        };
        self.drop_tree(conn, org, ws, &[id], cascade, "schema", by, now, period)
            .await?;
        stamp(
            conn,
            stamp_sql!("schemas", "id = ANY($3)"),
            &[id],
            by,
            now,
            period,
        )
        .await
    }

    /// `DROP CATALOG [CASCADE]`, in the caller's transaction of its workspace: as [`Trash::drop_schema`] one
    /// level up. A foreign catalog is deleted hard with its schemas and objects.
    ///
    /// # Errors
    /// [`TrashError::NotFound`], [`TrashError::NotEmpty`]; the store.
    pub async fn drop_catalog(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        cascade: bool,
        by: Uuid,
        now: Timestamp,
        period: SignedDuration,
    ) -> Result<(), TrashError> {
        let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT org_id, workspace_id, kind FROM catalogs WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((org, ws, kind)) = row else {
            return Err(TrashError::NotFound);
        };
        let live: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM schemas WHERE catalog_id = $1 AND deleted_at IS NULL ORDER BY id FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        if !cascade && !live.is_empty() {
            return Err(TrashError::NotEmpty("catalog"));
        }
        if kind == "foreign" {
            let all: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM schemas WHERE catalog_id = $1 ORDER BY id FOR UPDATE",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
            let objects: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM objects WHERE schema_id = ANY($1) ORDER BY id FOR UPDATE",
            )
            .bind(&all)
            .fetch_all(&mut *conn)
            .await?;
            self.run_hooks(conn, org, ws, Level::Object, &objects)
                .await?;
            self.run_hooks(conn, org, ws, Level::Schema, &all).await?;
            self.run_hooks(conn, org, ws, Level::Catalog, &[id]).await?;
            sqlx::query("DELETE FROM objects WHERE schema_id = ANY($1)")
                .bind(&all)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM schemas WHERE catalog_id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM catalogs WHERE id = $1")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            return Ok(());
        }
        self.drop_tree(conn, org, ws, &live, true, "catalog", by, now, period)
            .await?;
        stamp(
            conn,
            stamp_sql!("schemas", "id = ANY($3)"),
            &live,
            by,
            now,
            period,
        )
        .await?;
        stamp(
            conn,
            stamp_sql!("catalogs", "id = ANY($3)"),
            &[id],
            by,
            now,
            period,
        )
        .await
    }

    /// The objects part of a schema or catalog drop: refuses live objects without `cascade`, deletes the hard
    /// ones and stamps the rest.
    #[expect(
        clippy::too_many_arguments,
        reason = "one private step of the two drops"
    )]
    async fn drop_tree(
        &self,
        conn: &mut PgConnection,
        org: Uuid,
        ws: Uuid,
        schemas: &[Uuid],
        cascade: bool,
        level: &'static str,
        by: Uuid,
        now: Timestamp,
        period: SignedDuration,
    ) -> Result<(), TrashError> {
        if !cascade {
            let any: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM objects WHERE schema_id = ANY($1) AND deleted_at IS NULL)",
            )
            .bind(schemas)
            .fetch_one(&mut *conn)
            .await?;
            if any {
                return Err(TrashError::NotEmpty(level));
            }
            return Ok(());
        }
        // Every live object by id before the first hook takes a lock of its own. The caller holds the schemas, so no
        // object is added after this.
        sqlx::query(
            "SELECT id FROM objects WHERE schema_id = ANY($1) AND deleted_at IS NULL ORDER BY id FOR UPDATE",
        )
        .bind(schemas)
        .execute(&mut *conn)
        .await?;
        self.delete_hard_children(conn, org, ws, schemas).await?;
        // The same `deleted_at` on the whole tree; `purge_after` by kind: the fixed-period kinds first, so the
        // second statement takes only the rest.
        stamp(
            conn,
            stamp_sql!(
                "objects",
                "schema_id = ANY($3) AND deleted_at IS NULL \
                 AND kind IN ('view', 'function', 'metric_view', 'registered_model')"
            ),
            schemas,
            by,
            now,
            OPEN_EDITION_PERIOD,
        )
        .await?;
        stamp(
            conn,
            stamp_sql!("objects", "schema_id = ANY($3) AND deleted_at IS NULL"),
            schemas,
            by,
            now,
            period,
        )
        .await
    }

    /// `UNDROP` of an object in the trash, before its `purge_after`, optionally `AS new_name` (a name the caller
    /// made with [`Name::new`] at [`NameLevel::Object`](crate::NameLevel::Object)). Its rows, grants and version
    /// line come back unchanged but for `deleted_at`, `purge_after` and `version + 1`.
    ///
    /// # Errors
    /// [`TrashError::NotFound`]; [`TrashError::ParentInTrash`]; [`TrashError::Conflict`] when a live object has the
    /// name; [`TrashError::OverLimit`]; the store. The caller rolls back.
    pub async fn undrop_object(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        new_name: Option<&Name>,
        now: Timestamp,
    ) -> Result<Undropped, TrashError> {
        let parent_dropped = lock_for_undrop(
            conn,
            undrop_locks!("objects", "schema_id", "schemas"),
            id,
            now,
        )
        .await?;
        if parent_dropped {
            return Err(TrashError::ParentInTrash("schema"));
        }
        if let Some(name) = new_name {
            sqlx::query("UPDATE objects SET name = $1, name_key = $2 WHERE id = $3")
                .bind(&name.name)
                .bind(&name.key)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        let version = restore_root(
            conn,
            restore_sql!("objects", "id = $2 RETURNING version"),
            id,
            now,
        )
        .await?;
        within(
            conn,
            "SELECT count(*) FROM objects WHERE deleted_at IS NULL \
             AND schema_id = (SELECT schema_id FROM objects WHERE id = $1)",
            id,
            ("schema", "objects", self.limits.objects),
        )
        .await?;
        Ok(Undropped {
            restored: 0,
            expired: 0,
            version,
        })
    }

    /// `UNDROP SCHEMA`: the schema and the objects dropped **with** it (its own `deleted_at`); objects dropped
    /// before it stay in the trash.
    ///
    /// # Errors
    /// [`TrashError::NotFound`]; [`TrashError::ParentInTrash`]; [`TrashError::Conflict`] when a live schema has the
    /// name; [`TrashError::OverLimit`]; [`TrashError::OverQuota`]; the store. The caller rolls back.
    pub async fn undrop_schema(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        new_name: Option<&Name>,
        now: Timestamp,
    ) -> Result<Undropped, TrashError> {
        let parent_dropped = lock_for_undrop(
            conn,
            undrop_locks!("schemas", "catalog_id", "catalogs"),
            id,
            now,
        )
        .await?;
        if parent_dropped {
            return Err(TrashError::ParentInTrash("catalog"));
        }
        if let Some(name) = new_name {
            sqlx::query("UPDATE schemas SET name = $1, name_key = $2 WHERE id = $3")
                .bind(&name.name)
                .bind(&name.key)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        lock_trashed_objects(conn, &[id]).await?;
        let restored = restore(
            conn,
            restore_sql!(
                "objects",
                "schema_id = $2 AND deleted_at = (SELECT deleted_at FROM schemas WHERE id = $2) \
                 AND purge_after > (timestamptz 'epoch' + $1::bigint * interval '1 microsecond')"
            ),
            id,
            now,
        )
        .await?;
        let expired = sqlx::query_scalar(
            "SELECT count(*) FROM objects WHERE schema_id = $1 \
             AND deleted_at = (SELECT deleted_at FROM schemas WHERE id = $1)",
        )
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
        let version = restore_root(
            conn,
            restore_sql!("schemas", "id = $2 RETURNING version"),
            id,
            now,
        )
        .await?;
        within(
            conn,
            "SELECT count(*) FROM schemas WHERE deleted_at IS NULL \
             AND catalog_id = (SELECT catalog_id FROM schemas WHERE id = $1)",
            id,
            ("catalog", "schemas", self.limits.schemas),
        )
        .await?;
        quota::admit_restored(conn, &[id]).await??;
        Ok(Undropped {
            restored,
            expired,
            version,
        })
    }

    /// `UNDROP CATALOG`: the catalog, the schemas dropped with it and their objects dropped with it. A schema of it
    /// that was purged on its own meanwhile ([`Trash::request_purge`]) or whose period ended stays in the trash with its
    /// objects.
    ///
    /// # Errors
    /// [`TrashError::NotFound`]; [`TrashError::Conflict`] when a live catalog has the name or the role;
    /// [`TrashError::OverLimit`]; [`TrashError::OverQuota`]; the store. The caller rolls back.
    pub async fn undrop_catalog(
        &self,
        conn: &mut PgConnection,
        id: Uuid,
        new_name: Option<&Name>,
        now: Timestamp,
    ) -> Result<Undropped, TrashError> {
        let found: Option<Uuid> = sqlx::query_scalar(concat!(
            "SELECT id FROM catalogs WHERE id = $2 AND deleted_at IS NOT NULL AND purge_after > ",
            at!(),
            " FOR UPDATE"
        ))
        .bind(now.as_microsecond())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        if found.is_none() {
            return Err(TrashError::NotFound);
        }
        if let Some(name) = new_name {
            sqlx::query("UPDATE catalogs SET name = $1, name_key = $2 WHERE id = $3")
                .bind(&name.name)
                .bind(&name.key)
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
        let schemas: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM schemas WHERE catalog_id = $1 AND deleted_at IS NOT NULL ORDER BY id FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        lock_trashed_objects(conn, &schemas).await?;
        let restored = restore(
            conn,
            concat!(
                "UPDATE objects SET deleted_at = NULL, deleted_by = NULL, purge_after = NULL, updated_at = ",
                at!(),
                ", version = version + 1 WHERE deleted_at = ",
                catalog_stamp!(),
                " AND purge_after > ",
                at!(),
                " AND schema_id IN (SELECT id FROM schemas WHERE catalog_id = $2 AND deleted_at = ",
                catalog_stamp!(),
                " AND purge_after > ",
                at!(),
                ")"
            ),
            id,
            now,
        )
        .await?;
        restore(
            conn,
            concat!(
                "UPDATE schemas SET deleted_at = NULL, deleted_by = NULL, purge_after = NULL, updated_at = ",
                at!(),
                ", version = version + 1 WHERE catalog_id = $2 AND deleted_at = ",
                catalog_stamp!(),
                " AND purge_after > ",
                at!()
            ),
            id,
            now,
        )
        .await?;
        let expired = sqlx::query_scalar(
            "SELECT count(*) FROM objects WHERE schema_id = ANY($2) \
             AND deleted_at = (SELECT deleted_at FROM catalogs WHERE id = $1)",
        )
        .bind(id)
        .bind(&schemas)
        .fetch_one(&mut *conn)
        .await?;
        let version = restore_root(
            conn,
            restore_sql!("catalogs", "id = $2 RETURNING version"),
            id,
            now,
        )
        .await?;
        within(
            conn,
            "SELECT count(*) FROM catalogs WHERE deleted_at IS NULL \
             AND workspace_id = (SELECT workspace_id FROM catalogs WHERE id = $1)",
            id,
            ("workspace", "catalogs", self.limits.catalogs),
        )
        .await?;
        // A schema of the list that stayed in the trash is not counted.
        quota::admit_restored(conn, &schemas).await??;
        Ok(Undropped {
            restored,
            expired,
            version,
        })
    }

    /// Tells `report` at the end of every run of the purge what the run left held.
    #[must_use]
    pub fn with_held_report(mut self, report: HeldReport) -> Self {
        self.held = Some(report);
        self
    }

    /// The housekeeping work of this trash.
    #[must_use]
    pub fn purge_work(&self) -> TrashPurge {
        TrashPurge {
            trash: self.clone(),
        }
    }
}

fn micros(d: SignedDuration) -> Result<i64, TrashError> {
    i64::try_from(d.as_micros())
        .map_err(|_| TrashError::Store(StoreError::Refused("trash: period overflows".into())))
}

/// Takes the locks of an undrop of `id`, from the top: finds its parent without a lock, locks the parent
/// (`FOR SHARE`), then the row itself, still in the trash, before its `purge_after` and under the same parent.
/// Answers whether the parent is in the trash. `sql` is [`undrop_locks!`]'s.
async fn lock_for_undrop(
    conn: &mut PgConnection,
    [find, parent, lock]: [&'static str; 3],
    id: Uuid,
    now: Timestamp,
) -> Result<bool, TrashError> {
    let parent_id: Uuid = sqlx::query_scalar(find)
        .bind(now.as_microsecond())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(TrashError::NotFound)?;
    let parent_dropped: bool = sqlx::query_scalar(parent)
        .bind(parent_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(TrashError::NotFound)?;
    sqlx::query_scalar::<_, Uuid>(lock)
        .bind(now.as_microsecond())
        .bind(id)
        .bind(parent_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(TrashError::NotFound)?;
    Ok(parent_dropped)
}

/// Locks the objects in the trash of `schemas`, by id, before an undrop restores those dropped with their schema.
async fn lock_trashed_objects(conn: &mut PgConnection, schemas: &[Uuid]) -> Result<(), TrashError> {
    sqlx::query(
        "SELECT id FROM objects WHERE schema_id = ANY($1) AND deleted_at IS NOT NULL ORDER BY id FOR UPDATE",
    )
    .bind(schemas)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Runs a [`stamp_sql!`] statement (`$3` = `ids`): one `deleted_at` and `purge_after` for every row it takes.
async fn stamp(
    conn: &mut PgConnection,
    sql: &'static str,
    ids: &[Uuid],
    by: Uuid,
    now: Timestamp,
    period: SignedDuration,
) -> Result<(), TrashError> {
    sqlx::query(sql)
        .bind(now.as_microsecond())
        .bind(micros(period)?)
        .bind(ids)
        .bind(by)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Runs a [`restore_sql!`] statement (`$2` = `id`), taking its rows out of the trash, and answers how many. A live row with the name
/// answers `23505`, a [`TrashError::Conflict`]: the caller's transaction is then aborted and rolls back.
async fn restore(
    conn: &mut PgConnection,
    sql: &'static str,
    id: Uuid,
    now: Timestamp,
) -> Result<i64, TrashError> {
    let done = sqlx::query(sql)
        .bind(now.as_microsecond())
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(i64::try_from(done.rows_affected()).unwrap_or(i64::MAX))
}

/// As [`restore`], for the one row the undrop names, which the caller has locked; answers its version. `sql` ends with
/// `RETURNING version`.
async fn restore_root(
    conn: &mut PgConnection,
    sql: &'static str,
    id: Uuid,
    now: Timestamp,
) -> Result<i64, TrashError> {
    sqlx::query_scalar(sql)
        .bind(now.as_microsecond())
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(TrashError::NotFound)
}

/// Refuses an undrop after which `count` (of `$1` = `id`) is over the limit of `(parent, what, limit)`.
async fn within(
    conn: &mut PgConnection,
    count: &'static str,
    id: Uuid,
    (parent, what, limit): (&'static str, &'static str, i64),
) -> Result<(), TrashError> {
    let live: i64 = sqlx::query_scalar(count).bind(id).fetch_one(conn).await?;
    if live > limit {
        return Err(TrashError::OverLimit {
            parent,
            what,
            limit,
        });
    }
    Ok(())
}

/// How many objects past their `purge_after` wait for a [`FolderPurge`] to remove their files (reported on
/// the trash page and by `krishiv doctor`). A row counts from its `purge_after`, when it stops being undroppable, so
/// also in the [`PURGE_MARGIN`] before the purge would take it. Counts what `conn`'s settings show: run it as the
/// cross-organization role for the whole install.
///
/// # Errors
/// The store.
pub async fn held_for_files(conn: &mut PgConnection, now: Timestamp) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT count(*) FROM objects WHERE deleted_at IS NOT NULL AND purge_after <= ",
        at!(),
        " AND NOT kind = ANY($2)"
    ))
    .bind(now.as_microsecond())
    .bind(&ROWS_ONLY_KINDS[..])
    .fetch_one(conn)
    .await?)
}

/// The purge of the trash, housekeeping work `catalog.trash_purge`, every 15 minutes in batches.
#[derive(Debug, Clone)]
pub struct TrashPurge {
    trash: Trash,
}

impl TrashPurge {
    /// Sets (or with `None` clears) the organization and workspace whose rows the next statements write.
    async fn settings(tx: &mut CrossOrgTx, at: Option<(Uuid, Uuid)>) -> Result<(), StoreError> {
        let (org, ws) = at.map_or((String::new(), String::new()), |(o, w)| {
            (o.to_string(), w.to_string())
        });
        sqlx::query(
            "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Deletes the due schemas with no object left, then the due catalogs with no schema left (at most a batch
    /// of each per run; the rest go in the next run).
    async fn parents(&self, tx: &mut CrossOrgTx, due: Timestamp) -> Result<(), StoreError> {
        macro_rules! due_sql {
            ($table:literal, $child:literal, $key:literal) => {
                concat!(
                    "SELECT p.org_id, p.workspace_id, p.id FROM ",
                    $table,
                    " p \
                     WHERE p.deleted_at IS NOT NULL AND p.purge_after <= ",
                    at!(),
                    " AND NOT EXISTS (SELECT 1 FROM ",
                    $child,
                    " c WHERE c.org_id = p.org_id \
                     AND c.workspace_id = p.workspace_id AND c.",
                    $key,
                    " = p.id) \
                     ORDER BY p.purge_after, p.id LIMIT $2"
                )
            };
        }
        for (due_sql, take_sql, delete_sql, level) in [
            (
                due_sql!("schemas", "objects", "schema_id"),
                take_sql!("schemas"),
                "DELETE FROM schemas WHERE id = $1 AND deleted_at IS NOT NULL",
                Level::Schema,
            ),
            (
                due_sql!("catalogs", "schemas", "catalog_id"),
                take_sql!("catalogs"),
                "DELETE FROM catalogs WHERE id = $1 AND deleted_at IS NOT NULL",
                Level::Catalog,
            ),
        ] {
            let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(due_sql)
                .bind(due.as_microsecond())
                .bind(self.trash.batch())
                .fetch_all(&mut **tx)
                .await?;
            for (org, ws, id) in rows {
                Self::settings(tx, Some((org, ws))).await?;
                if Self::on_hold(tx, org, ws).await? || !Self::take(tx, take_sql, id, due).await? {
                    continue;
                }
                self.trash.run_hooks(tx, org, ws, level, &[id]).await?;
                Self::delete_one(tx, delete_sql, org, id).await?;
            }
            Self::settings(tx, None).await?;
        }
        Ok(())
    }

    /// Whether the workspace is deleted and its organization has a legal hold, which then holds all of it (the workspace
    /// purge, which put its objects here, checks the same). The lock that a new hold waits for is kept to the end of
    /// the step, so no file goes after a hold is in place. Under the workspace's settings.
    async fn on_hold(tx: &mut CrossOrgTx, org: Uuid, ws: Uuid) -> Result<bool, StoreError> {
        share_holds(tx, &org.to_string()).await?;
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'deleting') \
                AND EXISTS (SELECT 1 FROM legal_holds WHERE org_id = $1 AND lifted_at IS NULL)",
        )
        .bind(org)
        .bind(ws)
        .fetch_one(&mut **tx)
        .await?)
    }

    /// Locks the row `id` of [`take_sql!`]'s table under the settings already made, and answers whether the purge has
    /// it: `false` when it is no longer in the trash and due, or when another transaction holds it (a later run takes
    /// it). It never waits; the hooks that follow it can (module doc). `FOR UPDATE` needs the cross-organization role's
    /// `UPDATE (updated_at)` grant on the three tables.
    async fn take(
        tx: &mut CrossOrgTx,
        sql: &'static str,
        id: Uuid,
        due: Timestamp,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar::<_, Uuid>(sql)
            .bind(due.as_microsecond())
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .is_some())
    }

    /// Deletes one row in the trash under the settings already made. A policy or grant that refuses the delete
    /// fails the step (it rolls back) rather than leaving a row the next step would take again.
    async fn delete_one(
        tx: &mut CrossOrgTx,
        sql: &'static str,
        org: Uuid,
        id: Uuid,
    ) -> Result<(), StoreError> {
        let gone = sqlx::query(sql)
            .bind(id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if gone != 1 {
            return Err(StoreError::Refused(format!(
                "trash purge: `{sql}` deleted no row {id} of organization {org}"
            )));
        }
        Ok(())
    }
}

impl Work for TrashPurge {
    fn name(&self) -> &'static str {
        "catalog.trash_purge"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(15)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let due = due_at(now)?;
            let with_files = self.trash.folders.is_some();
            let mut held: Vec<Uuid> = Vec::new();
            // Under the install's safety stop, the time up to which a release allows the purge all the same. The rest
            // waits; rows-only kinds and requested purges go on.
            let mut stop: Option<Stopped> = None;
            let mut allowed: Option<i64> = None;
            if with_files {
                stop = stopped(tx, due).await?;
                if stop.is_some() {
                    let released = released_through(tx).await?;
                    allowed = Some(released.map_or(i64::MIN, Timestamp::as_microsecond));
                }
                held.extend(held_purges(tx).await?.iter().map(|h| h.workspace_id));
            }
            // Keyset over `(purge_after, id)`: a run moves past the rows a folder purge holds, so held rows at the
            // front never starve the due rows behind them. Without a folder purge only rows-only kinds are due.
            let mut after: Option<(i64, Uuid)> = None;
            let mut deleted: i64 = 0;
            let mut holds: HashMap<(Uuid, Uuid), bool> = HashMap::new();
            let started = Instant::now();
            loop {
                let (after_at, after_id) = after.unzip();
                let rows: Vec<(Uuid, Uuid, Uuid, String, i64)> = sqlx::query_as(concat!(
                    "SELECT org_id, workspace_id, id, kind, \
                            (extract(epoch FROM purge_after) * 1000000)::bigint \
                     FROM objects WHERE deleted_at IS NOT NULL AND purge_after <= ",
                    at!(),
                    " AND ($2 OR kind = ANY($3)) \
                     AND (purge_requested_at IS NULL OR kind = ANY($3) OR NOT workspace_id = ANY($7)) \
                     AND ($8::bigint IS NULL OR purge_requested_at IS NOT NULL OR kind = ANY($3) \
                          OR (extract(epoch FROM purge_after) * 1000000)::bigint <= $8) \
                     AND ($5::bigint IS NULL OR (purge_after, id) > \
                          (timestamptz 'epoch' + $5::bigint * interval '1 microsecond', $6::uuid)) \
                     ORDER BY purge_after, id LIMIT $4"
                ))
                .bind(due.as_microsecond())
                .bind(with_files)
                .bind(&ROWS_ONLY_KINDS[..])
                .bind(self.trash.batch())
                .bind(after_at)
                .bind(after_id)
                .bind(&held)
                .bind(allowed)
                .fetch_all(&mut **tx)
                .await?;
                let full = i64::try_from(rows.len()).unwrap_or(i64::MAX) >= self.trash.batch();
                for (org, ws, id, kind, at) in &rows {
                    let (org, ws, id) = (*org, *ws, *id);
                    after = Some((*at, id));
                    Self::settings(tx, Some((org, ws))).await?;
                    let on_hold = if let Some(known) = holds.get(&(org, ws)) {
                        *known
                    } else {
                        let on_hold = Self::on_hold(tx, org, ws).await?;
                        holds.insert((org, ws), on_hold);
                        on_hold
                    };
                    if on_hold {
                        continue;
                    }
                    // Take the row and check it is still due under its holder's settings before any file or grant
                    // goes: an `UNDROP` on another node (another clock) may have restored it since the read. The
                    // lock holds to commit, so an undrop waits for this step's outcome.
                    if !Self::take(tx, take_sql!("objects"), id, due).await? {
                        continue;
                    }
                    if !ROWS_ONLY_KINDS.contains(&kind.as_str()) {
                        let Some(folders) = &self.trash.folders else {
                            continue;
                        };
                        match folders.purge(tx, org, ws, id).await? {
                            Purged::Done => {}
                            Purged::Held => continue,
                            Purged::More => {
                                Self::settings(tx, None).await?;
                                return Ok(Step::More);
                            }
                        }
                    }
                    self.trash
                        .run_hooks(tx, org, ws, Level::Object, &[id])
                        .await?;
                    Self::delete_one(
                        tx,
                        "DELETE FROM objects WHERE id = $1 AND deleted_at IS NOT NULL",
                        org,
                        id,
                    )
                    .await?;
                    deleted += 1;
                    // Files take time: a step that deleted some commits what it has rather than hold its locks
                    // for a whole batch.
                    if started.elapsed() >= STEP_TIME {
                        Self::settings(tx, None).await?;
                        return Ok(Step::More);
                    }
                }
                Self::settings(tx, None).await?;
                if !full {
                    break;
                }
                if deleted >= self.trash.batch() {
                    return Ok(Step::More);
                }
            }
            self.parents(tx, due).await?;
            if let Some(report) = &self.trash.held {
                report(&Held {
                    for_files: held_for_files(tx, due).await?,
                    stopped: stop,
                    workspaces: held_purges(tx).await?,
                });
            }
            Ok(Step::Done)
        })
    }
}
