// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files API's routes (DI-1 C3). Here, with `read` on the volume:
//! `GET .../volumes/{vol}/files` (`list_files`), which leaves no record, and `GET .../files/{path}` (`read_file`), which
//! answers a pre-signed URL of the file's bytes and never the bytes. `{path}` is one segment, percent-encoded
//! (`raw%2Fa.csv`), so a file's name never meets the routes below it.
//!
//! The access check names the volume by `{vol}`; the handler looks the volume up again, so one that is hidden,
//! in the trash or under a dropped schema is `404` here whatever the check knows.
//!
//! The upload routes are in [`crate::volumes::upload_route`] and a file's versions in
//! [`crate::volumes::versions_route`], their restore in [`crate::volumes::restore_route`] and a move in
//! [`crate::volumes::move_route`], over the same [`Files`].
//!
//! With `write`, for a person or a service principal as every write of a file: `DELETE .../files/{path}?if_version=`
//! (`delete_file`). It takes no `Idempotency-Key`: a repeat finds
//! no file at the path (`404`), or a newer one whose token is another (`409`), and deletes nothing.
//!
//! The process that mounts these routes must run the [copy loop](crate::volumes::copy_loop): it alone moves an
//! uploaded file to its path and clears a deleted one's. `platformd` does both (`volume_files`).
//!
//! A read leaves `file.download`, committed before its URL goes out, and every route that changes a file leaves its
//! action's record in the change's transaction, or a `failed` one when an allowed change does not happen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery};
use axum::{Extension, Json};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, QueryParam,
    RouteEntry, new_support_id, page, store_cause,
};
use krishiv_platform_ext::storage::{
    AccessMode, Caller as KeyCaller, KeyRequest, MAX_PART_URL_SECS, Prefix, StorageBackend,
    StorageError,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, DEFAULT_PAGE_SIZE, ErrorCode, ErrorEnvelope, FieldProblem, FileId, MAX_PAGE_SIZE,
    PageSize, PageToken, PersonId, PlatformId, PrincipalKind, PrincipalRef, ServicePrincipalId,
    TeamId, VolumeId, WorkspaceId,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::volumes::api::{DeleteAnswer, FileEntry, FileList, FileRead};
use crate::volumes::credentials_route::ClientKeys;
use crate::volumes::files::{self, File};
use crate::volumes::handles::{self, HandleError};
use crate::volumes::upload_route::uploader_of;
use crate::volumes::upload_route::{self, NO_PUBLIC_ADDRESS_HINT, storage_refusal};
use crate::volumes::{
    FilePath, VolumePathError, credentials_route, move_route, records, restore_route,
    versions_route,
};

/// The error class of a read from a store that gives no URLs (a folder).
pub const FILE_URL_UNAVAILABLE_CLASS: &str = "KRISHIV_FILE_URL_UNAVAILABLE";

/// `?prefix=&delimiter=&page_size=&page_token=` of [`LIST_FILES`].
const LIST_QUERY: &[QueryParam] = &[
    QueryParam::optional("prefix", "Only the paths that start with this text."),
    QueryParam::one_of(
        "delimiter",
        "With `/`, one level: the files directly under `prefix`, and its folders.",
        &["/"],
    ),
    QueryParam::integer(
        "page_size",
        "The most files and folders of one page.",
        1,
        MAX_PAGE_SIZE,
        DEFAULT_PAGE_SIZE,
    ),
    QueryParam::optional("page_token", "The `next_page_token` of the page before."),
];

/// `GET /api/v1/w/{ws}/volumes/{vol}/files`.
pub static LIST_FILES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/volumes/{vol}/files",
    Credential::Needs {
        verb: "read",
        resource_kind: "volume",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.query(LIST_QUERY)
.doc(Doc {
    operation_id: "list_files",
    summary: "The files of a volume by path, flat or one level at a time.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of files, and of folders with `delimiter=/`.",
        schema::<FileList>,
    )],
});

/// `GET /api/v1/w/{ws}/volumes/{vol}/files/{path}`.
pub static READ_FILE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/volumes/{vol}/files/{path}",
    Credential::Needs {
        verb: "read",
        resource_kind: "volume",
    },
    Audit::AuditedRead(READ_ACTION),
)
.phase(2)
.doc(Doc {
    operation_id: "read_file",
    summary: "A file of a volume, with a URL to download it from for a few minutes.",
    request: None,
    answers: &[
        Answer::json(200, "The file and its URL.", schema::<FileRead>),
        Answer::json(
            409,
            "This install's storage gives no URLs.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// `?if_version=` of [`DELETE_FILE`].
const DELETE_QUERY: &[QueryParam] = &[QueryParam::required(
    "if_version",
    "The `version` of the file as the caller read it.",
)];

/// `DELETE /api/v1/w/{ws}/volumes/{vol}/files/{path}`.
pub static DELETE_FILE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/volumes/{vol}/files/{path}",
    Credential::Needs {
        verb: "write",
        resource_kind: "volume",
    },
    Audit::Action("file.delete"),
)
.phase(2)
.query(DELETE_QUERY)
.doc(Doc {
    operation_id: "delete_file",
    summary: "Deletes a file; its versions are kept as the volume's rules say.",
    request: None,
    answers: &[
        Answer::json(
            200,
            "The file's id and its new token, which an undelete names.",
            schema::<DeleteAnswer>,
        ),
        Answer::json(
            409,
            "The file was changed since `if_version`.",
            schema::<ErrorEnvelope>,
        ),
    ],
});

/// The files API's entries that have a handler.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut all = vec![&LIST_FILES, &READ_FILE, &DELETE_FILE];
    all.extend(upload_route::entries());
    all.push(&versions_route::LIST_FILE_VERSIONS);
    all.push(&restore_route::RESTORE_FILE);
    all.push(&move_route::MOVE_FILE);
    all.push(&credentials_route::CUT_CREDENTIALS);
    all
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    prefix: String,
    delimiter: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteQuery {
    if_version: Uuid,
}

/// The waits of a read for the copy of a file just written, 2 s together: most copies end within the first two, and
/// a large file's outlasts them all.
const COPY_WAITS: [Duration; 6] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(600),
    Duration::from_millis(650),
];

/// What a read's record says was done.
const READ_ACTION: &str = "file.download";

/// Why the store gives no URL to read a file with.
fn url_refusal(error: &StorageError) -> ApiError {
    match error {
        StorageError::Unsupported { .. } => ApiError::new(
            ErrorCode::NotReady,
            "This install keeps its files in a folder, which gives no download URLs.",
        )
        .with_class(FILE_URL_UNAVAILABLE_CLASS, None)
        .with_hint("Ask the person who runs the install to give it an object store."),
        StorageError::NoPublicAddress { .. } => ApiError::new(
            ErrorCode::NotReady,
            "The public address of this install's object store is not set, so it gives no download URLs.",
        )
        .with_class(FILE_URL_UNAVAILABLE_CLASS, None)
        .with_hint(NO_PUBLIC_ADDRESS_HINT),
        StorageError::PatternInPath { .. } => ApiError::new(
            ErrorCode::NotReady,
            "This install's object store gives no download URL for a path with `*`, `?` or `${` in it.",
        )
        .with_class(FILE_URL_UNAVAILABLE_CLASS, None)
        .with_hint("Move the file to a path without them, then read it there."),
        e => storage_refusal(e),
    }
}

/// What a read answers from.
struct ToRead {
    file: File,
    writers: BTreeMap<Uuid, PrincipalRef>,
    reader: PrincipalRef,
    /// The reader's kind, as its row says.
    reader_kind: String,
    /// The head's bytes are not at the file's path yet.
    copy_pending: bool,
    /// The head is a staged object with no recorded `ETag` to compare it with.
    unchecked: bool,
    /// The `ETag` recorded for the object at the path; `None` while the copy is pending.
    etag: Option<String>,
}

/// The routes' state: the database, the store that holds the volumes' objects, and the access question a listing asks.
pub struct Files<B> {
    pub(crate) store: Store,
    pub(crate) backend: Arc<B>,
    holds: Arc<dyn HoldsCheck>,
    /// What the credentials route needs beside the store; without it the route gives no key.
    pub(crate) keys: Option<ClientKeys>,
}

impl<B: std::fmt::Debug> std::fmt::Debug for Files<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files")
            .field("store", &self.store)
            .field("backend", &self.backend)
            .field("keys", &self.keys)
            .finish_non_exhaustive()
    }
}

impl<B> Clone for Files<B> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            backend: Arc::clone(&self.backend),
            holds: Arc::clone(&self.holds),
            keys: self.keys.clone(),
        }
    }
}

impl<B: StorageBackend> Files<B> {
    /// The routes over `store` and `backend`. The listing asks `holds` about the prefix it lists.
    #[must_use]
    pub const fn new(store: Store, backend: Arc<B>, holds: Arc<dyn HoldsCheck>) -> Self {
        Self {
            store,
            backend,
            holds,
            keys: None,
        }
    }

    /// The same routes, giving clients keys of the store ([`credentials_route`]).
    #[must_use]
    pub fn with_keys(mut self, keys: ClientKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    async fn list(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        raw: Option<&str>,
        query: ListQuery,
    ) -> Result<FileList, ApiError> {
        let limit = u16::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(u16::MAX);
        let one_level = match query.delimiter.as_deref() {
            None => false,
            Some("/") => true,
            Some(_) => {
                return Err(refused(
                    "The only delimiter is `/`.",
                    "delimiter",
                    "is not `/`",
                ));
            }
        };
        // Postgres text holds no U+0000, so no path does.
        if query.prefix.contains('\0') {
            return Err(refused(
                "A path holds no U+0000.",
                "prefix",
                "has a character no path holds",
            ));
        }
        let filters = page::filters_of(raw);
        let now = jiff::Timestamp::now();
        // The route's decision admits a reader of one folder too: what it may list is asked here.
        let whole = self
            .holds_at(&caller, "read", workspace_id, volume_id, &query.prefix)
            .await?;
        let after = query
            .page_token
            .as_ref()
            .map(|token| after_of(&page::decode(token, &filters, now)?))
            .transpose()?;

        let prefix = query.prefix.as_str();
        // Above the folders the caller reads, the list is those folders alone. Each is asked with no transaction
        // open: the answer takes a connection of the same pool, and listings that each held one while waiting for
        // another would stall all of it.
        let under = if whole {
            None
        } else {
            let mut tx = self
                .store
                .workspace(caller.org_id, workspace_id)
                .await
                .map_err(failed)?;
            let granted = files::granted_folders(
                &mut tx,
                workspace_id,
                volume_id,
                caller.principal_id,
                "read",
            )
            .await
            .map_err(failed)?;
            tx.commit().await.map_err(failed)?;
            let mut held: Vec<String> = Vec::new();
            for folder in granted {
                let nested = held.last().is_some_and(|outer| folder.starts_with(outer));
                if !nested
                    && folder.starts_with(prefix)
                    && self
                        .holds_at(&caller, "read", workspace_id, volume_id, &folder)
                        .await?
                {
                    held.push(folder);
                }
            }
            if held.is_empty() {
                return Err(ApiError::not_found());
            }
            Some(held)
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(failed)?;
        files::volume_at(&mut tx, volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        let after = after.as_deref();
        let (found, folders, next) = if one_level {
            let level = match &under {
                None => files::level(&mut tx, volume_id, prefix, after, limit).await,
                Some(held) => {
                    files::level_folders(&mut tx, volume_id, prefix, held, after, limit).await
                }
            }
            .map_err(failed)?;
            (level.files, level.folders, level.next)
        } else {
            let page = match &under {
                None => files::list(&mut tx, volume_id, prefix, after, limit).await,
                Some(held) => files::list_folders(&mut tx, volume_id, held, after, limit).await,
            }
            .map_err(failed)?;
            let last = page.files.last().filter(|_| page.more);
            let next = last.map(|f| f.path.clone());
            (page.files, Vec::new(), next)
        };
        let writers = writers(&mut tx, &found).await.map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(FileList {
            files: found.into_iter().map(|f| entry(f, &writers)).collect(),
            folders,
            next_page_token: next.map(|path| page::encode(vec![path.into()], &filters, now)),
        })
    }

    /// Whether the caller holds `verb` on what is under `path` in the volume.
    pub(crate) async fn holds_at(
        &self,
        caller: &Caller,
        verb: &'static str,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
    ) -> Result<bool, ApiError> {
        let asked = [
            ("ws", WorkspaceId::from_uuid(workspace_id).to_string()),
            ("vol", VolumeId::from_uuid(volume_id).to_string()),
            ("path", path.to_owned()),
        ]
        .map(|(name, value)| (name.to_owned(), value));
        self.holds.holds(caller, verb, "volume", &asked).await
    }

    /// The file `read` answers, as it is now.
    async fn to_read(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &FilePath,
    ) -> Result<ToRead, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(failed)?;
        let volume = files::volume_at(&mut tx, volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        let file = files::find(&mut tx, volume_id, path)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        let writers = writers(&mut tx, std::slice::from_ref(&file))
            .await
            .map_err(failed)?;
        let (kind, name): (String, String) =
            sqlx::query_as("SELECT kind, name FROM principals WHERE id = $1")
                .bind(caller.principal_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed)?
                .ok_or_else(ApiError::not_found)?;
        let at_path = format!("{}/{}", handles::folder(&volume.location), path.as_str());
        let copy_pending = file.head_object != at_path;
        // The `ETag` of the object `head_object` names: a save's staged object until its copy, else the object last
        // copied to the path, which a rename has yet to move. A staged object's is on its write handle, which goes
        // some days after the commit also while the copy keeps failing: another object's never stands in for it.
        let staged = file
            .head_object
            .starts_with(&format!("{}/.staging/", handles::folder(&volume.location)));
        let etag: Option<String> = sqlx::query_scalar(
            "SELECT CASE WHEN $2 THEN (SELECT h.staged_etag FROM file_write_handles h \
                                       WHERE h.file_id = f.id AND h.staging_key = $3) \
                         ELSE f.copied_etag END \
             FROM volume_files f WHERE f.id = $1",
        )
        .bind(file.file_id)
        .bind(staged)
        // The object the URL names, also when the file has another head by now.
        .bind(&file.head_object)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?
        .flatten();
        tx.commit().await.map_err(failed)?;
        Ok(ToRead {
            copy_pending,
            unchecked: staged && etag.is_none(),
            etag,
            reader: principal(caller.principal_id, &kind, name).map_err(failed)?,
            reader_kind: kind,
            file,
            writers,
        })
    }

    /// The download URL of one file for another module's route, good for `seconds`, with the record a download
    /// leaves. The caller of this has already checked that `caller` may read the volume's files: this does not.
    ///
    /// With it the `ETag` recorded for the object the URL reads, the file's path or a save's staged object: an object
    /// with another was written over, and its bytes are not this version's. `None` only for a file at its path whose
    /// object the catalog never recorded; a staged object with none is refused.
    ///
    /// # Errors
    /// As `GET /volumes/{vol}/files/{path}`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the caller, the place, the file expected there and the recorder are each separate"
    )]
    pub async fn download(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
        seconds: u32,
        file_id: Option<Uuid>,
        recorder: &Recorder,
    ) -> Result<(FileRead, Option<String>), ApiError> {
        self.read_for(
            (caller, workspace_id, volume_id),
            path,
            seconds,
            Some(file_id),
            recorder,
        )
        .await
    }

    /// The file at `path` as [`Files::download`] describes it, with no URL and nothing recorded. The same rights
    /// are the caller's to check.
    ///
    /// # Errors
    /// The file is not there, or the database failed.
    pub async fn current(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
    ) -> Result<FileEntry, ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        let found = self.to_read(caller, workspace_id, volume_id, &path).await?;
        Ok(entry(found.file, &found.writers))
    }

    /// The bytes of one file, at most `max` of them, for code of the platform that needs them itself, with the record
    /// a download leaves. It works on a store that gives no URLs too. The caller of this has already checked that
    /// `caller` may read the volume's files: this does not.
    ///
    /// # Errors
    /// `not_found` for a volume or a file that is not there, `invalid_request` for a path that is not one and for a
    /// file larger than `max`; the store's own refusals as every read's.
    pub async fn content(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
        max: u64,
        recorder: &Recorder,
    ) -> Result<Vec<u8>, ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        let mut waits = COPY_WAITS.into_iter();
        let (found, bytes) = loop {
            let found = self.to_read(caller, workspace_id, volume_id, &path).await?;
            let key = Prefix::key(&found.file.head_object).map_err(|e| storage_refusal(&e))?;
            match self.backend.read(&key, max).await {
                Ok(bytes) => break (found, bytes),
                // The copy worker moved the object between the look at the row and the read: look again.
                Err(StorageError::NotFound { .. }) => match waits.next() {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => {
                        tracing::warn!("a file's object is not in the store");
                        return Err(ApiError::not_found());
                    }
                },
                Err(StorageError::TooLargeToRead { .. }) => {
                    return Err(ApiError::new(
                        ErrorCode::InvalidRequest,
                        format!("The file is larger than {max} bytes."),
                    ));
                }
                Err(e) => return Err(storage_refusal(&e)),
            }
        };
        let of = records::Of {
            volume_id,
            file_id: Some(found.file.file_id),
            path: Some(path.as_str()),
        };
        records::read(
            &self.store,
            (caller.org_id, workspace_id),
            recorder,
            READ_ACTION,
            (caller.principal_id, &found.reader_kind),
            of,
        )
        .await?;
        Ok(bytes)
    }

    /// The record of a read that `caller` was refused, for the callers of [`Self::content`] and [`Self::download`],
    /// who decide themselves. Equal ones within a minute are counted, not written.
    ///
    /// # Errors
    /// The store's: the record is not written then.
    pub async fn refused(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        recorder: &Recorder,
    ) -> Result<(), ApiError> {
        let call = upload_route::Call {
            caller,
            workspace_id,
            volume_id,
            support_id: new_support_id().to_string(),
        };
        let reason = ErrorCode::PermissionDenied.as_str();
        let tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(failed)?;
        records::write_denied(tx, &call, recorder, READ_ACTION, "READ", reason)
            .await
            .map_err(failed)
    }

    async fn read(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
        recorder: &Recorder,
    ) -> Result<FileRead, ApiError> {
        let seconds = MAX_PART_URL_SECS;
        let of = (caller, workspace_id, volume_id);
        self.read_for(of, path, seconds, None, recorder)
            .await
            .map(|(read, _)| read)
    }

    /// With `checked`, a staged object that has no `ETag` to compare it with is refused, and so is a path that
    /// holds another file than the one it names, before anything is recorded.
    async fn read_for(
        &self,
        (caller, workspace_id, volume_id): (Caller, Uuid, Uuid),
        path: &str,
        seconds: u32,
        checked: Option<Option<Uuid>>,
        recorder: &Recorder,
    ) -> Result<(FileRead, Option<String>), ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        let mut found = self.to_read(caller, workspace_id, volume_id, &path).await?;
        if found.copy_pending {
            // A store that gives no URL is refused now, not after the waits below.
            let staged = Prefix::key(&found.file.head_object).map_err(|e| storage_refusal(&e))?;
            self.backend
                .gives_read_urls(&staged)
                .map_err(|e| url_refusal(&e))?;
        }
        // The copy worker deletes the staged object once it is copied, which ends a URL of it. So a read right
        // after a commit waits for the copy, with no transaction open, and looks the file up again.
        for wait in COPY_WAITS {
            if !found.copy_pending {
                break;
            }
            tokio::time::sleep(wait).await;
            found = self.to_read(caller, workspace_id, volume_id, &path).await?;
        }
        if let Some(Some(file_id)) = checked
            && found.file.file_id != file_id
        {
            return Err(ApiError::not_found());
        }
        if checked.is_some() && found.unchecked {
            return Err(ApiError::new(
                ErrorCode::NotReady,
                "The file's last save is not stored yet, so its content cannot be checked.",
            ));
        }
        let ToRead {
            file,
            writers,
            reader,
            reader_kind,
            etag,
            ..
        } = found;
        // The head's own key: the path, or the staged object of a copy that takes longer.
        let key = Prefix::key(&file.head_object).map_err(|e| storage_refusal(&e))?;
        let request = KeyRequest {
            org_id: caller.org_id.to_string(),
            workspace_id: workspace_id.to_string(),
            principal_id: reader.id,
            object_id: VolumeId::from_uuid(volume_id).to_string(),
            prefix: key.clone(),
            mode: AccessMode::Read,
            caller: KeyCaller::Client,
            member_id: None,
            support_id: new_support_id().to_string(),
        };
        let file_name = path.as_str().rsplit('/').next().unwrap_or_default();
        let url = self
            .backend
            .read_url(&request, &key, file_name, seconds)
            .await
            .map_err(|e| url_refusal(&e))?;
        let of = records::Of {
            volume_id,
            file_id: Some(file.file_id),
            path: Some(path.as_str()),
        };
        records::read(
            &self.store,
            (caller.org_id, workspace_id),
            recorder,
            READ_ACTION,
            (caller.principal_id, &reader_kind),
            of,
        )
        .await?;
        let read = FileRead {
            file: entry(file, &writers),
            url: url.into_string(),
        };
        Ok((read, etag))
    }

    async fn delete(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &str,
        if_version: Uuid,
        recorder: &Recorder,
    ) -> Result<DeleteAnswer, ApiError> {
        let path = FilePath::new(path).map_err(|e| path_refusal(&e))?;
        match self
            .delete_at(caller, workspace_id, volume_id, &path, if_version, recorder)
            .await
        {
            Ok(answer) => Ok(answer),
            Err(error) => {
                let of = records::Of {
                    volume_id,
                    file_id: None,
                    path: Some(path.as_str()),
                };
                let tenant = (caller.org_id, workspace_id);
                Err(
                    records::change_failed(&self.store, tenant, recorder, &DELETE_FILE, of, error)
                        .await,
                )
            }
        }
    }

    async fn delete_at(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        volume_id: Uuid,
        path: &FilePath,
        if_version: Uuid,
        recorder: &Recorder,
    ) -> Result<DeleteAnswer, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(failed)?;
        files::volume_at(&mut tx, volume_id)
            .await
            .map_err(failed)?
            .ok_or_else(ApiError::not_found)?;
        uploader_of(&mut tx, caller.principal_id).await?;
        let deleted =
            match files::delete(&mut tx, volume_id, path, if_version, caller.principal_id).await {
                Ok(deleted) => deleted,
                Err(HandleError::Changed) => {
                    let refusal = ApiError::new(
                        ErrorCode::Conflict,
                        "The file was changed by another write.",
                    )
                    .with_hint("Read the file's current version, then delete it with that.");
                    return Err(match HandleError::Changed.class() {
                        Some(class) => refusal.with_class(class, None),
                        None => refusal,
                    });
                }
                Err(HandleError::Store(e)) => return Err(failed(e)),
                // No such file. The others are a write's, not a delete's.
                Err(_) => return Err(ApiError::not_found()),
            };
        let of = records::Of {
            volume_id,
            file_id: Some(deleted.file_id),
            path: Some(path.as_str()),
        };
        records::changed(&mut tx, recorder, &DELETE_FILE, of).await?;
        tx.commit().await.map_err(failed)?;
        Ok(DeleteAnswer {
            file_id: FileId::from_uuid(deleted.file_id),
            version: deleted.version_token,
        })
    }
}

/// The path a page token resumes after.
fn after_of(key: &[serde_json::Value]) -> Result<String, ApiError> {
    match key {
        [serde_json::Value::String(path)] if !path.contains('\0') => Ok(path.clone()),
        _ => Err(refused(
            "The page token is not one this server wrote.",
            "page_token",
            "is not valid",
        )),
    }
}

/// The principals that wrote the heads of `found`, as answers name them.
pub(crate) async fn writers(
    tx: &mut TenantTx,
    found: &[File],
) -> Result<BTreeMap<Uuid, PrincipalRef>, StoreError> {
    principals(tx, found.iter().filter_map(|f| f.modified_by)).await
}

/// The principals `ids`, as answers name them; one whose row is gone is left out.
pub(crate) async fn principals(
    tx: &mut TenantTx,
    ids: impl Iterator<Item = Uuid>,
) -> Result<BTreeMap<Uuid, PrincipalRef>, StoreError> {
    let ids: Vec<Uuid> = ids.collect::<BTreeSet<_>>().into_iter().collect();
    let read: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, kind, name FROM principals WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?;
    read.into_iter()
        .map(|(id, kind, name)| Ok((id, principal(id, &kind, name)?)))
        .collect()
}

/// A `principals` row as answers name it: an agent's id is a service principal's (`sp_...`), its kind its own.
pub(crate) fn principal(id: Uuid, kind: &str, name: String) -> Result<PrincipalRef, StoreError> {
    let service = || ServicePrincipalId::from_uuid(id).to_string();
    let (kind, id) = match kind {
        "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
        "service" => (PrincipalKind::ServicePrincipal, service()),
        "agent" => (PrincipalKind::Agent, service()),
        "team" => (PrincipalKind::Team, TeamId::from_uuid(id).to_string()),
        other => return Err(StoreError::Schema(format!("a principal kind: {other}"))),
    };
    Ok(PrincipalRef {
        kind,
        id,
        name: Some(name),
    })
}

pub(crate) fn entry(file: File, writers: &BTreeMap<Uuid, PrincipalRef>) -> FileEntry {
    FileEntry {
        path: file.path,
        file_id: FileId::from_uuid(file.file_id),
        // The column's check keeps it from being negative.
        size: u64::try_from(file.size).unwrap_or_default(),
        version: file.version_token,
        modified_at: file.modified_at.to_string(),
        modified_by: file.modified_by.and_then(|id| writers.get(&id).cloned()),
    }
}

pub(crate) fn refused(message: &str, field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

/// The `400` of a path no volume holds.
pub(crate) fn path_refusal(error: &VolumePathError) -> ApiError {
    field_path_refusal("path", error)
}

/// [`path_refusal`] for a path the request names `field`.
pub(crate) fn field_path_refusal(field: &str, error: &VolumePathError) -> ApiError {
    let refusal = refused(
        "The file's path is not one a volume holds.",
        field,
        &error.to_string(),
    );
    match error.class() {
        Some(class) => refusal.with_class(class, None),
        None => refusal,
    }
}

/// A store's or the driver's failure, without its text.
pub(crate) fn failed(error: impl Into<StoreError>) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(store_cause(&error.into()))
}

/// Mounts [`entries`] on `router`, answered from `files`. The router needs the access check.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_files<S, B>(router: ApiRouter<S>, files: &Files<B>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    B: StorageBackend + 'static,
{
    let router = upload_route::mount(router, files)?;
    let router = versions_route::mount(router, files)?;
    let router = restore_route::mount(router, files)?;
    let router = move_route::mount(router, files)?;
    let router = credentials_route::mount(router, files)?;
    let (files, reads, deletes) = (files.clone(), files.clone(), files.clone());
    let router = router.mount(
        &DELETE_FILE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol, path)): Path<(String, String, String)>,
              ApiQuery(query): ApiQuery<DeleteQuery>,
              recorder: Recorder| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            let volume: VolumeId = vol.parse().map_err(|e| HttpError(ApiError::from(e)))?;
            deletes
                .delete(
                    caller,
                    workspace_id,
                    volume.as_uuid(),
                    &path,
                    query.if_version,
                    &recorder,
                )
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )?;
    let router = router.mount(
        &READ_FILE,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol, path)): Path<(String, String, String)>,
              recorder: Recorder| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            let volume: VolumeId = vol.parse().map_err(|e| HttpError(ApiError::from(e)))?;
            reads
                .read(caller, workspace_id, volume.as_uuid(), &path, &recorder)
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )?;
    router.mount(
        &LIST_FILES,
        move |caller: Option<Extension<Caller>>,
              Path((ws, vol)): Path<(String, String)>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<ListQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let workspace_id = workspace_of(&ws).map_err(HttpError)?;
            let volume: VolumeId = vol.parse().map_err(|e| HttpError(ApiError::from(e)))?;
            files
                .list(
                    caller,
                    workspace_id,
                    volume.as_uuid(),
                    raw.as_deref(),
                    query,
                )
                .await
                .map(Json)
                .map_err(HttpError)
        },
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_writer_of_each_kind_has_its_own_prefix() -> Result<(), StoreError> {
        for (word, kind, prefix) in [
            ("person", PrincipalKind::Person, "usr_"),
            ("service", PrincipalKind::ServicePrincipal, "sp_"),
            ("agent", PrincipalKind::Agent, "sp_"),
            ("team", PrincipalKind::Team, "team_"),
        ] {
            let by = principal(Uuid::nil(), word, "n".to_owned())?;
            assert_eq!(by.kind, kind);
            assert!(by.id.starts_with(prefix), "{}", by.id);
        }
        assert!(principal(Uuid::nil(), "robot", String::new()).is_err());
        Ok(())
    }

    #[test]
    fn a_token_resumes_after_one_path_only() {
        assert_eq!(after_of(&[json!("raw/a")]).ok().as_deref(), Some("raw/a"));
        for key in [
            vec![],
            vec![json!(1)],
            vec![json!("a\0")],
            vec![json!("a"), json!("b")],
        ] {
            assert_eq!(
                after_of(&key).err().map(|e| e.code()),
                Some(ErrorCode::InvalidRequest),
                "{key:?}"
            );
        }
    }
}
