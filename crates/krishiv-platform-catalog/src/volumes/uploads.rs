// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Uploads in parts (D9): `files:upload` names the file's size and its parts ([`Plan`], checked before anything
//! else: "Bounded before the commit"), cuts a write handle that lives [`UPLOAD_LIFETIME`] and starts an upload
//! onto its staging key; the parts go by pre-signed URL, which signs the declared part's size and SHA-256 and is
//! made for a declared part only (or, on a store with none, through [`put_part`], which checks both itself);
//! `:complete` finishes the upload and makes the ordinary commit.2 step 2 with the 5 GB limit; `:abort` and
//! housekeeping's [`abort_stale`] abort by the upload id the handle keeps (no key mode lists uploads). So an
//! upload parks at most its declared size in staging.
//!
//! Every store call is signed with a key cut for one request: mode `write` on the handle's staging key alone, for
//! the volume, the handle's principal and [`Caller::Client`] (`write` is a client's mode only; housekeeping's
//! abort uses the same one-key cut the upload used). No store call runs inside a transaction.
//!
//! A crash between the store's start and recording the id leaves an upload nobody can name: the bucket's
//! `AbortIncompleteMultipartUpload` lifecycle rule removes it (a deployment requirement).

use crate::volumes::records;
use crate::volumes::upload_route::START_UPLOAD;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_types::ApiError;
use std::time::Duration;

use krishiv_platform_ext::storage::{
    AccessMode, Caller, KeyRequest, MAX_PART_URL_SECS, MAX_UPLOAD_BYTES, PartSpec, PartUrl, Prefix,
    StorageBackend, StorageError, UploadedPart, checksum,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{PersonId, PlatformId, PrincipalKind, ServicePrincipalId, VolumeId};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::quota;
use crate::volumes::commit_read::{self, CommitError, Target};
use crate::volumes::handles::{self, Committed, Cut, Handle, HandleError};
use crate::volumes::path::FilePath;

/// How long an upload's handle lives, so a 5 GB upload commits before its handle ends.
pub const UPLOAD_LIFETIME: Duration = Duration::from_hours(24);

/// The most parts one upload declares.
pub const MAX_PLAN_PARTS: usize = 1_000;

/// The least size of every part but the last (S3's own floor): 5 MiB.
pub const MIN_PART_BYTES: u64 = 5 * 1024 * 1024;

/// Why an upload's declared plan, or a part against it, was refused: a `400` before any part URL is
/// made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// The declared size is over [`MAX_UPLOAD_BYTES`].
    #[error("the file's size {size} is over the {limit}-byte limit")]
    TooLarge {
        /// The declared size.
        size: u64,
        /// [`MAX_UPLOAD_BYTES`].
        limit: u64,
    },
    /// No part, or more than [`MAX_PLAN_PARTS`].
    #[error("an upload declares 1 to 1000 parts, not {count}")]
    PartCount {
        /// The number of parts declared.
        count: usize,
    },
    /// The part numbers do not run 1..n in order with no gap.
    #[error("part {index} is numbered {number}: the parts run 1..n in order")]
    Numbering {
        /// The part's place in the list, from 1.
        index: usize,
        /// Its number.
        number: u16,
    },
    /// A part but the last is under [`MIN_PART_BYTES`].
    #[error("part {number} is {size} bytes: every part but the last is at least 5 MiB")]
    PartTooSmall {
        /// The part's number.
        number: u16,
        /// Its declared size.
        size: u64,
    },
    /// The parts' sizes do not sum to the file's size.
    #[error("the parts sum to {sum} bytes, not the file's {size}")]
    SizeMismatch {
        /// The sum of the parts' sizes.
        sum: u64,
        /// The declared size.
        size: u64,
    },
    /// A part's checksum is not a full SHA-256 (base64 of 32 bytes).
    #[error("part {number}'s checksum is not a base64 SHA-256")]
    Checksum {
        /// The part's number.
        number: u16,
    },
    /// A part number the upload did not declare.
    #[error("part {number} is not one of the upload's 1..{count}")]
    Undeclared {
        /// The number asked for.
        number: u16,
        /// The parts declared.
        count: usize,
    },
    /// A completion that does not name the declared parts 1..n, each once and in order.
    #[error("the completion does not name the upload's {count} parts in order")]
    PartsNamed {
        /// The parts declared.
        count: usize,
    },
    /// A part sent through the platform whose size or SHA-256 is not the declared one.
    #[error("part {number}'s bytes are not its declared size and SHA-256")]
    PartMismatch {
        /// The part's number.
        number: u16,
    },
}

impl PlanError {
    /// The error class of the platform API.
    #[must_use]
    pub const fn class(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } => "KRISHIV_FILE_TOO_LARGE",
            _ => "KRISHIV_UPLOAD_PLAN_INVALID",
        }
    }
}

/// An upload's declared size and parts, checked: parts 1..n with no gap, n at most [`MAX_PLAN_PARTS`], every part
/// but the last at least [`MIN_PART_BYTES`], the sizes summing to the file's size, at most [`MAX_UPLOAD_BYTES`],
/// each checksum a full SHA-256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    size: u64,
    parts: Vec<PartSpec>,
}

impl Plan {
    /// Checks a declared plan.
    ///
    /// # Errors
    /// The first [`PlanError`] the plan breaks: size, count, numbering, then each part in order, then the sum.
    pub fn new(size: u64, parts: Vec<PartSpec>) -> Result<Self, PlanError> {
        if size > MAX_UPLOAD_BYTES {
            return Err(PlanError::TooLarge {
                size,
                limit: MAX_UPLOAD_BYTES,
            });
        }
        let count = parts.len();
        if count == 0 || count > MAX_PLAN_PARTS {
            return Err(PlanError::PartCount { count });
        }
        let mut sum: u64 = 0;
        for (i, part) in parts.iter().enumerate() {
            let index = i + 1;
            if usize::from(part.number) != index {
                return Err(PlanError::Numbering {
                    index,
                    number: part.number,
                });
            }
            if index < count && part.size < MIN_PART_BYTES {
                return Err(PlanError::PartTooSmall {
                    number: part.number,
                    size: part.size,
                });
            }
            if checksum::full_sha256_digest(&part.checksum_sha256).is_none() {
                return Err(PlanError::Checksum {
                    number: part.number,
                });
            }
            sum = sum.saturating_add(part.size);
        }
        if sum != size {
            return Err(PlanError::SizeMismatch { sum, size });
        }
        Ok(Self { size, parts })
    }

    /// The file's declared size.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// The declared parts, numbered 1..n.
    #[must_use]
    pub fn parts(&self) -> &[PartSpec] {
        &self.parts
    }
}

/// Why an upload call was refused.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// The handle's refusal: [`HandleError::Absent`] also for another principal's handle or one with no
    /// upload, [`HandleError::Ended`] for one committed, void or expired.
    #[error(transparent)]
    Handle(#[from] HandleError),
    /// The declared plan's refusal, or a part's against it (a `400`).
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// The commit's refusal, [`CommitError::TooLarge`] among them.
    #[error(transparent)]
    Commit(#[from] CommitError),
    /// The store of objects failed or refused.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The call's audit record was not written, so nothing changed.
    #[error("the audit record was not written")]
    Record(Box<ApiError>),
}

impl From<sqlx::Error> for UploadError {
    fn from(e: sqlx::Error) -> Self {
        Self::Handle(HandleError::Store(e))
    }
}

impl UploadError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::Handle(e) => e.class(),
            Self::Plan(e) => Some(e.class()),
            Self::Commit(e) => e.class(),
            Self::Storage(_) | Self::Store(_) | Self::Record(_) => None,
        }
    }
}

/// Who calls, after the caller's access check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asker<'a> {
    /// The principal; an upload's later calls must be its own.
    pub principal_id: Uuid,
    /// Its kind, which names it in each key request.
    pub principal_kind: Uploader,
    /// The support id carried into each key's record.
    pub support_id: &'a str,
}

/// The kinds of principal that upload: a team or an agent holds no write handle of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploader {
    /// A person (`usr_...`).
    Person,
    /// A service principal (`sp_...`).
    ServicePrincipal,
}

impl Uploader {
    /// The uploader of a principal's kind; `None` for a team or an agent.
    #[must_use]
    pub const fn of(kind: PrincipalKind) -> Option<Self> {
        match kind {
            PrincipalKind::Person => Some(Self::Person),
            PrincipalKind::ServicePrincipal => Some(Self::ServicePrincipal),
            PrincipalKind::Team | PrincipalKind::Agent => None,
        }
    }

    /// Its value in `file_write_handles.principal_kind`.
    const fn column(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::ServicePrincipal => "service_principal",
        }
    }

    /// The uploader a `file_write_handles.principal_kind` value names.
    fn from_column(value: &str) -> Option<Self> {
        match value {
            "person" => Some(Self::Person),
            "service_principal" => Some(Self::ServicePrincipal),
            _ => None,
        }
    }

    /// `id` in TA4.11's prefixed form, as key requests carry it.
    fn id(self, id: Uuid) -> String {
        match self {
            Self::Person => PersonId::from_uuid(id).to_string(),
            Self::ServicePrincipal => ServicePrincipalId::from_uuid(id).to_string(),
        }
    }
}

/// An upload to start: the handle's cut without its lifetime, and the declared plan.
#[derive(Debug, Clone)]
pub struct Start<'a> {
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a FilePath,
    /// The token of the version the upload replaces; `None` for a new file.
    pub if_version: Option<Uuid>,
    /// As [`Cut::replace_head`].
    pub replace_head: bool,
    /// The declared size and parts, checked by [`Plan::new`] before the call.
    pub plan: &'a Plan,
}

/// A started upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// Its handle, ending [`UPLOAD_LIFETIME`] after the cut.
    pub handle: Handle,
    /// The store's upload id.
    pub upload_id: String,
}

/// Starts an upload (`files:upload`) of a checked [`Plan`]: cuts the handle, starts the upload on its staging
/// key, then records the upload id with the plan. A start the store refused voids the handle; a handle that ended
/// before the id was recorded gets its upload aborted and answers [`HandleError::Ended`].
///
/// # Errors
/// The cut's refusals ([`handles::cut`]); [`HandleError::OverQuota`]; [`HandleError::Ended`]; the store or the database failed.
pub async fn start<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &B,
    start: &Start<'_>,
    asker: &Asker<'_>,
) -> Result<Started, UploadError> {
    start_recorded(store, (org_id, workspace_id), backend, start, asker, None).await
}

/// [`start`], with `recorder`'s `file.upload` record written in the transaction that cuts the handle.
pub(crate) async fn start_recorded<B: StorageBackend>(
    store: &Store,
    (org_id, workspace_id): (Uuid, Uuid),
    backend: &B,
    start: &Start<'_>,
    asker: &Asker<'_>,
    recorder: Option<&Recorder>,
) -> Result<Started, UploadError> {
    let cut = Cut {
        volume_id: start.volume_id,
        path: start.path,
        principal_id: asker.principal_id,
        if_version: start.if_version,
        replace_head: start.replace_head,
        lifetime: UPLOAD_LIFETIME,
    };
    let mut tx = store.workspace(org_id, workspace_id).await?;
    // A first check, before anything is sent; the commit's decides. A replaced head's bytes are known only there.
    if !start.replace_head
        && let Some(schema) = quota::read_of(&mut tx, start.volume_id).await?
    {
        schema
            .admit(i64::try_from(start.plan.size()).unwrap_or(i64::MAX))
            .map_err(HandleError::from)?;
    }
    let handle = handles::cut_capped(&mut tx, &cut, UPLOAD_LIFETIME).await?;
    if let Some(recorder) = recorder {
        let of = records::Of {
            volume_id: start.volume_id,
            file_id: Some(handle.file_id),
            path: Some(start.path.as_str()),
        };
        records::changed(&mut tx, recorder, &START_UPLOAD, of)
            .await
            .map_err(|e| UploadError::Record(Box::new(e)))?;
    }
    tx.commit().await?;
    let at = Target {
        org_id,
        workspace_id,
        file_id: handle.file_id,
        handle_id: handle.id,
    };
    let (request, key) = key_request(&at, start.volume_id, &handle.staging_key, asker)?;
    let upload_id = match backend.start_upload(&request, &key).await {
        Ok(id) => id,
        Err(e) => {
            end_handle(store, &at).await?;
            return Err(e.into());
        }
    };
    let plan = start.plan;
    // The plan's bounds (5 GB, 1,000 parts) fit the columns: each size is at most 5 GB.
    let sizes: Vec<i64> = plan
        .parts()
        .iter()
        .map(|p| i64::try_from(p.size).unwrap_or(i64::MAX))
        .collect();
    let sha256: Vec<&str> = plan
        .parts()
        .iter()
        .map(|p| p.checksum_sha256.as_str())
        .collect();
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let recorded = sqlx::query(
        "UPDATE file_write_handles SET upload_id = $2, principal_kind = $3, upload_size = $4, \
         upload_part_sizes = $5, upload_part_sha256 = $6, updated_at = clock_timestamp(), \
         version = version + 1 WHERE id = $1 AND state = 'open' AND upload_id IS NULL",
    )
    .bind(handle.id)
    .bind(&upload_id)
    .bind(asker.principal_kind.column())
    .bind(i64::try_from(plan.size()).unwrap_or(i64::MAX))
    .bind(&sizes)
    .bind(&sha256)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    tx.commit().await?;
    if !recorded {
        backend.abort_upload(&request, &key, &upload_id).await?;
        return Err(HandleError::Ended.into());
    }
    Ok(Started { handle, upload_id })
}

/// A pre-signed URL for declared part `part` of the upload, signing the part's declared size and SHA-256, valid
/// until the handle ends and at most [`MAX_PART_URL_SECS`]. It may end sooner: it is signed with the key the
/// cutter hands out, which may have as little as 5 minutes left, so an answer of the API must not promise the
/// whole time.
///
/// # Errors
/// [`HandleError::Absent`], [`HandleError::Ended`]; [`PlanError::Undeclared`] for a part number outside the
/// plan's 1..n; [`StorageError::Unsupported`] on a store with no URLs (use [`put_part`]); the database failed.
pub async fn part_url<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    part: u16,
) -> Result<PartUrl, UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let spec = open.declared(part)?;
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    Ok(backend
        .part_url(&request, &key, &open.upload_id, &spec, open.url_secs())
        .await?)
}

/// [`part_url`] of every declared part, in order, from one read of the upload.
///
/// # Errors
/// As [`part_url`], but for [`PlanError::Undeclared`].
pub async fn part_urls<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
) -> Result<Vec<(u16, PartUrl)>, UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    let secs = open.url_secs();
    let mut urls = Vec::with_capacity(open.part_sizes.len());
    for number in open.numbers() {
        let spec = open.declared(number)?;
        let url = backend
            .part_url(&request, &key, &open.upload_id, &spec, secs)
            .await?;
        urls.push((number, url));
    }
    Ok(urls)
}

/// What a client that lost its state needs to go on with an open upload (D9 phase 2).
#[derive(Debug)]
pub struct Resume {
    /// The file's path in the volume.
    pub path: String,
    /// When the handle ends, in microseconds since the epoch.
    pub expires_at_micros: i64,
    /// The declared parts, 1..n.
    pub parts: Vec<PartSpec>,
    /// The parts the store holds as declared, with their `ETag`s, in order.
    pub stored: Vec<(u16, String)>,
    /// A URL for every other part, in order.
    pub missing: Vec<(u16, PartUrl)>,
}

/// The state of an open upload. A part counts as stored only when the store lists it with its declared size and
/// SHA-256; any other, also one listed with no checksum, gets a [`part_url`] and is sent again.
///
/// # Errors
/// [`HandleError::Absent`]; [`HandleError::Ended`], also for an upload the store no longer knows (completed with its
/// answer lost, or removed by the bucket's lifecycle rule); [`StorageError::Unsupported`] for a missing part on a
/// store with no URLs; the store or the database failed.
pub async fn resume<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
) -> Result<Resume, UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    let listed = match backend.list_parts(&request, &key, &open.upload_id).await {
        Ok(listed) => listed,
        Err(e) if upload_gone(&e) => return Err(HandleError::Ended.into()),
        Err(e) => return Err(e.into()),
    };
    let secs = open.url_secs();
    let (mut parts, mut stored, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for number in open.numbers() {
        let spec = open.declared(number)?;
        let held = listed.iter().find(|p| {
            p.number == number
                && p.size == spec.size
                && p.checksum_sha256.as_ref() == Some(&spec.checksum_sha256)
        });
        match held {
            Some(part) => stored.push((number, part.etag.clone())),
            None => {
                let url = backend
                    .part_url(&request, &key, &open.upload_id, &spec, secs)
                    .await?;
                missing.push((number, url));
            }
        }
        parts.push(spec);
    }
    Ok(Resume {
        path: open.path,
        expires_at_micros: open.expires_at_micros,
        parts,
        stored,
        missing,
    })
}

/// The file of the volume's handle `handle_id`, for a call that names the handle alone; `None` when the volume has
/// no such handle.
///
/// # Errors
/// The database failed.
pub async fn file_of(
    conn: &mut PgConnection,
    volume_id: Uuid,
    handle_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT h.file_id FROM file_write_handles h \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (h.org_id, h.workspace_id, h.file_id) \
         WHERE h.id = $1 AND f.volume_id = $2",
    )
    .bind(handle_id)
    .bind(volume_id)
    .fetch_optional(conn)
    .await
}

/// The path of file `file_id` of `volume_id`, deleted or not: an abort takes a new file's row away, and the calls on its handle
/// still have to be decided on its path. `None` when there is no such file.
///
/// # Errors
/// The database failed.
pub async fn path_of_upload(
    conn: &mut PgConnection,
    volume_id: Uuid,
    file_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT path FROM volume_files WHERE id = $1 AND volume_id = $2")
        .bind(file_id)
        .bind(volume_id)
        .fetch_optional(conn)
        .await
}

/// Sends declared part `part` through the backend itself (a store with no URLs of its own: the folder store),
/// after checking what its URL would sign: the body is the part's declared size and SHA-256.
///
/// The caller decides who may write: a route that serves this must first ask whether the caller writes the path of the
/// upload ([`path_of_upload`]), as the other upload routes do, so that a folder grant holds here too.
///
/// # Errors
/// As [`part_url`], but for [`StorageError::Unsupported`]; [`PlanError::PartMismatch`] for other bytes.
pub async fn put_part<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    part: u16,
    body: Vec<u8>,
) -> Result<UploadedPart, UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let spec = open.declared(part)?;
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    if u64::try_from(body.len()).ok() != Some(spec.size) {
        return Err(PlanError::PartMismatch { number: part }.into());
    }
    // A part may be 5 GB: its SHA-256 runs off the runtime's workers, as the folder store's own I/O does.
    let (body, digest) = tokio::task::spawn_blocking(move || {
        let digest = checksum::full_sha256(&body);
        (body, digest)
    })
    .await
    .map_err(|e| StorageError::Io {
        key: key.as_str().to_owned(),
        source: std::io::Error::other(e),
    })?;
    if digest != spec.checksum_sha256 {
        return Err(PlanError::PartMismatch { number: part }.into());
    }
    Ok(backend
        .put_part(&request, &key, &open.upload_id, part, body)
        .await?)
}

/// Completes the upload (`:complete`) with the 5 GB limit ([`MAX_UPLOAD_BYTES`]).
///
/// # Errors
/// As [`complete_within`].
pub async fn complete<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    parts: &[UploadedPart],
) -> Result<Committed, UploadError> {
    complete_within(store, backend, at, asker, parts, MAX_UPLOAD_BYTES).await
}

/// Completes the upload from `parts`, then makes the commit, refusing a file over `limit`
/// bytes (at most [`MAX_UPLOAD_BYTES`]). A completion whose answer was lost, an upload the store no longer
/// knows, or a staging key that exists already (S3 and MinIO answer a repeated completion's `If-None-Match: *`
/// with `412` before they look at the upload id: an earlier call completed it and its answer was lost) goes on to
/// the commit: its read of the staging key decides, as for any `412` on the handle's own create-only key
/// A staged object that can never commit (over the limit, another write since the
/// cut, or no checksum) or is over the schema's quota ends the handle and is deleted (when that delete fails, housekeeping's removal of an ended
/// handle's staging object does it).
///
/// # Errors
/// [`HandleError::Absent`], [`HandleError::Ended`]; the store's refusal of `parts`; the commit's refusals,
/// [`CommitError::TooLarge`], [`HandleError::Changed`], [`HandleError::ChecksumMissing`] and
/// [`CommitError::HandleEmpty`] among them; the store or the database failed.
pub async fn complete_within<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    parts: &[UploadedPart],
    limit: u64,
) -> Result<Committed, UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let (tx, committed) = finish(store, backend, at, asker, &open, parts, limit).await?;
    tx.commit().await?;
    Ok(committed)
}

/// [`complete`] from the parts' numbers and `ETag`s alone (the declared checksums complete them), with the commit's
/// transaction still open, so the route stores its answer with the change. Dropped, nothing is committed and a
/// repeated completion goes on from the staged object.
///
/// # Errors
/// As [`complete`]; [`PlanError::PartsNamed`] unless `etags` names the declared parts 1..n in order.
pub async fn complete_open<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    etags: &[(u16, String)],
) -> Result<(TenantTx, Committed), UploadError> {
    let open = open_upload(store, at, asker.principal_id, false).await?;
    let parts = open.named(etags)?;
    finish(store, backend, at, asker, &open, &parts, MAX_UPLOAD_BYTES).await
}

/// The store's completion and the commit, its transaction left open.
async fn finish<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
    open: &OpenUpload,
    parts: &[UploadedPart],
    limit: u64,
) -> Result<(TenantTx, Committed), UploadError> {
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    match backend
        .complete_upload(&request, &key, &open.upload_id, parts)
        .await
    {
        Ok(()) => {}
        Err(e) if e.write_is_unknown() || upload_gone(&e) || staged_already(&e) => {}
        Err(e) => return Err(e.into()),
    }
    let limit = limit.min(MAX_UPLOAD_BYTES);
    match commit_read::commit_open(store, backend, at, Some(limit)).await {
        Ok(done) => Ok(done),
        Err(
            refused @ (CommitError::TooLarge { .. }
            | CommitError::Handle(
                HandleError::Changed | HandleError::ChecksumMissing | HandleError::OverQuota(_),
            )),
        ) => {
            // The staged object can never commit, or would park bytes the quota does not admit: end the handle
            // (a no-op when another call ended it) and delete the object. Best-effort: an ended handle's staging object is housekeeping's to remove when
            // this fails.
            // Only the call that ended the handle deletes the object: when another call ended it first, that
            // call (or housekeeping) owns the object's removal.
            if end_handle(store, at).await? {
                let _: Result<(), StorageError> = backend.delete(&key).await;
            }
            Err(refused.into())
        }
        Err(e) => Err(e.into()),
    }
}

/// Aborts the upload (`:abort`) and ends its handle; an expired handle's upload is aborted all the same.
///
/// # Errors
/// [`HandleError::Absent`]; [`HandleError::Ended`] for a committed or void handle, also one a `:complete`
/// committed while this call ran (the file is live: the caller reloads); the store or the database failed.
pub async fn abort<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
) -> Result<(), UploadError> {
    abort_open(store, backend, at, asker)
        .await?
        .commit()
        .await?;
    Ok(())
}

/// [`abort`] with the transaction that ends the handle still open, so the route stores its answer with it. Dropped,
/// the handle stays open with its upload gone from the store, and a repeated abort ends it.
///
/// # Errors
/// As [`abort`].
pub async fn abort_open<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    asker: &Asker<'_>,
) -> Result<TenantTx, UploadError> {
    let open = open_upload(store, at, asker.principal_id, true).await?;
    let (request, key) = key_request(at, open.volume_id, &open.staging_key, asker)?;
    backend
        .abort_upload(&request, &key, &open.upload_id)
        .await?;
    // A `:complete` that committed between the read and here leaves no open handle: the file is live, so the
    // caller is told the handle ended, not that the upload was aborted.
    let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
    if handles::void(&mut tx, at.handle_id).await? {
        Ok(tx)
    } else {
        Err(HandleError::Ended.into())
    }
}

/// What one sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Swept {
    /// Uploads aborted and their handles ended by this sweep (not one a commit ended first).
    pub aborted: u64,
    /// Uploads whose abort failed: left for the next sweep.
    pub failed: u64,
}

/// Housekeeping: aborts up to `limit` uploads of the workspace whose handle expired while open, oldest first,
/// and ends their handles. An abort that fails is counted and left for the next sweep.
///
/// # Errors
/// The database failed.
pub async fn abort_stale<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &B,
    support_id: &str,
    limit: i64,
) -> Result<Swept, UploadError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let rows = sqlx::query(
        "SELECT h.id, h.file_id, h.principal_id, h.principal_kind, h.staging_key, h.upload_id, f.volume_id \
         FROM file_write_handles h \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (h.org_id, h.workspace_id, h.file_id) \
         WHERE h.state = 'open' AND h.upload_id IS NOT NULL AND h.expires_at < clock_timestamp() \
         ORDER BY h.expires_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut swept = Swept::default();
    for row in rows {
        let at = Target {
            org_id,
            workspace_id,
            file_id: row.try_get("file_id")?,
            handle_id: row.try_get("id")?,
        };
        let kind: String = row.try_get("principal_kind")?;
        let Some(principal_kind) = Uploader::from_column(&kind) else {
            // The column's check admits no other value.
            swept.failed += 1;
            continue;
        };
        let asker = Asker {
            principal_id: row.try_get("principal_id")?,
            principal_kind,
            support_id,
        };
        let staging_key: String = row.try_get("staging_key")?;
        let upload_id: String = row.try_get("upload_id")?;
        let (request, key) = key_request(&at, row.try_get("volume_id")?, &staging_key, &asker)?;
        if backend
            .abort_upload(&request, &key, &upload_id)
            .await
            .is_err()
        {
            swept.failed += 1;
            continue;
        }
        // A handle no longer open was ended by another call (a commit or a user's abort): not this sweep's abort.
        if end_handle(store, &at).await? {
            swept.aborted += 1;
        }
    }
    Ok(swept)
}

/// An open upload's row, read for one call.
struct OpenUpload {
    volume_id: Uuid,
    path: String,
    expires_at_micros: i64,
    staging_key: String,
    upload_id: String,
    /// Whole seconds until the handle ends (not positive: expired).
    secs_left: i64,
    /// The declared parts' sizes and SHA-256s, part i at index i - 1.
    part_sizes: Vec<i64>,
    part_sha256: Vec<String>,
}

impl OpenUpload {
    /// How long a part's URL is asked to live: the handle is open, so a second is left.
    fn url_secs(&self) -> u32 {
        u32::try_from(self.secs_left.clamp(1, i64::from(MAX_PART_URL_SECS)))
            .unwrap_or(MAX_PART_URL_SECS)
    }

    /// The declared parts' numbers, 1..n (n is at most [`MAX_PLAN_PARTS`]).
    fn numbers(&self) -> impl Iterator<Item = u16> + use<> {
        1..=u16::try_from(self.part_sizes.len()).unwrap_or(u16::MAX)
    }

    /// The parts a completion names by their `ETag`s, with the declared checksums.
    fn named(&self, etags: &[(u16, String)]) -> Result<Vec<UploadedPart>, PlanError> {
        if !etags.iter().map(|(number, _)| *number).eq(self.numbers()) {
            return Err(PlanError::PartsNamed {
                count: self.part_sizes.len(),
            });
        }
        etags
            .iter()
            .map(|(number, etag)| {
                Ok(UploadedPart {
                    number: *number,
                    etag: etag.clone(),
                    checksum_sha256: self.declared(*number)?.checksum_sha256,
                })
            })
            .collect()
    }

    /// Declared part `number`: [`PlanError::Undeclared`] outside 1..n.
    fn declared(&self, number: u16) -> Result<PartSpec, PlanError> {
        let undeclared = PlanError::Undeclared {
            number,
            count: self.part_sizes.len(),
        };
        let i = usize::from(number)
            .checked_sub(1)
            .ok_or(undeclared.clone())?;
        match (self.part_sizes.get(i), self.part_sha256.get(i)) {
            (Some(&size), Some(sha)) => Ok(PartSpec {
                number,
                size: u64::try_from(size).map_err(|_| undeclared)?,
                checksum_sha256: sha.clone(),
            }),
            _ => Err(undeclared),
        }
    }
}

/// Reads the upload of `at`'s handle: [`HandleError::Absent`] for no such handle of the file, a dropped volume,
/// another principal's handle or one with no upload; [`HandleError::Ended`] for one not open, or expired unless
/// `expired_ok`.
async fn open_upload(
    store: &Store,
    at: &Target,
    principal_id: Uuid,
    expired_ok: bool,
) -> Result<OpenUpload, UploadError> {
    let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
    let row = read_upload(&mut tx, at).await?;
    tx.commit().await?;
    let row = row.ok_or(HandleError::Absent)?;
    if row.try_get::<Uuid, _>("principal_id")? != principal_id {
        return Err(HandleError::Absent.into());
    }
    let Some(upload_id) = row.try_get::<Option<String>, _>("upload_id")? else {
        return Err(HandleError::Absent.into());
    };
    let secs_left: i64 = row.try_get("secs_left")?;
    // A file that came back or moved to the upload's path took it: no commit will find this one's file.
    let gave_way = row.try_get::<bool, _>("gave_way")?;
    if row.try_get::<String, _>("state")? != "open" || ((secs_left <= 0 || gave_way) && !expired_ok)
    {
        return Err(HandleError::Ended.into());
    }
    Ok(OpenUpload {
        volume_id: row.try_get("volume_id")?,
        path: row.try_get("path")?,
        expires_at_micros: row.try_get("expires_at_micros")?,
        staging_key: row.try_get("staging_key")?,
        upload_id,
        secs_left,
        part_sizes: row
            .try_get::<Option<Vec<i64>>, _>("upload_part_sizes")?
            .unwrap_or_default(),
        part_sha256: row
            .try_get::<Option<Vec<String>>, _>("upload_part_sha256")?
            .unwrap_or_default(),
    })
}

async fn read_upload(
    conn: &mut PgConnection,
    at: &Target,
) -> Result<Option<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT f.volume_id, f.path, h.staging_key, h.upload_id, h.state, h.principal_id, h.upload_part_sizes, \
                h.upload_part_sha256, f.deleted_at IS NOT NULL AND f.version_seq = 0 AS gave_way, \
                (extract(epoch FROM h.expires_at) * 1000000)::bigint AS expires_at_micros, \
                floor(extract(epoch FROM h.expires_at - clock_timestamp()))::bigint AS secs_left \
         FROM file_write_handles h \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (h.org_id, h.workspace_id, h.file_id) \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (f.org_id, f.workspace_id, f.volume_id) \
         WHERE h.id = $1 AND h.file_id = $2 AND o.deleted_at IS NULL",
    )
    .bind(at.handle_id)
    .bind(at.file_id)
    .fetch_optional(conn)
    .await
}

/// Voids the handle in its own transaction; whether it was open (`false`: another call ended it first).
async fn end_handle(store: &Store, at: &Target) -> Result<bool, UploadError> {
    let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
    let voided = handles::void(&mut tx, at.handle_id).await?;
    tx.commit().await?;
    Ok(voided)
}

/// The key request of an upload call: mode `write` on the staging key alone, the request's own prefix
/// ([`check_upload`](krishiv_platform_ext::storage::check_upload)).
fn key_request(
    at: &Target,
    volume_id: Uuid,
    staging_key: &str,
    asker: &Asker<'_>,
) -> Result<(KeyRequest, Prefix), StorageError> {
    let key = Prefix::key(staging_key)?;
    Ok((
        KeyRequest {
            org_id: at.org_id.to_string(),
            workspace_id: at.workspace_id.to_string(),
            principal_id: asker.principal_kind.id(asker.principal_id),
            object_id: VolumeId::from_uuid(volume_id).to_string(),
            prefix: key.clone(),
            mode: AccessMode::Write,
            caller: Caller::Client,
            member_id: None,
            support_id: asker.support_id.to_owned(),
        },
        key,
    ))
}

/// The staging key exists already: only this handle writes it, so an earlier completion of this upload made it.
const fn staged_already(e: &StorageError) -> bool {
    matches!(e, StorageError::AlreadyExists { .. })
}

/// The store no longer knows the upload (`404 NoSuchUpload`): completed or aborted already.
fn upload_gone(e: &StorageError) -> bool {
    matches!(e, StorageError::Refused { status: 404, code, .. } if code == "NoSuchUpload")
}
