// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Managed storage and the Iceberg commit path over it (J6-E1): [`StorageRoot`], the `KRISHIV_STORAGE_ROOT`
//! setting, and `ManagedCommits`, the catalog's [`Commits`] over a folder (key mode `none`) or the install's object
//! store (the private `store` module).
//!
//! **The root.** A `file://` folder with an absolute path (`file:///var/lib/krishiv/lake/`), checked at start
//! ([`StorageRoot::prepare`]): made `0700` when absent, refused when it is a symbolic link or not a folder. Or
//! `s3://<bucket>[/<prefix>]/`, a place in the bucket of the install's object store ([`crate::object_store`]); any
//! other bucket is refused at start ([`StorageRoot::check_store`]). A new table of a workspace goes under
//! `<root>o/<org>/w/<ws>/c/<catalog>/t/<table>/` ([`Commits::managed_root`] is the root; the catalog's store appends
//! the rest).
//!
//! **The files.** Every address a commit reads or writes must lie under the root *and* under the table's own
//! location (step 5 checked the second already; this is the store's own check, so a table whose location is not
//! under the root reads and writes nothing here). A folder store opens every component below the root with
//! `O_NOFOLLOW`, so a symbolic link a compute planted under the root fails the call. A write is create-only.
//!
//! **The keys.** A client outside the install gets a storage key for one table ([`TableKeys`]) when the install cuts
//! keys (key mode `sts`) and its store has an address people reach. The key opens the table's own folder, and only
//! when that folder is in the workspace the table is asked for in; any other table gets none.
//!
//! **The recheck** ([`Recheck::flags`]) is one statement over rows locked `FOR SHARE`: the caller is suspended when
//! its principal is gone or not `active`, or its organization is `suspended`; the workspace is frozen
//! (`offboarding`) when the organization is `deleting`; a schema is frozen when it is the personal schema of a
//! principal who is not `active` (offboarding's freeze). `unpaid` is the cloud's (MS6) and never set here. A bearer
//! caller's token ([`CallerToken`](krishiv_platform_api::CallerToken)) is rechecked in the same statement, its row locked `FOR KEY SHARE`, once,
//! before the commit writes: a token revoked or expired by then refuses the commit (`token_revoked`,
//! `TokenRevoked`), so a revocation that commits first is never followed by a swap under the token. A token that
//! expires after the check does not stop the commit.
//!
//! **The facts** are the open edition's: no quota, no time-travel floor, no sync or pipeline owner, no policy
//! columns, and every writer through REST is [`Writer::Client`]. The tracking lease is never held (no tracking
//! service runs).

use std::fmt;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod store;

use krishiv_platform_catalog::iceberg::commit::admission::{AdmissionFlags, FreezeReason};
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::keys::{KeyAsk, KeyError, KeyFuture, TableKeys};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::samples::bundle::ObjectWrites;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{BACKUPS_FOLDER, Prefix, StorageError};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::PlatformId as _;
use uuid::Uuid;

use self::store::{Backend, ClientKey, Write};
use crate::object_store::{BUCKET, ObjectStoreConfig, URL};
use crate::serve::ServeError;

/// The managed storage root's variable: a `file://` folder or an `s3://` place. Unset or empty: no managed storage, and the
/// commit path refuses every commit.
pub const STORAGE_ROOT: &str = "KRISHIV_STORAGE_ROOT";

/// The managed storage root: a folder, as `file:///<absolute path>/`, or a place in the object store's bucket, as
/// `s3://<bucket>[/<prefix>]/`.
#[derive(Clone, PartialEq, Eq)]
pub struct StorageRoot {
    /// The root as an address, ending in `/`.
    url: String,
    place: RootPlace,
}

/// Where a root is.
#[derive(Clone, PartialEq, Eq)]
enum RootPlace {
    Folder(PathBuf),
    Bucket {
        bucket: String,
        /// Ends in `/`, or is empty for the bucket's top.
        prefix: String,
    },
}

impl fmt::Debug for StorageRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url)
    }
}

impl StorageRoot {
    /// Reads a root address: `file://` and an absolute path with no empty, `.` or `..` segment and no `%`, `?` or
    /// `#` (the commit path compares literal keys, so the root is one literal folder), nor `,`, `<` or `>` (a
    /// member's `allowedRoots` names a folder under it). Or `s3://`, a bucket and a prefix whose segments hold only
    /// ASCII letters, digits, `-`, `_` and `.`, so the address reads the same percent-encoded. A final `/` is added.
    ///
    /// # Errors
    /// What is wrong with the address, never the address itself (it may carry credentials).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let lower = raw.to_ascii_lowercase();
        if ["s3a://", "s3n://"]
            .iter()
            .any(|scheme| lower.starts_with(scheme))
        {
            return Err("give the object store's place as `s3://<bucket>/<prefix>/`".to_owned());
        }
        if let Some(place) = raw.strip_prefix("s3://") {
            return Self::parse_bucket(place);
        }
        let Some(path) = raw.strip_prefix("file://") else {
            return Err(
                "neither a `file://` folder (`file:///var/lib/krishiv/lake/`) nor an `s3://<bucket>/<prefix>/` place"
                    .to_owned(),
            );
        };
        if !path.starts_with('/') {
            return Err("the folder must be an absolute path".to_owned());
        }
        if path.chars().any(char::is_control) {
            return Err("the folder may not hold a control character".to_owned());
        }
        if path.contains(['%', '?', '#', '\\']) {
            return Err("the folder may not hold `%`, `?`, `#` or `\\`".to_owned());
        }
        // A member's `krishiv.io.local.allowedRoots` names a folder under the root: `,` separates that list, and a
        // compute backend replaces a stand-in (`<member-token>`, `<compute-internal-url>`) in an engine setting.
        if path.contains([',', '<', '>']) {
            return Err(
                "the folder may not hold `,`, `<` or `>` (a member's allowed roots name it)"
                    .to_owned(),
            );
        }
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("the root may not be `/` itself".to_owned());
        }
        if trimmed[1..]
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err("the folder may not hold an empty, `.` or `..` segment".to_owned());
        }
        Ok(Self {
            url: format!("file://{trimmed}/"),
            place: RootPlace::Folder(PathBuf::from(trimmed)),
        })
    }

    /// `<bucket>[/<prefix>][/]`.
    fn parse_bucket(place: &str) -> Result<Self, String> {
        let (bucket, prefix) = place.split_once('/').unwrap_or((place, ""));
        if !is_bucket(bucket) {
            return Err(
                "the bucket is not 3 to 63 lower-case letters, digits, `-` or `.`".to_owned(),
            );
        }
        let given = prefix;
        let prefix = given.strip_suffix('/').unwrap_or(given);
        // The volumes' files lie under `o/` at the bucket's top.
        if prefix.split('/').next() == Some("o") {
            return Err(
                "the prefix may not start with `o/`, where the volumes' files are".to_owned(),
            );
        }
        if prefix.split('/').next() == Some(BACKUPS_FOLDER) {
            return Err(format!(
                "the prefix may not start with `{BACKUPS_FOLDER}/`, where the backups are"
            ));
        }
        let plain = |segment: &str| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        };
        if !given.is_empty() && !prefix.split('/').all(plain) {
            return Err(
                "a part of the prefix may hold only letters, digits, `-`, `_` and `.`, and is not empty, `.` or `..`"
                    .to_owned(),
            );
        }
        let prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        Ok(Self {
            url: format!("s3://{bucket}/{prefix}"),
            place: RootPlace::Bucket {
                bucket: bucket.to_owned(),
                prefix,
            },
        })
    }

    /// The root as an address, ending in `/`.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The folder; `None` for a place in a bucket.
    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        match &self.place {
            RootPlace::Folder(folder) => Some(folder),
            RootPlace::Bucket { .. } => None,
        }
    }

    /// The prefix in the object store's bucket, ending in `/` or empty; `None` for a folder.
    #[must_use]
    pub fn bucket_prefix(&self) -> Option<&str> {
        match &self.place {
            RootPlace::Folder(_) => None,
            RootPlace::Bucket { prefix, .. } => Some(prefix),
        }
    }

    /// Checks that a root in a bucket lies in the bucket of the install's object store, whose address and key it
    /// is reached with. A folder needs no object store.
    ///
    /// # Errors
    /// What is missing or does not match.
    pub fn check_store(&self, object_store: Option<&ObjectStoreConfig>) -> Result<(), String> {
        let RootPlace::Bucket { bucket, .. } = &self.place else {
            return Ok(());
        };
        match object_store {
            None => Err(format!(
                "an `s3://` root needs the install's object store: set {URL}, {BUCKET} and its credentials file"
            )),
            Some(config) if config.bucket != *bucket => Err(format!(
                "the root's bucket is not the object store's ({BUCKET})"
            )),
            Some(_) => Ok(()),
        }
    }

    /// Makes the folder (`0700`, its parents as the umask gives) when it is absent; refuses one that is a
    /// symbolic link, not a folder, or open to its group or other users (any of `0o077`). A place in a bucket needs
    /// nothing made: `Ok`.
    ///
    /// # Errors
    /// What is wrong, naming the folder.
    pub fn prepare(&self) -> Result<(), String> {
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        let name = folder.display();
        match std::fs::symlink_metadata(folder) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(folder)
                    .map_err(|e| format!("{name}: not made: {e}"))?;
                // `recursive` applies the mode before the umask; the root itself is `0700` whatever the umask.
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("{name}: mode not set: {e}"))?;
            }
            Err(e) => return Err(format!("{name}: {e}")),
        }
        let meta = std::fs::symlink_metadata(folder).map_err(|e| format!("{name}: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("{name} is a symbolic link; give the folder itself"));
        }
        if !meta.is_dir() {
            return Err(format!("{name} is not a folder"));
        }
        // Key mode `none`: the folder's mode is all that keeps other local users out of the lake.
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{name} has mode {mode:04o}; other users may reach the tables: `chmod 700` it"
            ));
        }
        // An owner-only mode is not enough: a folder of another owner, or `0000`, would pass and fail the first write.
        rustix::fs::access(
            folder,
            rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
        )
        .map_err(|e| format!("{name}: this service cannot write and search it ({e})"))?;
        Ok(())
    }
}

/// Whether `name` may be a bucket (also `KRISHIV_OBJECT_STORE_BUCKET`'s rule).
pub(crate) fn is_bucket(name: &str) -> bool {
    (3..=63).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.'))
}

/// The catalog's commit path over the managed storage.
#[derive(Clone)]
pub(crate) struct ManagedCommits {
    root: Arc<Managed>,
}

struct Managed {
    url: String,
    backend: Backend,
}

impl fmt::Debug for ManagedCommits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedCommits")
            .field("root", &self.root.url)
            .finish_non_exhaustive()
    }
}

impl ManagedCommits {
    /// The commit path over `root` (already [`StorageRoot::prepare`]d): its folder, or its place in
    /// `object_store`. On a store with key mode `sts` it also starts the probe of the tables' keys.
    ///
    /// # Errors
    /// [`ServeError::Config`] when [`StorageRoot::check_store`] refuses, or the object store's settings are.
    pub(crate) fn open(
        root: &StorageRoot,
        object_store: Option<&ObjectStoreConfig>,
        console_url: &str,
        store: &Store,
    ) -> Result<Self, ServeError> {
        let refused = |e: String| ServeError::Config(format!("{STORAGE_ROOT}: {e}"));
        root.check_store(object_store).map_err(refused)?;
        let backend = match (&root.place, object_store) {
            (RootPlace::Folder(folder), _) => Backend::Folder(FolderBackend::new(folder)),
            (RootPlace::Bucket { prefix, .. }, Some(config)) => {
                Backend::in_bucket(config, prefix, console_url, store)?
            }
            (RootPlace::Bucket { .. }, None) => {
                return Err(refused("no object store is set".to_owned()));
            }
        };
        Ok(Self::over(root, backend))
    }

    /// The commit path over `backend`, which holds `root`.
    pub(crate) fn over(root: &StorageRoot, backend: Backend) -> Self {
        Self {
            root: Arc::new(Managed {
                url: root.url.clone(),
                backend,
            }),
        }
    }

    /// Whether the managed storage answers: a look for one key that is not there.
    pub(crate) async fn answers(&self) -> Result<(), StorageError> {
        self.root.backend.answers().await
    }
}

impl Commits for ManagedCommits {
    fn recheck(&self, org_id: Uuid, by: &Committer) -> Arc<dyn Recheck> {
        Arc::new(ManagedRecheck { org_id, by: *by })
    }

    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async {
            Ok(CommitFacts {
                facts: TableFacts::default(),
                writer: Writer::Client,
            })
        })
    }

    fn files(&self, org_id: Uuid, by: &Committer, table: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(TableFolder::new(Arc::clone(&self.root), org_id, by, table))
    }

    /// The one root of every workspace: the catalog's store appends `o/<org>/w/<ws>/c/<catalog>/t/<table>`.
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        self.root.url.clone()
    }

    fn keys(&self) -> Option<&dyn TableKeys> {
        Some(self)
    }
}

impl TableKeys for ManagedCommits {
    fn offers(&self, org_id: Uuid, table: &TableRow) -> bool {
        self.root.backend.place().is_some() && key_folder(&self.root, org_id, table).is_some()
    }

    fn cut<'a>(&'a self, ask: KeyAsk<'a>) -> KeyFuture<'a> {
        Box::pin(async move {
            // A table whose files are not in its own workspace's folder gets no key, whatever its row says.
            let Some((folder, _)) = key_folder(&self.root, ask.org_id, ask.table)
                .filter(|(_, workspace_id)| *workspace_id == ask.workspace_id)
            else {
                return Ok(None);
            };
            let folder = Prefix::folder(&folder).map_err(|_| KeyError::Refused)?;
            self.root.backend.cut(ClientKey { ask, folder }).await
        })
    }
}

/// The flags of one committer, read in the commit's transaction.
#[derive(Debug, Clone, Copy)]
struct ManagedRecheck {
    org_id: Uuid,
    by: Committer,
}

/// One statement: the caller's principal and organization locked `FOR SHARE` (no row: the principal is gone), and
/// whether any of the schemas is the personal schema of a principal who is not `active`. Every owner of a named
/// personal schema is locked whatever its state (`owners`, read whole by `bool_or`, so `EXISTS` stopping at the
/// first row cannot leave one unlocked): a deactivation that comes later waits for the commit. `schema_frozen` is
/// read only from the schemas the commit names (`$3`). For a token (`$4`, null for a session) whether it is gone
/// (revoked: the revoke deletes its row) or past its `expires_at`; a live
/// token row is locked `FOR KEY SHARE`, so a revoke's `DELETE` waits for the commit to end while the layer's
/// `last_used_at` touch of another request does not (the principal and owner locks stay `FOR SHARE`: `state` is not
/// a key column).
const FLAGS: &str = "\
WITH owners AS MATERIALIZED (SELECT q.state FROM schemas s \
       JOIN principals q ON q.org_id = s.org_id AND q.id = s.personal_of \
       WHERE s.org_id = $1 AND s.id = ANY($3) ORDER BY q.id FOR SHARE OF q) \
SELECT p.state AS principal_state, o.state AS org_state, \
       $4::uuid IS NOT NULL AND NOT EXISTS (SELECT 1 FROM api_tokens t \
               WHERE t.org_id = $1 AND t.id = $4 AND t.principal_id = $2 \
                 AND (t.expires_at IS NULL OR t.expires_at > clock_timestamp()) FOR KEY SHARE OF t) AS token_revoked, \
       (SELECT coalesce(bool_or(state <> 'active'), false) FROM owners) AS schema_frozen \
FROM principals p JOIN organizations o ON o.id = p.org_id \
WHERE p.org_id = $1 AND p.id = $2 \
FOR SHARE OF p, o";

/// [`FLAGS`] for the platform's own work: no principal and no token, the same freezes.
const WORK_FLAGS: &str = "\
WITH owners AS MATERIALIZED (SELECT q.state FROM schemas s \
       JOIN principals q ON q.org_id = s.org_id AND q.id = s.personal_of \
       WHERE s.org_id = $1 AND s.id = ANY($2) ORDER BY q.id FOR SHARE OF q) \
SELECT 'active' AS principal_state, o.state AS org_state, false AS token_revoked, \
       (SELECT coalesce(bool_or(state <> 'active'), false) FROM owners) AS schema_frozen \
FROM organizations o WHERE o.id = $1 \
FOR SHARE OF o";

impl Recheck for ManagedRecheck {
    fn flags<'a>(
        &'a self,
        conn: &'a mut sqlx::PgConnection,
        schemas: &'a [Uuid],
    ) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async move {
            let query = match self.by {
                Committer::Caller { principal, token } => sqlx::query_as(FLAGS)
                    .bind(self.org_id)
                    .bind(principal)
                    .bind(schemas)
                    .bind(token.map(|t| t.0.as_uuid())),
                Committer::Work(_) => sqlx::query_as(WORK_FLAGS).bind(self.org_id).bind(schemas),
            };
            let row: Option<(String, String, bool, bool)> = query.fetch_optional(conn).await?;
            let Some((principal, org, token_revoked, schema_frozen)) = row else {
                return Ok(AdmissionFlags {
                    caller_suspended: true,
                    ..AdmissionFlags::default()
                });
            };
            Ok(AdmissionFlags {
                token_revoked,
                caller_suspended: principal != "active" || org == "suspended",
                workspace_frozen: (org == "deleting").then_some(FreezeReason::Offboarding),
                schema_frozen,
                table_reconciling: false,
            })
        })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut sqlx::PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn blocked<'a>(
        &'a self,
        conn: &'a mut sqlx::PgConnection,
        tables: &'a [Uuid],
    ) -> TxFuture<'a, Option<Uuid>> {
        Box::pin(async move {
            // The platform's own work brings no rows.
            if matches!(self.by, Committer::Work(_)) {
                return Ok(None);
            }
            let datasets: Vec<Uuid> = sqlx::query_scalar(
                "WITH own AS ( \
                     SELECT workspace_id, id FROM pipeline_datasets \
                     WHERE org_id = $1 AND (table_id = ANY($2) OR former_table_ids && $2)) \
                 SELECT id FROM pipeline_datasets WHERE org_id = $1 AND id IN ( \
                     SELECT id FROM own UNION SELECT other.dataset_id FROM own \
                     JOIN dataset_holds h \
                       ON h.org_id = $1 AND h.workspace_id = own.workspace_id AND h.dataset_id = own.id \
                     JOIN dataset_holds other ON other.org_id = h.org_id \
                       AND other.workspace_id = h.workspace_id AND other.update_id = h.update_id) \
                 ORDER BY id FOR SHARE",
            )
            .bind(self.org_id)
            .bind(tables)
            .fetch_all(&mut *conn)
            .await?;
            if datasets.is_empty() {
                return Ok(None);
            }
            // A new statement, so it sees what was written before the locks were had. What the run read for one dataset
            // can be in another, so a block on any dataset of the run stops the commits of all of them.
            sqlx::query_scalar(
                "SELECT t.id FROM unnest($2::uuid[]) AS t(id) \
                 JOIN pipeline_datasets own \
                   ON own.org_id = $1 AND (own.table_id = t.id OR t.id = ANY(own.former_table_ids)) \
                 LEFT JOIN dataset_holds run ON run.org_id = own.org_id AND run.workspace_id = own.workspace_id \
                   AND run.dataset_id = own.id \
                 JOIN pipeline_datasets d ON d.org_id = own.org_id AND d.workspace_id = own.workspace_id \
                   AND (d.id = own.id OR d.id IN (SELECT o.dataset_id FROM dataset_holds o \
                       WHERE o.org_id = run.org_id AND o.workspace_id = run.workspace_id \
                         AND o.update_id = run.update_id)) \
                 LEFT JOIN dataset_holds h \
                   ON h.org_id = d.org_id AND h.workspace_id = d.workspace_id AND h.dataset_id = d.id \
                 CROSS JOIN LATERAL jsonb_array_elements(d.policy_block) b \
                 WHERE d.org_id = $1 AND d.id = ANY($3) \
                   AND (b->>'released_at' IS NULL OR (b->>'since')::timestamptz >= h.held_at) \
                 ORDER BY t.id LIMIT 1",
            )
            .bind(self.org_id)
            .bind(tables)
            .bind(&datasets)
            .fetch_optional(conn)
            .await
        })
    }
}

/// One table's files under the managed root.
struct TableFolder {
    root: Arc<Managed>,
    /// The table's folder as a key under the root (ending in `/`); `None` when its location is not in a workspace
    /// folder of the organization under the root.
    folder: Option<String>,
    org_id: Uuid,
    workspace_id: Option<Uuid>,
    by: Committer,
    table_id: Uuid,
}

const NOT_MANAGED: &str = "the table's location is not under the managed storage root";

impl TableFolder {
    fn new(root: Arc<Managed>, org_id: Uuid, by: &Committer, table: &TableRow) -> Self {
        let (folder, workspace_id) = folder_of(&root, org_id, table).unzip();
        Self {
            root,
            folder,
            org_id,
            workspace_id,
            by: *by,
            table_id: table.id,
        }
    }

    /// The key of `path` under the root, when it lies under the table's folder.
    fn key(&self, path: &str) -> Result<Prefix, String> {
        let folder = self.folder.as_deref().ok_or(NOT_MANAGED)?;
        let key = path
            .strip_prefix(self.root.url.as_str())
            .filter(|key| key.starts_with(folder) && key.len() > folder.len())
            .ok_or_else(|| format!("`{path}` does not lie under the table's folder"))?;
        Prefix::key(key).map_err(|e| e.to_string())
    }
}

/// The table's folder as a key under the root (ending in `/`) and the workspace it is in; `None` when it is in no
/// workspace folder of the organization.
fn folder_of(root: &Managed, org_id: Uuid, table: &TableRow) -> Option<(String, Uuid)> {
    let key = table.location.strip_prefix(root.url.as_str())?;
    let folder = format!("{}/", key.strip_suffix('/').unwrap_or(key));
    let workspace_id = workspace_of(&folder, org_id)?;
    Some((folder, workspace_id))
}

/// [`folder_of`] for a client's key: only the folder the catalog makes for this very table. A wider location or another
/// table's gives none, whatever the row says.
fn key_folder(root: &Managed, org_id: Uuid, table: &TableRow) -> Option<(String, Uuid)> {
    folder_of(root, org_id, table).filter(|(folder, _)| is_folder_of(folder, table.id))
}

/// Whether a key under the root is `o/<org>/w/<ws>/c/<catalog>/t/<table>/` or, for a person's own table,
/// `o/<org>/w/<ws>/users/<person>/t/<table>/`, for this table.
fn is_folder_of(folder: &str, table_id: Uuid) -> bool {
    let segments: Vec<&str> = folder.split('/').collect();
    matches!(
        segments[..],
        ["o", _, "w", _, "c" | "users", owner, "t", table, ""]
            if Uuid::parse_str(owner).is_ok() && table == table_id.to_string()
    )
}

/// The workspace of a key `o/<org>/w/<ws>/...` of the caller's organization.
fn workspace_of(key: &str, org_id: Uuid) -> Option<Uuid> {
    let mut segments = key.split('/');
    let org = (segments.next()? == "o")
        .then(|| segments.next())?
        .and_then(|s| Uuid::parse_str(s).ok())?;
    if org != org_id || segments.next()? != "w" {
        return None;
    }
    Uuid::parse_str(segments.next()?).ok()
}

impl Files for TableFolder {
    fn read<'a>(&'a self, path: &'a str, max: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            let key = self.key(path).map_err(ReadError::Store)?;
            self.root
                .backend
                .read(&key, max)
                .await
                .map_err(|e| match e {
                    StorageError::NotFound { .. } => ReadError::Missing,
                    StorageError::TooLargeToRead { .. } => ReadError::TooLarge,
                    other => ReadError::Store(other.to_string()),
                })
        })
    }
}

impl TableFiles for TableFolder {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            let key = self.key(path).map_err(WriteError::NotWritten)?;
            let (Some(folder), Some(workspace_id)) = (self.folder.as_deref(), self.workspace_id)
            else {
                return Err(WriteError::NotWritten(NOT_MANAGED.to_owned()));
            };
            let prefix =
                Prefix::folder(folder).map_err(|e| WriteError::NotWritten(e.to_string()))?;
            let write = Write {
                org_id: self.org_id,
                workspace_id,
                by: self.by,
                table_id: self.table_id,
                folder: prefix,
            };
            self.root.backend.put_new(write, &key, bytes).await
        })
    }
}

/// The sample install's copy of one bundle file into a table's `data/` (J6-E2): [`ObjectWrites`] over the managed
/// storage. Only an address `<root>o/<org>/w/<ws>/c/<catalog>/t/<table>/data/<name>` is written (ids as UUIDs, a
/// plain file name), create-only, through the same store as the commit path, so in a folder a link below the root
/// fails the copy (`put_new_data`, the stores' one data write, which no client path reaches).
#[derive(Clone)]
pub(crate) struct ManagedWrites {
    root: Arc<Managed>,
}

impl fmt::Debug for ManagedWrites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedWrites")
            .field("root", &self.root.url)
            .finish_non_exhaustive()
    }
}

impl ManagedCommits {
    /// The sample install's writes over the same root.
    pub(crate) fn writes(&self) -> ManagedWrites {
        ManagedWrites {
            root: Arc::clone(&self.root),
        }
    }
}

/// `o/<org>/w/<ws>/c/<catalog>/t/<table>/data/<name>` under the root, every id a UUID and `name` one plain
/// segment.
// The same shape as ext's `check_put_new_data`, which admits any non-empty segment; this layer also wants UUIDs.
// Change the two together.
fn data_key(root: &str, path: &str) -> Result<String, String> {
    let refused = || format!("`{path}` is not a data file of a managed table");
    let key = path.strip_prefix(root).ok_or_else(refused)?;
    let segments: Vec<&str> = key.split('/').collect();
    let [o, org, w, ws, c, catalog, t, table, data, name] = segments.as_slice() else {
        return Err(refused());
    };
    let id = |s: &str| {
        Uuid::parse_str(s)
            .ok()
            .filter(|u| u.hyphenated().to_string() == s)
    };
    let plain = !name.is_empty() && !name.starts_with('.');
    match (
        (*o, *w, *c, *t, *data) == ("o", "w", "c", "t", "data") && plain,
        id(org),
        id(ws),
        id(catalog),
        id(table),
    ) {
        (true, Some(_), Some(_), Some(_), Some(_)) => Ok(key.to_owned()),
        _ => Err(refused()),
    }
}

impl ObjectWrites for ManagedWrites {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            let key = data_key(&self.root.url, path).map_err(WriteError::NotWritten)?;
            let key = Prefix::key(&key).map_err(|e| WriteError::NotWritten(e.to_string()))?;
            self.root
                .backend
                .put_new_data(&key, bytes)
                .await
                // A new stage's folder: an object already there is this copy's own first try.
                .map_err(|e| store::write_error(&e))
        })
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::{Caller, CallerToken};
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::TokenId;
    use serde_json::json;

    use super::*;

    impl ManagedCommits {
        /// The commit path over `root`'s folder.
        pub(crate) fn in_folder(root: &StorageRoot) -> Result<Self, &'static str> {
            let folder = root.folder().ok_or("a root in a folder")?;
            Ok(Self::over(
                root,
                Backend::Folder(FolderBackend::new(folder)),
            ))
        }
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// `expect` without the panic: the value, or the test's error naming what was expected.
    trait OrFail<T> {
        fn or_fail(self, what: &str) -> Result<T, String>;
    }

    impl<T, E: fmt::Debug> OrFail<T> for Result<T, E> {
        fn or_fail(self, what: &str) -> Result<T, String> {
            self.map_err(|e| format!("{what}: {e:?}"))
        }
    }

    impl<T> OrFail<T> for Option<T> {
        fn or_fail(self, what: &str) -> Result<T, String> {
            self.ok_or_else(|| what.to_owned())
        }
    }

    /// What the list of affected views says of keys already given out is how long they live.
    #[test]
    fn the_affected_views_name_the_life_of_a_storage_key() {
        assert_eq!(
            i64::from(krishiv_platform_access::policy_block_routes::CREDENTIALS_SECONDS),
            krishiv_platform_ext::storage::KEY_TTL_FLOOR.as_secs()
        );
    }

    /// A dataset with the table `table` and the former table `former`, held since noon by a run.
    async fn held_dataset(db: &TestDb, [org, ws, table, former]: [Uuid; 4]) -> TestResult {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'w', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        for sql in [
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                    current_version_id, created_by) \
             VALUES ($1, $2, $2, 'p', 'p', $2, 's3://b/p', $2, $2)",
            "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
             VALUES ($1, $2, $2, $2, 1, '[]', 'api', $2)",
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
                                  request_id, state) \
             VALUES ($1, $2, $2, $2, $2, 'manual', $2, $2, 'running')",
        ] {
            sqlx::query(sql)
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id, \
                                            former_table_ids) \
             VALUES ($1, $2, $2, $2, 'd', 'materialized_view', $3, ARRAY[$4::uuid])",
        )
        .bind(org)
        .bind(ws)
        .bind(table)
        .bind(former)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id, held_at) \
             VALUES ($1, $2, $2, $2, '2027-01-01T12:00:00Z')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// An open block refuses the commits to every table the dataset wrote. A released one refuses only those of a run
    /// that started before the policy came: it read the source under the old rules.
    #[tokio::test]
    async fn a_policy_block_refuses_commits_until_a_run_that_began_after_it() -> TestResult {
        let db = TestDb::new().await?;
        let ids: [Uuid; 4] = std::array::from_fn(|_| Uuid::new_v4());
        let [org, ws, table, former] = ids;
        held_dataset(&db, ids).await?;
        let caller = Committer::Caller {
            principal: ws,
            token: None,
        };
        let (open, before, after) = (
            json!({"since": "2027-01-01T11:00:00Z", "released_at": null}),
            json!({"since": "2027-01-01T11:00:00Z", "released_at": "2027-01-01T11:30:00Z"}),
            json!({"since": "2027-01-01T12:30:00Z", "released_at": "2027-01-01T12:40:00Z"}),
        );
        for (what, blocks, by, refused) in [
            ("no block", json!([]), caller, false),
            ("open", json!([open]), caller, true),
            ("one of two released", json!([before, open]), caller, true),
            ("released before the run", json!([before]), caller, false),
            ("came during the run", json!([before, after]), caller, true),
            (
                "the platform's own work",
                json!([open]),
                Committer::Work("w"),
                false,
            ),
        ] {
            let mut tx = db.store.workspace(org, ws).await?;
            sqlx::query("UPDATE pipeline_datasets SET policy_block = $1")
                .bind(blocks)
                .execute(&mut *tx)
                .await?;
            let recheck = ManagedRecheck { org_id: org, by };
            for t in [table, former] {
                let found = recheck.blocked(&mut tx, &[Uuid::new_v4(), t]).await?;
                assert_eq!(found, refused.then_some(t), "{what}");
            }
            let other = recheck.blocked(&mut tx, &[Uuid::new_v4()]).await?;
            assert_eq!(other, None, "{what}: a table of no dataset");
            tx.commit().await?;
        }
        // No run holds the dataset any more: a release is enough.
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query("DELETE FROM dataset_holds")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE pipeline_datasets SET policy_block = $1")
            .bind(json!([after]))
            .execute(&mut *tx)
            .await?;
        let recheck = ManagedRecheck {
            org_id: org,
            by: caller,
        };
        assert_eq!(recheck.blocked(&mut tx, &[table]).await?, None);
        Ok(())
    }

    /// A run reads the source for all of its datasets, so a block on one of them stops the commits to the others; that
    /// of a dataset which another run holds does not.
    #[tokio::test]
    async fn a_block_on_one_dataset_refuses_the_commits_of_the_others_of_its_run() -> TestResult {
        let db = TestDb::new().await?;
        let ids: [Uuid; 4] = std::array::from_fn(|_| Uuid::new_v4());
        let [org, ws, table, _] = ids;
        held_dataset(&db, ids).await?;
        let (with, apart) = (Uuid::new_v4(), Uuid::new_v4());
        let (with_table, apart_table) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.workspace(org, ws).await?;
        for (dataset, table, held) in [(with, with_table, true), (apart, apart_table, false)] {
            sqlx::query(
                "INSERT INTO pipeline_datasets (org_id, workspace_id, id, pipeline_id, name, kind, table_id) \
                 VALUES ($1, $2, $3, $2, $3::text, 'materialized_view', $4)",
            )
            .bind(org)
            .bind(ws)
            .bind(dataset)
            .bind(table)
            .execute(&mut *tx)
            .await?;
            if held {
                sqlx::query(
                    "INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id, held_at) \
                     VALUES ($1, $2, $3, $2, '2027-01-01T12:00:00Z')",
                )
                .bind(org)
                .bind(ws)
                .bind(dataset)
                .execute(&mut *tx)
                .await?;
            }
        }
        let recheck = ManagedRecheck {
            org_id: org,
            by: Committer::Caller {
                principal: ws,
                token: None,
            },
        };
        let open = json!([{"since": "2027-01-01T12:30:00Z", "released_at": null}]);
        for (blocked, refused) in [(with, [true, true, false]), (apart, [false, false, true])] {
            sqlx::query(
                "UPDATE pipeline_datasets SET policy_block = CASE WHEN id = $1 THEN $2 ELSE '[]'::jsonb END",
            )
            .bind(blocked)
            .bind(&open)
            .execute(&mut *tx)
            .await?;
            for (t, refused) in [table, with_table, apart_table].into_iter().zip(refused) {
                let found = recheck.blocked(&mut tx, &[t]).await?;
                assert_eq!(found, refused.then_some(t));
            }
        }
        Ok(())
    }

    #[test]
    fn a_root_in_a_bucket_is_a_bucket_and_a_plain_prefix() -> TestResult {
        for (raw, url, prefix) in [
            ("s3://bucket", "s3://bucket/", ""),
            ("s3://bucket/", "s3://bucket/", ""),
            ("s3://bucket/lake", "s3://bucket/lake/", "lake/"),
            (
                "s3://my.bucket-1/a/B_2.c/",
                "s3://my.bucket-1/a/B_2.c/",
                "a/B_2.c/",
            ),
        ] {
            let root = StorageRoot::parse(raw).or_fail(raw)?;
            assert_eq!(root.url(), url, "{raw}");
            assert_eq!(root.bucket_prefix(), Some(prefix), "{raw}");
            assert_eq!(root.folder(), None, "{raw}");
            assert_eq!(root.prepare(), Ok(()), "{raw}: nothing to make");
        }
        for bad in [
            "s3://",
            "s3:///lake/",
            "s3://ab/",
            "s3://Bucket/",
            "s3://bucket//",
            "s3://bucket//lake/",
            "s3://bucket/lake//",
            "s3://bucket/../lake/",
            "s3://bucket/./",
            "s3://bucket/la%2Fke/",
            "s3://bucket/la ke/",
            "s3://bucket/lake?x/",
            "s3://bucket/o/",
            "s3://bucket/o/x/",
            "s3://bucket/_krishiv_backups",
            "s3://bucket/_krishiv_backups/x/",
            "s3a://bucket/lake/",
        ] {
            assert!(StorageRoot::parse(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn a_root_in_a_bucket_needs_the_object_stores_own_bucket() -> TestResult {
        let store = |bucket: &str| ObjectStoreConfig {
            endpoint: "http://127.0.0.1:9000".to_owned(),
            public_endpoint: None,
            bucket: bucket.to_owned(),
            make_bucket: false,
            region: "us-east-1".to_owned(),
            keys: crate::object_store::StoreKeys::Static,
            access_key_id: "id".to_owned(),
            secret_access_key: "secret".to_owned(),
        };
        let root = StorageRoot::parse("s3://bucket/lake/").or_fail("a root")?;
        assert_eq!(root.check_store(Some(&store("bucket"))), Ok(()));
        let other = root.check_store(Some(&store("bucket2"))).err();
        assert!(other.is_some_and(|e| e.contains(BUCKET)));
        assert!(root.check_store(None).is_err_and(|e| e.contains(URL)));
        let folder = StorageRoot::parse("file:///var/lake/").or_fail("a root")?;
        assert_eq!(folder.check_store(None), Ok(()));
        assert_eq!(folder.check_store(Some(&store("bucket"))), Ok(()));
        Ok(())
    }

    #[test]
    fn a_root_is_a_file_folder_with_an_absolute_literal_path() -> TestResult {
        let root = StorageRoot::parse("file:///var/lib/krishiv/lake").or_fail("a root")?;
        assert_eq!(root.url(), "file:///var/lib/krishiv/lake/");
        assert_eq!(root.folder(), Some(Path::new("/var/lib/krishiv/lake")));
        assert_eq!(root.bucket_prefix(), None);
        assert_eq!(
            StorageRoot::parse("file:///var/lib/krishiv/lake/").or_fail("a root")?,
            root
        );
        for bad in [
            "S3A://bucket/",
            "S3://bucket/lake/",
            "/var/lib/krishiv/lake/",
            "file://var/lake/",
            "file:///",
            "file:///var//lake/",
            "file:///var/../lake/",
            "file:///var/./lake/",
            "file:///var/la%2Fke/",
            "file:///var/lake?x/",
        ] {
            assert!(StorageRoot::parse(bad).is_err(), "{bad}");
        }
        let control = StorageRoot::parse("file:///var/la\nke/")
            .err()
            .ok_or("a control character is refused")?;
        assert!(control.contains("control character"), "{control}");
        // The address may carry credentials: no refusal repeats it.
        for secret in [
            "s3://key:hunter2@bucket/",
            "s3://bucket/hunter2?x/",
            "s3n://key:hunter2@bucket/",
            "file://user:hunter2@host/lake/",
            "https://user:hunter2@host/lake/",
            "file:///var/hunter2?x/",
        ] {
            let refused = StorageRoot::parse(secret).err().ok_or("refused")?;
            assert!(!refused.contains("hunter2"), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn prepare_makes_the_folder_private_and_refuses_an_open_one_a_link_or_a_file() -> TestResult {
        // A test-only scratch folder with a random name; `prepare` makes it 0700 and refuses a link or an open
        // folder, and no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-root-{}", Uuid::new_v4()));
        let made =
            StorageRoot::parse(&format!("file://{}/a/lake", dir.display())).or_fail("a root")?;
        made.prepare().or_fail("made")?;
        let folder = made.folder().ok_or("a root in a folder")?;
        let mode = std::fs::metadata(folder)
            .or_fail("there")?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        made.prepare()
            .or_fail("an existing private folder is fine")?;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))
            .or_fail("opened")?;
        let open = made
            .prepare()
            .err()
            .ok_or("a folder others may read is refused")?;
        assert!(open.contains("mode 0755"), "{open}");
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
            .or_fail("closed")?;
        // Owner-only but unusable: `0000` is refused at the start, not at the first write (root may use any folder).
        if !rustix::process::geteuid().is_root() {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000))
                .or_fail("shut")?;
            let shut = made
                .prepare()
                .err()
                .ok_or("a folder the service cannot use is refused")?;
            assert!(shut.contains("cannot write and search"), "{shut}");
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                .or_fail("reopened")?;
        }

        let link = dir.join("link");
        std::os::unix::fs::symlink(folder, &link).or_fail("a link")?;
        let linked = StorageRoot::parse(&format!("file://{}", link.display())).or_fail("a root")?;
        let refused = linked.prepare().err().ok_or("a link is refused")?;
        assert!(refused.contains("symbolic link"), "{refused}");

        let file = dir.join("file");
        std::fs::write(&file, b"x").or_fail("a file")?;
        let file = StorageRoot::parse(&format!("file://{}", file.display())).or_fail("a root")?;
        assert!(
            file.prepare()
                .err()
                .ok_or("refused")?
                .contains("not a folder")
        );
        std::fs::remove_dir_all(&dir).or_fail("cleaned")?;
        Ok(())
    }

    fn table(location: &str) -> TableRow {
        TableRow {
            id: Uuid::new_v4(),
            schema_id: Uuid::new_v4(),
            name: "t".to_owned(),
            name_key: "t".to_owned(),
            owner_id: Uuid::new_v4(),
            location: location.to_owned(),
            metadata_location: None,
            policy_version: 0,
            managed: true,
        }
    }

    #[tokio::test]
    async fn a_table_reads_and_writes_only_its_own_folder_create_only() -> TestResult {
        // A test-only scratch folder with a random name; `prepare` makes it 0700 and refuses a link or an open
        // folder, and no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-root-{}", Uuid::new_v4()));
        let root = StorageRoot::parse(&format!("file://{}", dir.display())).or_fail("a root")?;
        root.prepare().or_fail("made")?;
        let commits = ManagedCommits::in_folder(&root)?;
        let caller = Caller {
            org_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
        };
        let ws = Uuid::new_v4();
        assert_eq!(commits.managed_root(caller.org_id, ws), root.url());
        let base = format!("{}o/{}/w/{ws}/", root.url(), caller.org_id);
        let location = format!("{base}c/main/t/x");
        let files = commits.files(
            caller.org_id,
            &Committer::caller(&caller, None),
            &table(&location),
        );

        let v1 = format!("{location}/metadata/v1.json");
        files
            .put_new(&v1, b"{}".to_vec())
            .await
            .or_fail("written")?;
        assert_eq!(files.read(&v1, 1024).await.or_fail("read")?, b"{}");
        assert!(matches!(files.read(&v1, 1).await, Err(ReadError::TooLarge)));
        assert!(matches!(
            files
                .read(&format!("{location}/metadata/v9.json"), 1024)
                .await,
            Err(ReadError::Missing)
        ));
        assert!(matches!(
            files.put_new(&v1, b"[]".to_vec()).await,
            Err(WriteError::MayExist(_))
        ));
        for outside in [
            format!("{base}c/main/t/xy/metadata/v1.json"),
            format!("{base}c/main/t/other/metadata/v1.json"),
            format!("{location}/"),
            format!("{location}/data/f.parquet"),
            "file:///etc/passwd".to_owned(),
        ] {
            assert!(
                matches!(
                    files.put_new(&outside, Vec::new()).await,
                    Err(WriteError::NotWritten(_))
                ),
                "{outside}"
            );
        }
        assert!(matches!(
            files.read("file:///etc/passwd", 1024).await,
            Err(ReadError::Store(_))
        ));

        // A table whose location is not under the root reads and writes nothing.
        let elsewhere = commits.files(
            caller.org_id,
            &Committer::caller(&caller, None),
            &table("s3://b/t"),
        );
        assert!(matches!(
            elsewhere
                .put_new("s3://b/t/metadata/v1.json", Vec::new())
                .await,
            Err(WriteError::NotWritten(_))
        ));
        // Another organization's folder under the root: no workspace of the caller's, no read and no write.
        let foreign = format!("{}o/{}/w/{ws}/c/main/t/x", root.url(), Uuid::new_v4());
        let foreign_files = commits.files(
            caller.org_id,
            &Committer::caller(&caller, None),
            &table(&foreign),
        );
        assert!(matches!(
            foreign_files
                .put_new(&format!("{foreign}/metadata/v1.json"), Vec::new())
                .await,
            Err(WriteError::NotWritten(_))
        ));
        assert!(matches!(
            foreign_files
                .read(&format!("{foreign}/metadata/v1.json"), 9)
                .await,
            Err(ReadError::Store(_))
        ));

        // A symbolic link a compute planted in place of a table folder is never followed.
        let real = dir.join("elsewhere");
        std::fs::create_dir_all(&real).or_fail("made")?;
        let planted_key = format!("o/{}/w/{ws}/c/main/t/planted", caller.org_id);
        std::fs::create_dir_all(dir.join(&planted_key).parent().or_fail("a parent")?)
            .or_fail("made")?;
        std::os::unix::fs::symlink(&real, dir.join(&planted_key)).or_fail("a link")?;
        let planted = format!("{}{planted_key}", root.url());
        let planted_files = commits.files(
            caller.org_id,
            &Committer::caller(&caller, None),
            &table(&planted),
        );
        assert!(
            planted_files
                .put_new(&format!("{planted}/metadata/v1.json"), b"{}".to_vec())
                .await
                .is_err()
        );
        assert!(std::fs::read_dir(&real).or_fail("there")?.next().is_none());
        std::fs::remove_dir_all(&dir).or_fail("cleaned")?;
        Ok(())
    }

    /// The recheck over the real tables: a gone or deactivated principal is suspended, a `deleting` organization
    /// freezes the workspace (`offboarding`), a personal schema of a principal who is not `active` is frozen.
    #[tokio::test]
    async fn the_recheck_reads_the_principal_the_organization_and_personal_schemas()
    -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_catalog::iceberg::store::{Writer as Owner, create_managed_catalog};
        use krishiv_platform_identity::setup::{SetupRequest, redeem};
        use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
        use krishiv_platform_testkit::TestDb;

        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, person) = (made.org_id, made.principal_id);
        let ws = made
            .workspace_id
            .or_fail("setup makes the default workspace")?;
        made.tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        let owner = Owner {
            org_id: org,
            workspace_id: ws,
            principal: person,
        };
        let catalog = create_managed_catalog(&mut tx, owner, "main").await?;
        let ben = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'Ben', 'ben', 'ben@example.com', 'ben@example.com')",
        )
        .bind(org)
        .bind(ben)
        .execute(&mut *tx)
        .await?;
        let (personal, shared) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, name, of) in [(personal, "ben", Some(ben)), (shared, "sales", None)] {
            sqlx::query(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, \
                 personal_of, created_by) VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $6)",
            )
            .bind(org)
            .bind(ws)
            .bind(id)
            .bind(catalog.id)
            .bind(name)
            .bind(person)
            .bind(of)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        let flags_as = |principal: Uuid, token: Option<Uuid>, schemas: Vec<Uuid>| {
            let store = db.store.clone();
            async move {
                let recheck = ManagedRecheck {
                    org_id: org,
                    by: Committer::Caller {
                        principal,
                        token: token.map(|t| CallerToken(TokenId::from_uuid(t))),
                    },
                };
                let mut tx = store.workspace(org, ws).await?;
                let flags = recheck.flags(&mut tx, &schemas).await?;
                Ok::<_, Box<dyn std::error::Error>>(flags)
            }
        };
        let set = |sql: &'static str, id: Uuid, state: &'static str| {
            let store = db.store.clone();
            async move {
                let mut tx = store.organization(org).await?;
                sqlx::query(sql)
                    .bind(id)
                    .bind(state)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok::<_, Box<dyn std::error::Error>>(())
            }
        };
        let flags = |principal: Uuid, schemas: Vec<Uuid>| flags_as(principal, None, schemas);
        const PRINCIPAL: &str = "UPDATE principals SET state = $2 WHERE id = $1";
        const ORG: &str = "UPDATE organizations SET state = $2 WHERE id = $1";

        assert_eq!(
            flags(person, vec![shared, personal]).await?,
            AdmissionFlags::default()
        );

        // The platform's own work has no principal; every freeze holds it as it holds a caller.
        let work = |schemas: Vec<Uuid>| {
            let store = db.store.clone();
            async move {
                let recheck = ManagedRecheck {
                    org_id: org,
                    by: Committer::Work("catalog.branch_cleanup"),
                };
                let mut tx = store.workspace(org, ws).await?;
                let flags = recheck.flags(&mut tx, &schemas).await?;
                Ok::<_, Box<dyn std::error::Error>>(flags)
            }
        };
        let both = vec![shared, personal];
        assert_eq!(work(both.clone()).await?, AdmissionFlags::default());
        set(PRINCIPAL, ben, "deactivated").await?;
        assert!(work(both.clone()).await?.schema_frozen);
        assert!(!work(vec![shared]).await?.schema_frozen);
        set(PRINCIPAL, ben, "active").await?;
        set(ORG, org, "suspended").await?;
        assert!(work(both.clone()).await?.caller_suspended);
        set(ORG, org, "deleting").await?;
        assert_eq!(
            work(both).await?.workspace_frozen,
            Some(FreezeReason::Offboarding)
        );
        set(ORG, org, "active").await?;

        // An active owner is locked too: Ben's deactivation waits for a commit whose recheck named his schema.
        let recheck = ManagedRecheck {
            org_id: org,
            by: Committer::Caller {
                principal: person,
                token: None,
            },
        };
        let mut open = db.store.workspace(org, ws).await?;
        assert!(!recheck.flags(&mut open, &[personal]).await?.schema_frozen);
        let deactivate = |timeout: &'static str| {
            let store = db.store.clone();
            async move {
                let mut tx = store.organization(org).await?;
                sqlx::query("SELECT set_config('lock_timeout', $1, true)")
                    .bind(timeout)
                    .execute(&mut *tx)
                    .await?;
                let updated = sqlx::query(PRINCIPAL)
                    .bind(ben)
                    .bind("deactivated")
                    .execute(&mut *tx)
                    .await
                    .map(|_| ());
                // Rolled back: the later steps set Ben's state themselves.
                tx.rollback().await?;
                Ok::<_, Box<dyn std::error::Error>>(updated)
            }
        };
        let waited = deactivate("300ms")
            .await?
            .err()
            .ok_or("the deactivation waits")?;
        assert_eq!(
            waited.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("55P03"),
            "{waited}"
        );
        open.rollback().await?;
        deactivate("5s").await??;

        // A token: live, past its end, another principal's, revoked (its row deleted).
        let (live, ended) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        for (id, ends) in [(live, "1 day"), (ended, "-1 second")] {
            sqlx::query(
                "INSERT INTO api_tokens (org_id, id, hash, prefix, kind, principal_id, name, scope, expires_at) \
                 VALUES ($1, $2, $3, 'kp_x', 'personal', $4, $5, 'write', now() + $6::interval)",
            )
            .bind(org)
            .bind(id)
            .bind(id.as_bytes().as_slice())
            .bind(person)
            .bind(id.to_string())
            .bind(ends)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        assert_eq!(
            flags_as(person, Some(live), vec![]).await?,
            AdmissionFlags::default(),
            "a live token"
        );

        // While a commit's recheck holds the live token, its revoke waits; the layer's `last_used_at` touch does not.
        let holder = ManagedRecheck {
            org_id: org,
            by: Committer::Caller {
                principal: person,
                token: Some(CallerToken(TokenId::from_uuid(live))),
            },
        };
        let mut open = db.store.workspace(org, ws).await?;
        assert!(!holder.flags(&mut open, &[]).await?.token_revoked);
        let on_token = |sql: &'static str| {
            let store = db.store.clone();
            async move {
                let mut tx = store.organization(org).await?;
                sqlx::query("SELECT set_config('lock_timeout', '300ms', true)")
                    .execute(&mut *tx)
                    .await?;
                let done = sqlx::query(sql)
                    .bind(live)
                    .execute(&mut *tx)
                    .await
                    .map(|_| ());
                tx.rollback().await?;
                Ok::<_, Box<dyn std::error::Error>>(done)
            }
        };
        on_token("UPDATE api_tokens SET last_used_at = now() WHERE id = $1").await??;
        let waited = on_token("DELETE FROM api_tokens WHERE id = $1")
            .await?
            .err()
            .ok_or("the revoke waits")?;
        assert_eq!(
            waited.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("55P03"),
            "{waited}"
        );
        open.rollback().await?;
        assert!(
            flags_as(person, Some(ended), vec![]).await?.token_revoked,
            "a token past its end"
        );
        let foreign = flags_as(ben, Some(live), vec![]).await?;
        assert!(
            foreign.token_revoked,
            "another principal's token: {foreign:?}"
        );
        let mut tx = db.store.organization(org).await?;
        sqlx::query("DELETE FROM api_tokens WHERE id = $1")
            .bind(live)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let revoked = flags_as(person, Some(live), vec![]).await?;
        assert!(
            revoked.token_revoked && !revoked.caller_suspended,
            "a revoked token: {revoked:?}"
        );
        assert!(
            flags(Uuid::new_v4(), vec![]).await?.caller_suspended,
            "a gone principal"
        );
        set(PRINCIPAL, ben, "deactivated").await?;
        let frozen = flags(person, vec![shared, personal]).await?;
        assert!(
            frozen.schema_frozen && !frozen.caller_suspended,
            "{frozen:?}"
        );
        assert!(
            !flags(person, vec![shared]).await?.schema_frozen,
            "only the named schemas"
        );
        set(PRINCIPAL, person, "deactivated").await?;
        assert!(flags(person, vec![]).await?.caller_suspended);
        set(PRINCIPAL, person, "active").await?;
        set(ORG, org, "suspended").await?;
        assert!(
            flags(person, vec![]).await?.caller_suspended,
            "a suspended organization"
        );
        set(ORG, org, "deleting").await?;
        let deleting = flags(person, vec![]).await?;
        assert_eq!(deleting.workspace_frozen, Some(FreezeReason::Offboarding));
        assert!(!deleting.caller_suspended && !deleting.token_revoked);
        let mut tx = db.store.workspace(org, ws).await?;
        let recheck = ManagedRecheck {
            org_id: org,
            by: Committer::Caller {
                principal: person,
                token: None,
            },
        };
        assert!(
            !recheck.tracking_lease(&mut tx, 1).await?,
            "no tracking service"
        );
        Ok(())
    }

    #[test]
    fn a_data_key_is_a_plain_file_under_a_managed_tables_data() -> TestResult {
        let root = "file:///r/";
        let (org, ws, cat, tbl) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let folder = format!("o/{org}/w/{ws}/c/{cat}/t/{tbl}/");
        let found =
            data_key(root, &format!("{root}{folder}data/part-0.parquet")).or_fail("a key")?;
        assert_eq!(found, format!("{folder}data/part-0.parquet"));
        for refused in [
            format!("file:///elsewhere/{folder}data/a.parquet"),
            format!("{root}{folder}metadata/a.parquet"),
            format!("{root}{folder}data/"),
            format!("{root}{folder}data/.hidden"),
            format!("{root}{folder}data/.."),
            format!("{root}{folder}data/a/b.parquet"),
            format!("{root}o/{org}/w/{ws}/users/{cat}/t/{tbl}/data/a.parquet"),
            format!("{root}o/{org}/w/{ws}/c/main/t/{tbl}/data/a.parquet"),
            format!(
                "{root}o/{}/w/{ws}/c/{cat}/t/{tbl}/data/a.parquet",
                org.simple()
            ),
        ] {
            assert!(data_key(root, &refused).is_err(), "{refused}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_samples_writes_are_create_only_under_the_root() -> TestResult {
        // A test-only scratch folder with a random name; `prepare` makes it 0700 and refuses a link or an open
        // folder, and no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-root-{}", Uuid::new_v4()));
        let root = StorageRoot::parse(&format!("file://{}", dir.display())).or_fail("a root")?;
        root.prepare().or_fail("made")?;
        let writes = ManagedCommits::in_folder(&root)?.writes();
        assert!(format!("{writes:?}").contains(root.url()));
        let (org, ws, cat, tbl) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let file = format!(
            "{}o/{org}/w/{ws}/c/{cat}/t/{tbl}/data/part-0.parquet",
            root.url()
        );
        writes
            .put_new(&file, b"PAR1".to_vec())
            .await
            .or_fail("written")?;
        let on_disk = dir.join(format!(
            "o/{org}/w/{ws}/c/{cat}/t/{tbl}/data/part-0.parquet"
        ));
        assert_eq!(std::fs::read(&on_disk).or_fail("on disk")?, b"PAR1");
        assert!(matches!(
            writes.put_new(&file, b"other".to_vec()).await,
            Err(WriteError::MayExist(_))
        ));
        assert!(matches!(
            writes
                .put_new("file:///tmp/x/data/a.parquet", Vec::new())
                .await,
            Err(WriteError::NotWritten(_))
        ));
        // A link planted below the root is never followed.
        let planted = Uuid::new_v4();
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).or_fail("outside")?;
        let w_dir = dir.join(format!("o/{org}/w"));
        std::os::unix::fs::symlink(&outside, w_dir.join(planted.to_string())).or_fail("link")?;
        let through = format!(
            "{}o/{org}/w/{planted}/c/{cat}/t/{tbl}/data/a.parquet",
            root.url()
        );
        assert!(writes.put_new(&through, b"x".to_vec()).await.is_err());
        assert!(
            std::fs::read_dir(&outside)
                .or_fail("listed")?
                .next()
                .is_none()
        );
        std::fs::remove_dir_all(&dir).or_fail("removed")?;
        Ok(())
    }

    #[test]
    fn workspace_of_reads_only_the_callers_organization() -> TestResult {
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(workspace_of(&format!("o/{org}/w/{ws}/c/x/"), org), Some(ws));
        assert_eq!(
            workspace_of(&format!("o/{org}/w/{ws}/c/x/"), Uuid::new_v4()),
            None
        );
        assert_eq!(workspace_of(&format!("o/{org}/x/{ws}/"), org), None);
        assert_eq!(workspace_of(&format!("x/{org}/w/{ws}/"), org), None);
        assert_eq!(workspace_of(&format!("o/{org}/w/nope/"), org), None);
        Ok(())
    }

    #[test]
    fn a_clients_key_is_only_for_the_folder_of_its_own_table() {
        let [org, ws, owner, id] = [(); 4].map(|()| Uuid::new_v4());
        let base = format!("o/{org}/w/{ws}");
        assert!(is_folder_of(&format!("{base}/c/{owner}/t/{id}/"), id));
        assert!(is_folder_of(&format!("{base}/users/{owner}/t/{id}/"), id));
        for folder in [
            String::new(),
            format!("{base}/"),
            format!("{base}/c/{owner}/"),
            format!("{base}/c/{owner}/t/"),
            format!("{base}/c/{owner}/t/{id}"),
            format!("{base}/c/{owner}/t/{id}/data/"),
            format!("{base}/c/{owner}/t/{}/", Uuid::new_v4()),
            format!("{base}/c/{owner}/t/{}/", id.simple()),
            format!("{base}/c/a/t/{id}/"),
            format!("{base}/c//t/{id}/"),
            format!("{base}/volumes/{owner}/t/{id}/"),
            format!("{base}/c/{owner}/v/{id}/"),
            format!("/{base}/c/{owner}/t/{id}/"),
        ] {
            assert!(!is_folder_of(&folder, id), "{folder}");
        }
    }
}
