// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The storage extension point's errors.

use std::time::Duration;

use super::{AccessMode, Caller, KeyMode, RecordError};

/// A storage failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StorageError {
    /// The prefix is not a normalised path under the root (empty, absolute, `.`/`..`, an empty segment or a
    /// control character).
    #[error("storage prefix {prefix:?} is not a normalised path: {reason}")]
    InvalidPrefix {
        /// The prefix as given.
        prefix: String,
        /// Why it was refused.
        reason: &'static str,
    },
    /// The prefix is longer than [`MAX_PREFIX_BYTES`](super::MAX_PREFIX_BYTES).
    #[error("storage prefix is {len} bytes, over the limit of {max}")]
    PrefixTooLong {
        /// Its length in bytes.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// The caller may not ask for the mode (isolation test 11).
    #[error("key mode {mode:?} is refused from {caller:?}")]
    ModeRefused {
        /// The mode asked for.
        mode: AccessMode,
        /// The caller that asked.
        caller: Caller,
    },
    /// The mode has no template in this edition (it belongs to a later item or the cloud cutter).
    #[error("key mode {mode:?} is not available in key mode {key_mode:?}")]
    ModeNotAvailable {
        /// The mode asked for.
        mode: AccessMode,
        /// The backend's key mode.
        key_mode: KeyMode,
    },
    /// A client key asked above volume roots, inside a volume's `.staging/` or `.versions/`, or in the backups' folder
    /// ([`super::check_caller`]).
    #[error(
        "a {mode:?} key on {prefix:?} would reach a folder only the platform uses (volumes' .staging/ and .versions/, backups)"
    )]
    ReservedPrefix {
        /// The prefix asked for.
        prefix: String,
        /// The mode asked for.
        mode: AccessMode,
    },
    /// An operation that needs one exact key was given a folder, or the other way round.
    #[error("storage path {prefix:?} must be {expected}")]
    WrongShape {
        /// The path given.
        prefix: String,
        /// What was expected (`"one exact key"` or `"a folder"`).
        expected: &'static str,
    },
    /// A copy's source is not there (a `404` of its `HEAD` or of the part copy: `NoSuchKey`, `NoSuchVersion`).
    #[error("storage object {key:?} to copy is not there")]
    SourceGone {
        /// The source key.
        key: String,
    },
    /// The caller's time to write `key` had passed ([`super::CopyDeadline`]): nothing was changed.
    #[error("storage object {key:?} was not written: the caller's time to write it had passed")]
    Expired {
        /// The target key.
        key: String,
    },
    /// A copy over an existing key found another object there than the one named (`If-Match` failed, or the
    /// key is gone).
    #[error("storage object {key:?} is not the object the copy was to replace")]
    TargetChanged {
        /// The target key.
        key: String,
    },
    /// The store cannot do what the request asks (a folder store has no versions and no `ETag`s).
    #[error("storage {what} is not supported on {key:?} by this store")]
    Unsupported {
        /// What was asked.
        what: &'static str,
        /// The key.
        key: String,
    },
    /// The store has no address its URLs' holders can reach, so it signs none.
    #[error("storage gives no URL for {key:?}: the store has no public address")]
    NoPublicAddress {
        /// The key.
        key: String,
    },
    /// A copy's target already exists (copies never replace an object).
    #[error("storage object {key:?} already exists")]
    AlreadyExists {
        /// The target key.
        key: String,
    },
    /// A copy's source changed between its `HEAD` and the part copy (`x-amz-copy-source-if-match` failed).
    #[error("storage object {key:?} changed while it was being copied")]
    SourceChanged {
        /// The source key.
        key: String,
    },
    /// A copy's source is larger than one `UploadPartCopy` takes.
    #[error("storage object {key:?} is {size} bytes, over the copy limit of {max}")]
    TooLargeToCopy {
        /// The source key.
        key: String,
        /// Its size.
        size: u64,
        /// The limit.
        max: u64,
    },
    /// An object to read is not there.
    #[error("storage object {key:?} is not there")]
    NotFound {
        /// The key.
        key: String,
    },
    /// An object to read is larger than the bound it was read with.
    #[error("storage object {key:?} is over the read limit of {max} bytes")]
    TooLargeToRead {
        /// The key.
        key: String,
        /// The bound.
        max: u64,
    },
    /// An object to write lies outside what its `commit` key covers (the table's `metadata/` folder).
    #[error("storage object {key:?} is outside the commit key's metadata/ folder of {prefix:?}")]
    OutsideKey {
        /// The object's key.
        key: String,
        /// The key request's prefix.
        prefix: String,
    },
    /// A write failed in a way that does not say whether it landed: no readable answer, a server error, or a
    /// folder store's failure after the name was made. See [`StorageError::write_is_unknown`].
    #[error("storage write of {key:?} may or may not have landed: {source}")]
    WriteUnknown {
        /// The key.
        key: String,
        /// The failure.
        #[source]
        source: Box<StorageError>,
    },
    /// A write got no answer within [`WRITE_TIMEOUT`](super::WRITE_TIMEOUT). See
    /// [`StorageError::write_is_unknown`].
    #[error("storage write of {key:?} got no answer in time")]
    WriteTimeout {
        /// The key.
        key: String,
    },
    /// A write's key was not cut within [`WRITE_TIMEOUT`](super::WRITE_TIMEOUT), so nothing was sent to the store.
    #[error("no key for the storage write of {key:?} was cut in time, so nothing was written")]
    KeyTimeout {
        /// The key of the object.
        key: String,
    },
    /// A request could not be signed.
    #[error("signing a storage request failed: {reason}")]
    Signing {
        /// Why.
        reason: &'static str,
    },
    /// A backend was configured with a value it cannot use (an endpoint with a path, an empty bucket).
    #[error("storage backend configuration: {reason}")]
    Config {
        /// What is wrong.
        reason: &'static str,
    },
    /// An S3 or STS endpoint refused a request.
    #[error("{operation} on {key:?} was refused: HTTP {status} {code}")]
    Refused {
        /// The S3 or STS call (`ListObjectsV2`, `DeleteObject`, `CopyObject`, `AssumeRole`).
        operation: &'static str,
        /// The key or prefix being worked on.
        key: String,
        /// The HTTP status.
        status: u16,
        /// The error document's `<Code>`, or empty.
        code: String,
    },
    /// An S3 or STS answer could not be read.
    #[error("{operation} on {key:?} gave an answer that cannot be read: {reason}")]
    BadResponse {
        /// The call.
        operation: &'static str,
        /// The key or prefix being worked on.
        key: String,
        /// What was wrong with it.
        reason: &'static str,
    },
    /// A key request names a principal or object id that is not an id.
    #[error("key request {field} {value:?} is not an id")]
    InvalidId {
        /// `principal_id` or `object_id`.
        field: &'static str,
        /// The value.
        value: String,
    },
    /// The session policy for the prefix is longer than STS takes: the prefix is too long for a key.
    #[error("the session policy for {prefix:?} is {len} characters, over STS's limit of {max}")]
    PolicyTooLarge {
        /// The prefix the key was asked for.
        prefix: String,
        /// The policy's length.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// The path holds `*`, `?` or `${`, which MinIO's policies read as a pattern and have no escape for: a key for it
    /// would reach other paths.
    #[error(
        "no key can be cut for {prefix:?}: the store's policies read `*`, `?` and `${{` as a pattern"
    )]
    PatternInPath {
        /// The prefix the key was asked for.
        prefix: String,
    },
    /// STS refused the session policy as too large once packed with the session tags
    /// (`PackedPolicyTooLarge`): a refusal like [`StorageError::PolicyTooLarge`], not retried.
    #[error(
        "STS refused the session policy for {prefix:?}: too large once packed with the session tags"
    )]
    PackedPolicyTooLarge {
        /// The prefix the key was asked for.
        prefix: String,
    },
    /// Key mode `sts` cannot start: STS did not answer, or refused a create-only policy.
    #[error("key mode sts cannot start: {source}; {hint}")]
    StartProbe {
        /// What to configure instead.
        hint: &'static str,
        /// What the probe got.
        #[source]
        source: Box<StorageError>,
    },
    /// A store with `krishiv.platform.storage.copyChecksum = sha256` cannot start.
    #[error("the store's copy probe failed: {source}; {hint}")]
    CopyProbe {
        /// What to configure instead.
        hint: &'static str,
        /// What the probe got.
        #[source]
        source: Box<StorageError>,
    },
    /// Key mode `sts` cuts no key yet: its start probe has not passed ([`StsBackend::after_probe`](super::StsBackend::after_probe)).
    #[error("the store's STS has not passed its start probe, so no key is cut")]
    NotProbed,
    /// Key mode `sts` was asked for more new keys than it cuts for one principal, one organization or the process.
    /// STS was not asked.
    #[error("too many new keys were asked for; the next one can be cut in {retry_after:?}")]
    TooManyCuts {
        /// How long until a key can be cut.
        retry_after: Duration,
    },
    /// A key was cut and its record could not be written, so it is not handed out.
    #[error("the key for {prefix:?} is not handed out: its record could not be written")]
    NotRecorded {
        /// The prefix the key was asked for.
        prefix: String,
        /// The recorder's failure.
        #[source]
        source: RecordError,
    },
    /// The store failed.
    #[error("storage I/O on {key:?} failed")]
    Io {
        /// The key or prefix being worked on.
        key: String,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
}

impl StorageError {
    /// Whether a [`StorageBackend::put_new`](super::StorageBackend::put_new) that failed with this may have left
    /// its object, **now or later**: a write given up by the caller can still finish on its thread or in the
    /// store. Any other error of `put_new` means this call wrote nothing.
    #[must_use]
    pub fn write_is_unknown(&self) -> bool {
        matches!(self, Self::WriteTimeout { .. } | Self::WriteUnknown { .. })
    }
}
