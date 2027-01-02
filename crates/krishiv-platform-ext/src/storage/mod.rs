// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The storage extension point: the [`StorageBackend`] trait and what it is asked.
//!
//! - [`AccessMode`] and [`Caller`]: the key modes.1 and the one `platformd` path each internal mode is bound to
//!   (isolation test 11).
//! - [`Prefix`]: the one normaliser of a key's prefix (a folder ending in `/` or one exact key, at most 512 bytes,
//!   IAM wildcards escaped), shared by the grant check and the policy template.
//! - [`KeyRequest`], [`VendedKey`], [`KeyGrant`]: what the catalog asks after its access check, and what it gets.
//! - [`policy`]: the session policy (lock 1) a `sts` backend sends with its `AssumeRole`.
//! - [`checksum`]: base64 and the S3 SHA-256 checksum shapes (a full digest, a one-part composite).
//! - [`folder`]: the `none` key mode on a `file://` root.
//! - [`sigv4`]: AWS Signature Version 4 for the `static` and `sts` backends.
//! - [`s3`]: an S3-compatible store behind an injected [`S3Transport`], and key mode `static` on it.
//! - [`sts`]: key mode `sts`, keys from `AssumeRole` scoped by lock 1, with the cutter's cache.
//! - [`KeyRecorder`]: where `sts` records each key before it hands it out.

pub mod checksum;
mod error;
pub mod folder;
mod limits;
mod mode;
mod object;
pub mod policy;
mod prefix;
mod read_url;
mod record;
pub mod s3;
pub mod sigv4;
pub mod sts;
pub mod upload;
mod xml;

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

pub use error::StorageError;
pub use mode::{AccessMode, Caller, KeyMode};
pub use object::HASH_RANGE;
pub use prefix::{BACKUPS_FOLDER, MAX_PREFIX_BYTES, Place, Prefix, Reserved};
pub use read_url::{ReadUrl, check_read_url};
pub use record::{KeyCut, KeyRecorder, RecordError};
pub use s3::{CopyChecksum, CopyGuard, HttpResponse, S3Store, S3Transport, StaticBackend};
pub use sts::StsBackend;
pub use upload::{
    MAX_PART_URL_SECS, MAX_UPLOAD_BYTES, MAX_UPLOAD_PARTS, PartSpec, PartUrl, StoredPart,
    UploadedPart, check_upload,
};

/// The shortest life of a key, and the default (`krishiv.platform.storage.keyTtl`): 900 seconds.
pub const KEY_TTL_FLOOR: jiff::SignedDuration = jiff::SignedDuration::from_secs(900);

/// A key request, built by the catalog after its access check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRequest {
    /// The owning organization of the object (the session's, or the sharing organization's for a share read).
    pub org_id: String,
    /// The object's workspace.
    pub workspace_id: String,
    /// The principal the key is for; keys are never shared between principals.
    pub principal_id: String,
    /// The table, volume or folder id the key is cut for.
    pub object_id: String,
    /// The normalised prefix under the root.
    pub prefix: Prefix,
    /// What the key may do under the prefix.
    pub mode: AccessMode,
    /// The `platformd` path or compute asking (test 11).
    pub caller: Caller,
    /// The compute member the key goes to, if any.
    pub member_id: Option<String>,
    /// The support id carried into the key's record.
    pub support_id: String,
}

/// A temporary key (an S3 access key with its session token).
#[derive(Clone, PartialEq, Eq)]
pub struct VendedKey {
    /// The access key id.
    pub access_key_id: String,
    /// The secret access key.
    pub secret_access_key: String,
    /// The session token; `None` for a `static` key.
    pub session_token: Option<String>,
    /// When the key stops working; `None` for a `static` key.
    pub expires_at: Option<jiff::Timestamp>,
}

impl std::fmt::Debug for VendedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VendedKey")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What a key request gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyGrant {
    /// Key mode `none`: no key; the compute sees the root.
    None,
    /// A key for the request (`static`: the one configured key; `sts`: a key scoped by lock 1).
    Key(VendedKey),
}

/// One object found by [`StorageBackend::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEntry {
    /// The object's key under the root.
    pub key: String,
    /// Its size in bytes.
    pub size: u64,
}

/// One object version of a versioned bucket, found by [`StorageBackend::list_versions`]. Delete markers are
/// not listed: they hold no bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectVersion {
    /// The object's key under the root.
    pub key: String,
    /// Its store version id (`null` for an object written before the bucket kept versions).
    pub version_id: String,
    /// Its size in bytes.
    pub size: u64,
    /// Whether it is the key's current object.
    pub latest: bool,
}

/// One page of a version listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionPage {
    /// The versions of this page.
    pub versions: Vec<ObjectVersion>,
    /// Where the next page starts; `None` on the last one, so a listing that reached it was whole.
    pub next: Option<VersionCursor>,
}

/// Where a version listing continues: [`StorageBackend::list_versions`] gives one with each page but the last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionCursor {
    pub(crate) key_marker: String,
    pub(crate) version_id_marker: Option<String>,
}

impl VersionCursor {
    /// The cursor after `key_marker` (and `version_id_marker`, when the listing stopped inside a key), for a backend
    /// outside this crate.
    #[must_use]
    pub const fn new(key_marker: String, version_id_marker: Option<String>) -> Self {
        Self {
            key_marker,
            version_id_marker,
        }
    }

    /// The key the next page starts at.
    #[must_use]
    pub fn key_marker(&self) -> &str {
        &self.key_marker
    }

    /// The version of that key the next page starts after.
    #[must_use]
    pub fn version_id_marker(&self) -> Option<&str> {
        self.version_id_marker.as_deref()
    }
}

/// What [`StorageBackend::stat`] finds at one exact key (reads (i) and (ii)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectStat {
    /// The object's `ETag`, quoted as the store sent it (`"…"`, a multipart `"…-n"`); on a folder store the
    /// quoted lower-case hex of the file's SHA-256.
    pub etag: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its base64 SHA-256 (`x-amz-checksum-sha256`, a multipart object's composite `…-<parts>` as the store
    /// gives it); `None` when the store keeps none.
    pub checksum_sha256: Option<String>,
    /// Its store version id (`x-amz-version-id`), on a versioned bucket.
    pub version_id: Option<String>,
    /// Its `x-amz-meta-*` values (the catalog's `krishiv-copy`), names lower-cased without the `x-amz-meta-`
    /// start, sorted by name; a folder store keeps none, so it is empty there.
    pub metadata: Vec<(String, String)>,
}

/// What a store without URLs of its own refuses.
const NO_READ_URL: &str = "a read URL (the store has no HTTP endpoint)";

/// A store under the platform's storage root. The catalog calls it after its access check; content never passes
/// through it except the bounded cases of (server-side copies stay inside the store).
pub trait StorageBackend: Send + Sync {
    /// The key mode this backend runs.
    fn key_mode(&self) -> KeyMode;

    /// Cuts a key for `request`. Refuses a mode the caller may not ask for (test 11) before anything else.
    fn cut_key(
        &self,
        request: &KeyRequest,
    ) -> impl Future<Output = Result<KeyGrant, StorageError>> + Send;

    /// Lists the objects under `prefix`, in key order.
    fn list(
        &self,
        prefix: &Prefix,
    ) -> impl Future<Output = Result<Vec<ObjectEntry>, StorageError>> + Send;

    /// One page of the object versions under `prefix`, with the backend's own key; `after` is the last page's
    /// [`VersionPage::next`]. [`StorageError::Unsupported`] on a store that keeps no versions, this default's
    /// answer.
    fn list_versions(
        &self,
        prefix: &Prefix,
        after: Option<&VersionCursor>,
    ) -> impl Future<Output = Result<VersionPage, StorageError>> + Send {
        let _ = after;
        let refused = StorageError::Unsupported {
            what: "a version listing (the store keeps no versions)",
            key: prefix.to_string(),
        };
        async move { Err(refused) }
    }

    /// The first `max` objects under `prefix`, in key order; fewer only when there are no more. A backend whose
    /// store answers in pages overrides it, so a large folder is not listed whole.
    fn list_some(
        &self,
        prefix: &Prefix,
        max: usize,
    ) -> impl Future<Output = Result<Vec<ObjectEntry>, StorageError>> + Send {
        async move {
            let mut entries = self.list(prefix).await?;
            entries.truncate(max);
            Ok(entries)
        }
    }

    /// Reads the whole object at one exact key, at most `max` bytes of it, with the backend's own key.
    /// [`StorageError::NotFound`] when it is not there, [`StorageError::TooLargeToRead`] when it is larger;
    /// every other error is the store's.
    fn read(
        &self,
        key: &Prefix,
        max: u64,
    ) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;

    /// What is at one exact key, with the backend's own key, or `None` when nothing is. **Absence is decided by a
    /// list of the exact key**: the key is absent unless the one key listed first under it equals it; a key that
    /// is listed but gone by its `HEAD` is absent too.
    ///
    /// **Cost:** one list and one `HEAD` on S3; the folder store hashes the whole file for its `ETag` (fine at its
    /// sizes, but every commit's read pays it).
    fn stat(
        &self,
        key: &Prefix,
    ) -> impl Future<Output = Result<Option<ObjectStat>, StorageError>> + Send;

    /// The SHA-256 of the whole object at one exact key, at most `max` bytes, with the backend's own key, without
    /// holding the object: an S3 store reads it in ranges of [`HASH_RANGE`] (one `GetObject` each), the folder
    /// store streams the file. [`StorageError::NotFound`] when it is not there, [`StorageError::TooLargeToRead`]
    /// when it is larger.
    ///
    /// **Cost:** every byte of the object is read once, so a caller hashes only where no checksum answers.
    fn sha256(
        &self,
        key: &Prefix,
        max: u64,
    ) -> impl Future<Output = Result<[u8; 32], StorageError>> + Send;

    /// Exactly the `len` bytes from byte `offset` of the object at one exact key, with the backend's own key, for
    /// a caller that brings a large object over in pieces and knows its size and `etag` from [`Self::stat`]. No
    /// bytes for a `len` of 0. [`StorageError::NotFound`] when it is not there; [`StorageError::BadResponse`] when
    /// the object ends before `offset + len`, or on S3 when it no longer has `etag`.
    ///
    /// The folder store does **not** compare `etag`: it is the hash of the whole file, so each piece would cost the
    /// whole file. A caller there reads a key nothing writes twice, or hashes the bytes it brought over.
    ///
    /// **Cost:** one `GetObject` on S3; up to `len` bytes are held.
    fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;

    /// Whether this store's `ETag` is the SHA-256 of the object's bytes (the folder store), so two objects with
    /// the same `ETag` hold the same bytes. `false` on S3, where an `ETag` is not a content hash a caller may rely on.
    fn etag_is_content_sha256(&self) -> bool {
        false
    }

    /// Writes `body` to the new exact key `key` with the key cut for `request` (the `commit` cut for the request's
    /// organization); `key` lies under the `metadata/` folder of its prefix, or is one page of the result share whose
    /// folder is the prefix ([`AccessMode::ShareWrite`]). What that key is follows the key mode:
    /// `sts` a key scoped by lock 1, so not the backend's own; `static` the one configured key ([`KeyGrant::Key`]), the
    /// backend's own, so there only [`check_put_new`] keeps the write in its folder; the folder store no key at all.
    /// Refused with [`StorageError::AlreadyExists`] when the object exists. Cutting the key and writing together take
    /// at most [`WRITE_TIMEOUT`], then [`StorageError::KeyTimeout`] while the key is being cut and
    /// [`StorageError::WriteTimeout`] after it.
    ///
    /// **What a failure leaves** ([`StorageError::write_is_unknown`], for the caller's `refused_commits`): after
    /// `WriteTimeout` and [`StorageError::WriteUnknown`] the object may be there, now or later. After every other
    /// error this call wrote nothing: [`check_put_new`]'s, the cut's, `AlreadyExists`, and a put the store
    /// refused with a 4xx (but a 408). One of those is S3's `409 ConditionalRequestConflict`, two writers of one
    /// key at once: [`StorageError::Refused`] with that status, and the retryable one.
    fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<(), StorageError>> + Send;

    /// Reads one page of a result share, at most `max` bytes, with the key cut for `request`: in the `sts` mode a key
    /// that reads that one share's folder and nothing else, elsewhere the backend's own, so there only
    /// [`check_read_share`] keeps the read in the folder. Errors as [`read`](Self::read) and the check's.
    fn read_share(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        max: u64,
    ) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send {
        async move {
            check_read_share(request, key)?;
            self.cut_key(request).await?;
            self.read(key, max).await
        }
    }

    /// Deletes every object of one result share, the folder `o/<org>/w/<ws>/v/<volume>/shares/<share>/`, with the
    /// backend's own key: no share key deletes. A folder with nothing in it is no error, so a removal that was cut off
    /// can be repeated.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for anything but one share's folder, with nothing asked of the store; the store's
    /// errors of the listing and the deletes.
    fn remove_share(
        &self,
        folder: &Prefix,
    ) -> impl Future<Output = Result<(), StorageError>> + Send {
        async move {
            check_share_folder(folder)?;
            for entry in self.list(folder).await? {
                self.delete(&Prefix::key(&entry.key)?).await?;
            }
            Ok(())
        }
    }

    /// Deletes one exact key; a key that is not there is not an error.
    fn delete(&self, key: &Prefix) -> impl Future<Output = Result<(), StorageError>> + Send;

    /// Deletes one exact key only while it holds the object whose `ETag` is `etag` (quoted, as the store sent it):
    /// whether it did; `false` when another object, or none, is there. An S3 store sends the delete with
    /// `If-Match`. **A store may ignore that header**, and this default reads the key
    /// and then deletes it, so a caller compares [`StorageBackend::stat`] first and a write in between can still
    /// be deleted (kept as a noncurrent version where the store has versions).
    fn delete_match(
        &self,
        key: &Prefix,
        etag: &str,
    ) -> impl Future<Output = Result<bool, StorageError>> + Send {
        async move {
            if self.stat(key).await?.is_none_or(|found| found.etag != etag) {
                return Ok(false);
            }
            self.delete(key).await?;
            Ok(true)
        }
    }

    /// [`StorageBackend::delete_match`], not sent once `deadline` has passed ([`StorageError::Expired`]).
    fn delete_match_by(
        &self,
        key: &Prefix,
        etag: &str,
        deadline: Option<&CopyDeadline>,
    ) -> impl Future<Output = Result<bool, StorageError>> + Send {
        async move {
            if let Some(deadline) = deadline {
                deadline.check(key.as_str())?;
            }
            self.delete_match(key, etag).await
        }
    }

    /// How long a write of this store can still land after its caller's lease ended or its answer was lost, as far
    /// as the store's own time limit on that request goes; zero where the store checks the deadline itself. A worker
    /// that takes work over waits this long first. A request the store already holds can land later still.
    fn late_write_window(&self) -> Duration {
        Duration::ZERO
    }

    /// Copies one exact key to another inside the store as `request` says: by default to a new key only,
    /// with no metadata of its own. Answers the target's `ETag` and store version where the store has them.
    fn copy_with(
        &self,
        request: &CopyRequest,
    ) -> impl Future<Output = Result<Copied, StorageError>> + Send;

    /// [`StorageBackend::copy_with`], the target not written once `deadline` has passed
    /// ([`StorageError::Expired`]). This default looks once, before the copy starts; the stores of this crate look
    /// again right before the write of the target.
    fn copy_by(
        &self,
        request: &CopyRequest,
        deadline: Option<&CopyDeadline>,
    ) -> impl Future<Output = Result<Copied, StorageError>> + Send {
        async move {
            if let Some(deadline) = deadline {
                deadline.check(request.target.as_str())?;
            }
            self.copy_with(request).await
        }
    }

    /// Starts an upload in parts onto the staging key `key`, each part to carry its own SHA-256 and the
    /// object to get the store's composite; the upload id. Every upload call is checked by [`check_upload`]
    /// and signed with a key cut for `request` (mode `write` on `key` alone).
    /// [`StorageError::NoPublicAddress`] as in [`StorageBackend::part_url`]: nobody could send its parts.
    fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> impl Future<Output = Result<String, StorageError>> + Send;

    /// A pre-signed URL for `part` of the upload, signing the part's size (`content-length`) and SHA-256, valid
    /// `expires_secs` (at most [`MAX_PART_URL_SECS`]). [`StorageError::Unsupported`] on a store with no URL of
    /// its own (the folder store: parts go through [`StorageBackend::put_part`]);
    /// [`StorageError::NoPublicAddress`] on one whose address its URLs' holders cannot reach.
    fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> impl Future<Output = Result<PartUrl, StorageError>> + Send;

    /// A pre-signed URL that writes one new object of `size` bytes with the SHA-256 `checksum_sha256` (base64) at the
    /// staging key `key`: one `PutObject` that fails when the key is there, signed with a key cut for `request` (mode
    /// `write` on `key` alone) and valid `expires_secs` (at most [`MAX_PART_URL_SECS`]). The size, the checksum and
    /// the create-only condition are signed, so the store takes no other bytes and no second write.
    /// [`StorageError::Unsupported`] on a store with no URL of its own, this default's answer;
    /// [`StorageError::NoPublicAddress`] as in [`StorageBackend::part_url`].
    fn put_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        size: u64,
        checksum_sha256: &str,
        expires_secs: u32,
    ) -> impl Future<Output = Result<PartUrl, StorageError>> + Send {
        let _ = (size, checksum_sha256, expires_secs);
        let answer = check_upload(request, key).and_then(|()| {
            Err(StorageError::Unsupported {
                what: "a PUT URL (a folder has no HTTP endpoint)",
                key: key.to_string(),
            })
        });
        async move { answer }
    }

    /// Whether [`StorageBackend::read_url`] can give a URL for `key` at all, without cutting a key or sending a request:
    /// for a caller with something to wait for before it asks for the URL. `Ok` does not promise a URL:
    /// [`StorageBackend::read_url`] may still refuse the key. A backend that overrides one of the two overrides both.
    ///
    /// # Errors
    /// [`StorageError::Unsupported`] on a store with no URL of its own, this default's answer;
    /// [`StorageError::NoPublicAddress`] as in [`StorageBackend::part_url`].
    fn gives_read_urls(&self, key: &Prefix) -> Result<(), StorageError> {
        Err(StorageError::Unsupported {
            what: NO_READ_URL,
            key: key.to_string(),
        })
    }

    /// A pre-signed URL that reads the object at the exact key `key` as a download named `file_name`, signed with a
    /// key cut for `request` (mode `read` on `key` alone) and valid `expires_secs` (at most [`MAX_PART_URL_SECS`]).
    /// The object is not looked for: a key with nothing at it answers the URL's reader `404`.
    /// [`StorageError::Unsupported`] on a store with no URL of its own, this default's answer;
    /// [`StorageError::NoPublicAddress`] as in [`StorageBackend::part_url`].
    fn read_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        file_name: &str,
        expires_secs: u32,
    ) -> impl Future<Output = Result<ReadUrl, StorageError>> + Send {
        let _ = (file_name, expires_secs);
        let answer = check_read_url(request, key).and_then(|()| {
            Err(StorageError::Unsupported {
                what: NO_READ_URL,
                key: key.to_string(),
            })
        });
        async move { answer }
    }

    /// Sends `body` as part `part` of the upload, with its SHA-256.
    fn put_part(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<UploadedPart, StorageError>> + Send;

    /// The parts the store holds of the upload, by rising number, each the last one sent under its number. An upload
    /// completed, aborted or never started is [`StorageError::Refused`] with `404 NoSuchUpload`.
    fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> impl Future<Output = Result<Vec<StoredPart>, StorageError>> + Send;

    /// Completes the upload from `parts` (rising part numbers) as a new object, create-only
    /// ([`StorageError::AlreadyExists`]). After [`StorageError::write_is_unknown`] the object may be there; the
    /// commit's own read of the staging key decides.
    fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> impl Future<Output = Result<(), StorageError>> + Send;

    /// Aborts the upload and drops its parts; one already gone is aborted all the same.
    fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> impl Future<Output = Result<(), StorageError>> + Send;

    /// [`StorageBackend::copy_with`] of the current `source` to a new key `target`, refusing to replace an
    /// existing one.
    fn copy(
        &self,
        source: &Prefix,
        target: &Prefix,
    ) -> impl Future<Output = Result<Copied, StorageError>> + Send {
        let request = CopyRequest::new(source.clone(), target.clone());
        async move { self.copy_with(&request).await }
    }
}

/// When a caller's right to write a target ends: a lease's end. Its clones share it, so a renewal moves the end of
/// copies already running. A store looks at it just before the request or rename that writes the target.
///
/// The end is kept on both clocks: the monotonic one stands still while the machine sleeps, and a lease that
/// other workers read runs on the wall clock.
#[derive(Debug, Clone)]
pub struct CopyDeadline(Arc<Mutex<Option<Moment>>>);

/// One instant on the monotonic and the wall clock.
#[derive(Debug, Clone, Copy)]
pub struct Moment(Instant, SystemTime);

impl Moment {
    /// Now: take it **before** the claim or renewal is sent.
    #[must_use]
    pub fn now() -> Self {
        Self(Instant::now(), SystemTime::now())
    }

    fn after(self, lease: Duration) -> Option<Self> {
        Some(Self(self.0.checked_add(lease)?, self.1.checked_add(lease)?))
    }
}

impl CopyDeadline {
    /// `lease` after `sent`.
    #[must_use]
    pub fn new(sent: Moment, lease: Duration) -> Self {
        Self(Arc::new(Mutex::new(sent.after(lease))))
    }

    /// Moves the end to `lease` after `sent`, unless [`Self::end`] ran.
    pub fn renew(&self, sent: Moment, lease: Duration) {
        let mut until = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if until.is_some() {
            *until = sent.after(lease);
        }
    }

    /// Ends it now and for good: the lease is lost, or the work that held it is dropped.
    pub fn end(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Refuses the write of `key` once the end has passed on either clock.
    ///
    /// # Errors
    /// [`StorageError::Expired`].
    pub fn check(&self, key: &str) -> Result<(), StorageError> {
        let until = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match until {
            Some(Moment(instant, wall)) if Instant::now() < instant && SystemTime::now() < wall => {
                Ok(())
            }
            _ => Err(StorageError::Expired {
                key: key.to_owned(),
            }),
        }
    }
}

/// Equal when they are the same lease's end.
impl PartialEq for CopyDeadline {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CopyDeadline {}

/// One server-side copy. The target takes its `Content-Type` from the source and its `x-amz-meta-*` from
/// [`CopyRequest::metadata`] only: **the source's metadata is never carried**, since a client wrote the staging
/// source with its own key and would choose them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRequest {
    /// The exact source key.
    pub source: Prefix,
    /// The source's store version id (the keeper's, `net_restore`'s and `version_copy`'s copies); `None` copies
    /// the current object.
    pub source_version: Option<String>,
    /// The source `ETag` the caller judged, quoted as the store sent it (`"…"`, a multipart `"…-n"`): the
    /// `HEAD` and the part copy are conditional on it. `None` takes the `HEAD`'s own.
    pub source_etag: Option<String>,
    /// The exact target key.
    pub target: Prefix,
    /// What the target must be for the copy to land.
    pub target_condition: TargetCondition,
    /// The `x-amz-meta-*` values the catalog sets on the target (`krishiv-copy`), names without the
    /// `x-amz-meta-` start: lower-case ASCII letters, digits and `-`; values printable ASCII.
    pub metadata: Vec<(String, String)>,
}

impl CopyRequest {
    /// A copy of the current `source` to the new key `target`, no metadata.
    #[must_use]
    pub fn new(source: Prefix, target: Prefix) -> Self {
        Self {
            source,
            source_version: None,
            source_etag: None,
            target,
            target_condition: TargetCondition::Absent,
            metadata: Vec::new(),
        }
    }
}

/// The destination condition of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetCondition {
    /// The target key must not exist (`If-None-Match: *`); refused with [`StorageError::AlreadyExists`].
    Absent,
    /// The target must be the object with this `ETag`, quoted as the store sent it (`If-Match`, the row's
    /// `copied_etag`); refused with [`StorageError::TargetChanged`], also when the target is gone.
    Etag(String),
}

/// What a copy made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copied {
    /// The target's `ETag` (the multipart form `<hex>-1` for a part copy); `None` on a folder store.
    pub etag: Option<String>,
    /// The target's store version id (`x-amz-version-id`), on a versioned bucket.
    pub version_id: Option<String>,
}

/// The longest a [`StorageBackend::put_new`] takes.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// `write`, stopped after [`WRITE_TIMEOUT`].
async fn within_write_timeout(
    key: &Prefix,
    write: impl Future<Output = Result<(), StorageError>> + Send,
) -> Result<(), StorageError> {
    tokio::time::timeout(WRITE_TIMEOUT, write)
        .await
        .unwrap_or_else(|_| {
            Err(StorageError::WriteTimeout {
                key: key.to_string(),
            })
        })
}

/// The shape of a key the task-log writes take: `o/<org>/w/<ws>/v/<volume>/jobs/<run>/<task>/<attempt>/<chunk>`,
/// every segment non-empty and none starting with `.`. `platformd`'s `task_logs` builds it; change the two together.
fn check_log_chunk(key: &Prefix) -> Result<(), StorageError> {
    let parts: Vec<&str> = key.as_str().split('/').collect();
    let fits = matches!(
        parts.as_slice(),
        ["o", org, "w", ws, "v", volume, "jobs", run, task, attempt, chunk]
            if [org, ws, volume, run, task, attempt, chunk]
                .iter()
                .all(|s| !s.is_empty() && !s.starts_with('.'))
    );
    if fits && !key.is_folder() {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "one chunk of a task log, o/<org>/w/<ws>/v/<volume>/jobs/<run>/<task>/<attempt>/<chunk>",
        })
    }
}

/// The shape of the folder the removal of a run's logs takes: `o/<org>/w/<ws>/v/<volume>/jobs/<run>/`, every segment
/// non-empty and none starting with `.`, so it reaches the logs of one run and nothing beside them.
fn check_run_logs(folder: &Prefix) -> Result<(), StorageError> {
    let parts: Vec<&str> = folder.as_str().split('/').collect();
    let fits = matches!(
        parts.as_slice(),
        ["o", org, "w", ws, "v", volume, "jobs", run, ""]
            if [org, ws, volume, run]
                .iter()
                .all(|s| !s.is_empty() && !s.starts_with('.'))
    );
    if fits && folder.is_folder() {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: folder.to_string(),
            expected: "the logs of one run, o/<org>/w/<ws>/v/<volume>/jobs/<run>/",
        })
    }
}

/// The check every backend runs first in [`StorageBackend::put_new`], so it holds in the key modes with no lock 1
/// too: the request's mode is `commit`, `key` is one exact key, and it lies under the `metadata/` folder of the
/// request's prefix (a folder), which is what a `commit` key covers. The other mode it takes is `share_write`, whose
/// key is a page of the one share the request names. The caller is checked by the cut.
///
/// # Errors
/// [`StorageError::ModeRefused`], [`StorageError::WrongShape`] or [`StorageError::OutsideKey`].
pub fn check_put_new(request: &KeyRequest, key: &Prefix) -> Result<(), StorageError> {
    if request.mode == AccessMode::ShareWrite {
        return check_share_page(request, key);
    }
    if request.mode != AccessMode::Commit {
        return Err(StorageError::ModeRefused {
            mode: request.mode,
            caller: request.caller,
        });
    }
    if key.is_folder() {
        return Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "one exact key",
        });
    }
    if !request.prefix.is_folder() {
        return Err(StorageError::WrongShape {
            prefix: request.prefix.to_string(),
            expected: "a folder",
        });
    }
    let in_metadata = key
        .as_str()
        .strip_prefix(request.prefix.as_str())
        .is_some_and(|rest| rest.starts_with("metadata/"));
    if in_metadata {
        Ok(())
    } else {
        Err(StorageError::OutsideKey {
            key: key.to_string(),
            prefix: request.prefix.to_string(),
        })
    }
}

/// The check every backend runs first in [`StorageBackend::read_share`], for the key modes with no lock 1 too: the
/// request's mode is `share_read` and `key` is a page of the one share the request names.
///
/// # Errors
/// [`StorageError::ModeRefused`], [`StorageError::WrongShape`] or [`StorageError::OutsideKey`].
pub fn check_read_share(request: &KeyRequest, key: &Prefix) -> Result<(), StorageError> {
    if request.mode == AccessMode::ShareRead {
        check_share_page(request, key)
    } else {
        Err(StorageError::ModeRefused {
            mode: request.mode,
            caller: request.caller,
        })
    }
}

/// `folder` is the folder of one result share.
fn check_share_folder(folder: &Prefix) -> Result<(), StorageError> {
    if folder.place() == Place::ShareFolder {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: folder.to_string(),
            expected: "the folder of one result share, o/<org>/w/<ws>/v/<volume>/shares/<share>/",
        })
    }
}

/// `key` is `page-<n>.json` directly in the share folder `request` names.
fn check_share_page(request: &KeyRequest, key: &Prefix) -> Result<(), StorageError> {
    check_share_folder(&request.prefix)?;
    let Some(name) = key.as_str().strip_prefix(request.prefix.as_str()) else {
        return Err(StorageError::OutsideKey {
            key: key.to_string(),
            prefix: request.prefix.to_string(),
        });
    };
    let page = name
        .strip_prefix("page-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if page {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "a page of a result share, page-<n>.json",
        })
    }
}

/// The shape of a key `put_new_data` writes, on a folder and on S3: `o/<org>/w/<ws>/c/<catalog>/t/<table>/data/<name>`,
/// every segment non-empty, `name` one segment not starting with `.` (so no `.` or `..` and no temporary name).
/// platformd's `managed::data_key` builds the same shape with UUID segments; change the two together.
fn check_put_new_data(key: &Prefix) -> Result<(), StorageError> {
    let parts: Vec<&str> = key.as_str().split('/').collect();
    let fits = matches!(
        parts.as_slice(),
        ["o", org, "w", ws, "c", catalog, "t", table, "data", name]
            if [org, ws, catalog, table, name].iter().all(|s| !s.is_empty())
                && !name.starts_with('.')
    );
    if fits && !key.is_folder() {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "one data file of a catalog table, o/<org>/w/<ws>/c/<catalog>/t/<table>/data/<name>",
        })
    }
}

/// The shape of a key `put_staged_events` writes, on a folder and on S3: a file directly under
/// [`EVENT_STAGING_PREFIX`](crate::EVENT_STAGING_PREFIX), its name not starting with `.`.
fn check_staged_events(key: &Prefix) -> Result<(), StorageError> {
    let name = key.as_str().strip_prefix(crate::EVENT_STAGING_PREFIX);
    if name.is_some_and(|n| !n.is_empty() && !n.contains('/') && !n.starts_with('.')) {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "one file of staged events, system/product_events/_staging/<name>",
        })
    }
}

/// The check every backend runs first in [`StorageBackend::cut_key`]: the mode is open to the caller (test 11),
/// and a client key stays out of the volumes' `.staging/` and `.versions/`.
///
/// A client mode (`read`, `write`, `write_files`, `delete_files`) is refused on a folder above volume roots
/// ([`Place::AboveVolumes`]: no deny can name every volume's two folders under it without also naming a user's
/// folders of those names), and inside the two folders ([`Place::VolumeReserved`]) on anything but one exact key
/// in `read` (either folder) or `write` (`.staging/` only): those are `platformd`'s own `HEAD` of a staging key
/// or read of a kept version, and a write handle's create-only put. `.versions/` is written only by the copy
/// worker and the keeper, whose 412 on a version name counts as their own earlier copy, so a client `write` there
/// could plant the bytes a restore serves. **Which client asks for those exact keys is the catalog's check, not
/// the backend's**: [`Caller::Client`] does not tell `platformd` from a person (ST-T15g brings the callers that
/// do). A volume root's own key carries the denies (`policy.rs`).
///
/// No client key of any mode reaches the installation's backups ([`Prefix::is_backups`]).
///
/// # Errors
/// [`StorageError::ModeRefused`] when the caller may not ask for the mode; [`StorageError::ReservedPrefix`] for a
/// client key above volume roots, inside a volume's reserved folders, in a workspace's `_staging/` or in the backups'
/// folder, and for an [`Caller::Ingest`] key on anything but one load attempt's folder or a
/// [`Caller::ResultShare`] key on anything but one share's folder.
pub fn check_caller(request: &KeyRequest) -> Result<(), StorageError> {
    if !request.mode.allowed_from(request.caller) {
        return Err(StorageError::ModeRefused {
            mode: request.mode,
            caller: request.caller,
        });
    }
    let place = request.prefix.place();
    let refused = match request.caller {
        Caller::Client => client_refused(request, place),
        // Its two modes, `stage` and `read`, are both for one attempt's whole folder and nothing else.
        Caller::Ingest => place != Place::LoadAttempt,
        // One share's whole folder, so a key for one share reads and writes no other's.
        Caller::ResultShare => place != Place::ShareFolder,
        _ => false,
    };
    if refused {
        Err(StorageError::ReservedPrefix {
            prefix: request.prefix.to_string(),
            mode: request.mode,
        })
    } else {
        Ok(())
    }
}

/// Whether a client's key is refused for the place it names.
fn client_refused(request: &KeyRequest, place: Place) -> bool {
    match place {
        _ if request.prefix.is_backups() => true,
        Place::AboveVolumes | Place::LoadStaging | Place::LoadAttempt => true,
        Place::VolumeReserved(folder) => {
            request.prefix.is_folder()
                || !match request.mode {
                    AccessMode::Read => true,
                    AccessMode::Write => folder == Reserved::Staging,
                    _ => false,
                }
        }
        Place::VolumeRoot | Place::ShareFolder | Place::Other => false,
    }
}
