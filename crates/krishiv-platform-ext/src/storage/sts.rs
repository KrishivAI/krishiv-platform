// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Key mode `sts`: a key per (principal, object, mode, compute member), scoped by lock 1's session policy, from
//! an `AssumeRole` call signed with our own SigV4 (AWS STS, or MinIO's STS).
//!
//! The cutter's cache hands the same key again for the same request while more than five minutes of it
//! remain; it only saves the STS call (the catalog's access check runs before the backend on every request).
//!
//! Every key is recorded before it is handed out, a cached one again each time ([`KeyRecorder`]), also those the
//! backend cuts to sign its own URLs. A key whose record fails is dropped: STS cannot take it back, but nobody has it.
//!
//! New keys are limited per principal, organization and process (`limits.rs`), so nobody can use up what the STS takes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use std::time::Instant;

use uuid::Uuid;

use super::limits::CutLimits;
use super::policy::{PolicyDialect, session_policy_for};
use super::read_url::{ReadUrl, read_url};
use super::s3::{Endpoint, S3Store, S3Transport, credentials, error_code};
use super::sigv4::{self, HttpRequest, Method, Scope};
use super::upload::{PartSpec, PartUrl, StoredPart, UploadedPart, check_upload, upload_key};
use super::xml;
use super::{
    AccessMode, Copied, CopyDeadline, CopyRequest, KEY_TTL_FLOOR, KeyCut, KeyGrant, KeyMode,
    KeyRecorder, KeyRequest, ObjectEntry, ObjectStat, Prefix, RecordError, StorageBackend,
    StorageError, VendedKey, VersionCursor, VersionPage, WRITE_TIMEOUT, check_caller,
    check_put_new, check_read_share,
};

/// A cached key is handed again only while more than this much of it remains.
pub const REUSE_MARGIN: jiff::SignedDuration = jiff::SignedDuration::from_secs(300);

/// The longest session policy STS takes, in characters (AWS's limit for an inline session policy; STS's
/// `PackedPolicyTooLarge`, the policy with the session tags, is the second limit).
pub const MAX_POLICY_CHARS: usize = 2_048;

/// The prefix of the start probes, under the store's root: key probe cuts its key for it (nothing
/// written), copy probe ([`S3Store::probe_copy_checksum`]) puts and deletes two objects there.
pub const PROBE_PREFIX: &str = ".krishiv-probe";

/// The principal and object id of the start probe's key.
const PROBE_ID: &str = "prb_00000000000000000000000000";

/// The most keys the cache holds; past it, ended keys are dropped, then some of the principal that holds the most ([`make_room`]).
const CACHE_CAP: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    principal_id: String,
    object_id: String,
    prefix: Prefix,
    mode: AccessMode,
    member_id: Option<String>,
}

impl CacheKey {
    fn of(request: &KeyRequest) -> Self {
        Self {
            principal_id: request.principal_id.clone(),
            object_id: request.object_id.clone(),
            prefix: request.prefix.clone(),
            mode: request.mode,
            member_id: request.member_id.clone(),
        }
    }
}

/// A key in the cutter's cache, with what its record is addressed by.
#[derive(Debug, Clone)]
struct Cached {
    key: VendedKey,
    key_id: Uuid,
    at: jiff::Timestamp,
    expires_at: jiff::Timestamp,
}

impl Cached {
    fn reusable(&self, now: jiff::Timestamp) -> bool {
        self.expires_at.duration_since(now) > REUSE_MARGIN
    }
}

/// The `sts` backend: listing, delete and copy with the platform's own key on the store; keys from `AssumeRole`.
#[derive(Debug)]
pub struct StsBackend<T, R = Unrecorded> {
    store: S3Store<T>,
    sts: Endpoint,
    role_arn: Option<String>,
    ttl: jiff::SignedDuration,
    dialect: PolicyDialect,
    cache: Mutex<HashMap<CacheKey, Cached>>,
    recorder: R,
    limits: CutLimits,
    /// Whether keys are cut; `false` until the probe passes ([`Self::after_probe`]).
    open: AtomicBool,
}

/// The recorder of a backend made without one: it records nothing, so the backend hands out no key.
#[derive(Debug, Clone, Copy)]
pub struct Unrecorded;

impl KeyRecorder for Unrecorded {
    async fn record(&self, _: KeyCut) -> Result<(), RecordError> {
        Err("the backend was made without a recorder".into())
    }
}

impl<T: S3Transport> StsBackend<T> {
    /// A backend that cuts no key, for callers of the constructor of 0.1 until they give a recorder.
    ///
    /// # Errors
    /// As [`StsBackend::with_recorder`].
    #[deprecated(
        since = "0.2.0",
        note = "every key needs a record (storage.md 4.4): use `with_recorder`"
    )]
    pub fn new(
        store: S3Store<T>,
        sts_endpoint: &str,
        role_arn: Option<String>,
        ttl: jiff::SignedDuration,
    ) -> Result<Self, StorageError> {
        Self::with_recorder(store, sts_endpoint, role_arn, ttl, Unrecorded)
    }
}

impl<T: S3Transport, R: KeyRecorder> StsBackend<T, R> {
    /// An `sts` backend on `store` (whose key signs `AssumeRole` too), asking `sts_endpoint`
    /// (`krishiv.platform.storage.sts.endpoint`) for keys of `role_arn` (`.sts.roleArn`; `None` for MinIO, which
    /// takes the caller's own policy) that live `ttl` (`.keyTtl`, raised to [`KEY_TTL_FLOOR`]). `recorder` takes the record of each.
    ///
    /// # Errors
    /// [`StorageError::Config`] for a bad endpoint.
    pub fn with_recorder(
        store: S3Store<T>,
        sts_endpoint: &str,
        role_arn: Option<String>,
        ttl: jiff::SignedDuration,
        recorder: R,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            store,
            sts: Endpoint::parse(sts_endpoint)?,
            role_arn,
            ttl: ttl.max(KEY_TTL_FLOOR),
            dialect: PolicyDialect::Aws,
            cache: Mutex::new(HashMap::new()),
            recorder,
            limits: CutLimits::new(),
            open: AtomicBool::new(true),
        })
    }

    /// The same backend refusing every key, its own calls' included, with [`StorageError::NotProbed`] until
    /// [`Self::probe`] has passed once: for a start that does not wait for the probe. A wrong dialect then never
    /// looks like a refusal of one request.
    #[must_use]
    pub fn after_probe(mut self) -> Self {
        self.open = AtomicBool::new(false);
        self
    }

    /// Whether keys are cut: `false` only for a backend made with [`Self::after_probe`] whose probe has not passed.
    #[must_use]
    pub fn cuts_keys(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// The same backend writing its session policies for `dialect` (MinIO's STS refuses the create-only
    /// conditions, so on MinIO a `write` or `commit` key can overwrite).
    #[must_use]
    pub fn with_dialect(mut self, dialect: PolicyDialect) -> Self {
        self.dialect = dialect;
        self
    }

    fn cached(&self, key: &CacheKey, now: jiff::Timestamp) -> Option<Cached> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.get(key).filter(|hit| hit.reusable(now)).cloned()
    }

    fn remember(&self, key: CacheKey, cut: Cached, now: jiff::Timestamp) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= CACHE_CAP {
            cache.retain(|_, v| v.reusable(now));
            if cache.len() >= CACHE_CAP {
                make_room(&mut cache);
            }
        }
        cache.insert(key, cut);
    }

    /// Records that `cut` is handed out for `request`, from the cache when `handed_again_at` is set.
    async fn record(
        &self,
        request: &KeyRequest,
        cut: &Cached,
        handed_again_at: Option<jiff::Timestamp>,
    ) -> Result<(), StorageError> {
        self.recorder
            .record(KeyCut {
                request: request.clone(),
                key_id: cut.key_id,
                at: cut.at,
                expires_at: cut.expires_at,
                handed_again_at,
            })
            .await
            .map_err(|source| StorageError::NotRecorded {
                prefix: request.prefix.to_string(),
                source,
            })
    }

    /// 's start probe: cuts one create-only `write` key on [`PROBE_PREFIX`] in the configured dialect. It
    /// never switches dialect itself (a transient error on AWS must not weaken its keys); the start fails with
    /// what to configure instead. Its key is dropped here and never recorded: it names no organization.
    ///
    /// # Errors
    /// [`StorageError::StartProbe`]: naming `krishiv.platform.storage.sts.dialect = minio` when STS refuses the
    /// policy (MinIO refuses the create-only condition keys), or `krishiv.platform.storage.keyMode = static` when
    /// no STS answers.
    pub async fn probe(&self) -> Result<(), StorageError> {
        let request = KeyRequest {
            org_id: PROBE_ID.to_owned(),
            workspace_id: PROBE_ID.to_owned(),
            principal_id: PROBE_ID.to_owned(),
            object_id: PROBE_ID.to_owned(),
            prefix: Prefix::folder(PROBE_PREFIX)?,
            mode: AccessMode::Write,
            caller: super::Caller::Client,
            member_id: None,
            support_id: "start-probe".to_owned(),
        };
        match self.assume_role(&request).await {
            Ok(_) => {
                self.open.store(true, Ordering::Release);
                Ok(())
            }
            Err(e @ StorageError::Io { .. }) => Err(StorageError::StartProbe {
                hint: "no STS answered: set krishiv.platform.storage.keyMode = static for one shared key",
                source: Box::new(e),
            }),
            // MinIO's refusal of the condition keys; AWS's own 400s (`MalformedPolicyDocument`,
            // `ValidationError`) get the general hint (nit).
            Err(e @ StorageError::Refused { status: 400, .. })
                if self.dialect == PolicyDialect::Aws
                    && matches!(&e, StorageError::Refused { code, .. } if code == "InvalidParameterValue") =>
            {
                Err(StorageError::StartProbe {
                    hint: "STS refused a create-only policy: on MinIO set krishiv.platform.storage.sts.dialect = minio",
                    source: Box::new(e),
                })
            }
            Err(e) => Err(StorageError::StartProbe {
                hint: "check the STS endpoint, role and the backend's key",
                source: Box::new(e),
            }),
        }
    }

    /// The store's copy probe at start (apart from [`StsBackend::probe`]), [`S3Store::probe_copy_checksum`].
    ///
    /// # Errors
    /// As [`S3Store::probe_copy_checksum`].
    pub async fn probe_copy_checksum(&self) -> Result<(), StorageError> {
        self.store.probe_copy_checksum().await
    }

    async fn assume_role(
        &self,
        request: &KeyRequest,
    ) -> Result<(VendedKey, jiff::Timestamp), StorageError> {
        const OP: &str = "AssumeRole";
        let policy = session_policy_for(
            self.store.bucket(),
            self.store.root(),
            request.mode,
            &request.prefix,
            self.dialect,
        )?
        .to_string();
        if policy.len() > MAX_POLICY_CHARS {
            return Err(StorageError::PolicyTooLarge {
                prefix: request.prefix.to_string(),
                len: policy.len(),
                max: MAX_POLICY_CHARS,
            });
        }
        let mut form = vec![
            ("Action", "AssumeRole".to_owned()),
            ("Version", "2011-06-15".to_owned()),
            (
                "RoleSessionName",
                session_name(&request.principal_id, &request.object_id),
            ),
            ("Policy", policy),
            ("DurationSeconds", self.ttl.as_secs().to_string()),
        ];
        if let Some(arn) = &self.role_arn {
            form.push(("RoleArn", arn.clone()));
        }
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", sigv4::uri_encode(v, true)))
            .collect::<Vec<_>>()
            .join("&");
        let mut http = HttpRequest::new(Method::Post, &self.sts.scheme, &self.sts.host, "/");
        http.headers.push((
            "content-type".to_owned(),
            "application/x-www-form-urlencoded; charset=utf-8".to_owned(),
        ));
        http.body = body.into_bytes();
        let scope = Scope {
            region: self.store.region(),
            service: "sts",
            content_sha256_header: false,
        };
        let key_name = request.prefix.to_string();
        sigv4::sign(
            &mut http,
            &credentials(self.store.key()),
            &scope,
            (self.store.clock)(),
        )?;
        let response =
            self.store
                .transport
                .send(http)
                .await
                .map_err(|source| StorageError::Io {
                    key: key_name.clone(),
                    source,
                })?;
        if response.status != 200 {
            let code = error_code(&response.body);
            if code == "PackedPolicyTooLarge" {
                return Err(StorageError::PackedPolicyTooLarge { prefix: key_name });
            }
            return Err(StorageError::Refused {
                operation: OP,
                key: key_name,
                status: response.status,
                code,
            });
        }
        parse_credentials(&response.body).ok_or(StorageError::BadResponse {
            operation: OP,
            key: key_name,
            reason: "no complete <Credentials>",
        })
    }
}

/// Takes a tenth of a full cache out: the keys nearest their end, of the principal that holds the most. Somebody who
/// asks for thousands of prefixes loses keys of their own, not the others'.
fn make_room(cache: &mut HashMap<CacheKey, Cached>) {
    let mut held: HashMap<&str, usize> = HashMap::new();
    for key in cache.keys() {
        *held.entry(&key.principal_id).or_default() += 1;
    }
    let Some(most) = held
        .into_iter()
        .max_by_key(|(_, keys)| *keys)
        .map(|(principal, _)| principal.to_owned())
    else {
        return;
    };
    let mut theirs: Vec<(jiff::Timestamp, CacheKey)> = cache
        .iter()
        .filter(|(key, _)| key.principal_id == most)
        .map(|(key, cut)| (cut.expires_at, key.clone()))
        .collect();
    theirs.sort_by_key(|(expires_at, _)| *expires_at);
    for (_, key) in theirs.into_iter().take((cache.len() / 10).max(1)) {
        cache.remove(&key);
    }
}

/// Whether `id` is an id of TA4.11's form: a prefix of one or more lower-case letters (`sp`, `usr`, `team`, ...),
/// `_`, then 26 lower-case letters or digits. Any prefix is taken, so a kind added later needs no change here.
#[must_use]
pub fn is_id(id: &str) -> bool {
    const BODY_LEN: usize = 26;
    let Some((prefix, body)) = id.split_once('_') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.bytes().all(|c| c.is_ascii_lowercase())
        && body.len() == BODY_LEN
        && body
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn check_ids(request: &KeyRequest) -> Result<(), StorageError> {
    for (field, value) in [
        ("principal_id", &request.principal_id),
        ("object_id", &request.object_id),
    ] {
        if !is_id(value) {
            return Err(StorageError::InvalidId {
                field,
                value: value.clone(),
            });
        }
    }
    Ok(())
}

/// `AssumeRole`'s `RoleSessionName`: `k-<principal id>-<object id>`, so CloudTrail's write events name who and
/// what; both ids are checked by [`is_id`] first, so the name needs no escaping. It is truncated to STS's 64
/// characters: two 3-letter prefixes make 63, a longer prefix (`team_`) cuts the object id's tail.
fn session_name(principal_id: &str, object_id: &str) -> String {
    const MAX: usize = 64;
    let mut name = format!("k-{principal_id}-{object_id}");
    // Every character is ASCII (checked by `is_id`), so a byte index is a character boundary.
    name.truncate(MAX);
    name
}

/// The key in an `AssumeRole` answer, and when it expires.
fn parse_credentials(body: &[u8]) -> Option<(VendedKey, jiff::Timestamp)> {
    let doc = std::str::from_utf8(body).ok()?;
    let creds = *xml::elements(doc, "Credentials").first()?;
    let expires_at = xml::first(creds, "Expiration")?
        .parse::<jiff::Timestamp>()
        .ok()?;
    let key = VendedKey {
        access_key_id: xml::first(creds, "AccessKeyId")?,
        secret_access_key: xml::first(creds, "SecretAccessKey")?,
        session_token: Some(xml::first(creds, "SessionToken")?),
        expires_at: Some(expires_at),
    };
    Some((key, expires_at))
}

impl<T: S3Transport, R: KeyRecorder> StorageBackend for StsBackend<T, R> {
    fn key_mode(&self) -> KeyMode {
        KeyMode::Sts
    }

    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        check_caller(request)?;
        check_ids(request)?;
        if !self.cuts_keys() {
            return Err(StorageError::NotProbed);
        }
        let key = CacheKey::of(request);
        let now = (self.store.clock)();
        if let Some(hit) = self.cached(&key, now) {
            self.record(request, &hit, Some(now)).await?;
            return Ok(KeyGrant::Key(hit.key));
        }
        self.limits
            .take(&request.principal_id, &request.org_id, Instant::now())
            .map_err(|retry_after| StorageError::TooManyCuts { retry_after })?;
        let (vended, expires_at) = self.assume_role(request).await?;
        let cut = Cached {
            key: vended,
            key_id: Uuid::now_v7(),
            at: now,
            expires_at,
        };
        // Before the cache: a key without a record is never handed out, not even later.
        self.record(request, &cut, None).await?;
        self.remember(key, cut.clone(), now);
        Ok(KeyGrant::Key(cut.key))
    }

    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.store.list(prefix).await
    }

    async fn list_versions(
        &self,
        prefix: &Prefix,
        after: Option<&VersionCursor>,
    ) -> Result<VersionPage, StorageError> {
        self.store.list_versions(prefix, after).await
    }

    async fn list_some(
        &self,
        prefix: &Prefix,
        max: usize,
    ) -> Result<Vec<ObjectEntry>, StorageError> {
        self.store.list_some(prefix, max).await
    }

    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.store.read(key, max).await
    }

    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.store.stat(key).await
    }

    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.store.sha256(key, max).await
    }

    async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        self.store.read_range(key, etag, offset, len).await
    }

    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        check_put_new(request, key)?;
        let until = tokio::time::Instant::now() + WRITE_TIMEOUT;
        let cut = tokio::time::timeout_at(until, self.cut_key(request)).await;
        let grant = cut.map_err(|_| StorageError::KeyTimeout {
            key: key.to_string(),
        })??;
        let KeyGrant::Key(vended) = grant else {
            return Err(StorageError::Config {
                reason: "an S3 backend cut no key",
            });
        };
        tokio::time::timeout_at(until, self.store.put_new(&vended, key, body))
            .await
            .map_err(|_| StorageError::WriteTimeout {
                key: key.to_string(),
            })?
    }

    async fn read_share(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        max: u64,
    ) -> Result<Vec<u8>, StorageError> {
        check_read_share(request, key)?;
        let KeyGrant::Key(vended) = self.cut_key(request).await? else {
            return Err(StorageError::Config {
                reason: "an S3 backend cut no key",
            });
        };
        self.store.read_as(&vended, key, max).await
    }

    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.store.delete(key).await
    }

    async fn delete_match(&self, key: &Prefix, etag: &str) -> Result<bool, StorageError> {
        self.store.delete_match(key, etag).await
    }

    async fn delete_match_by(
        &self,
        key: &Prefix,
        etag: &str,
        deadline: Option<&CopyDeadline>,
    ) -> Result<bool, StorageError> {
        self.store.delete_match_by(key, etag, deadline).await
    }

    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        self.store.copy(request).await
    }

    async fn copy_by(
        &self,
        request: &CopyRequest,
        deadline: Option<&CopyDeadline>,
    ) -> Result<Copied, StorageError> {
        self.store.copy_by(request, deadline).await
    }

    fn late_write_window(&self) -> Duration {
        super::s3::COPY_WRITE_TIMEOUT
    }

    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        check_upload(request, key)?;
        self.store.gives_urls(key)?;
        let vended = upload_key(self, request, key).await?;
        self.store.upload_start(&vended, key).await
    }

    fn gives_read_urls(&self, key: &Prefix) -> Result<(), StorageError> {
        self.store.gives_urls(key)
    }

    async fn read_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        file_name: &str,
        expires_secs: u32,
    ) -> Result<ReadUrl, StorageError> {
        read_url(self, &self.store, request, key, file_name, expires_secs).await
    }

    async fn put_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        size: u64,
        checksum_sha256: &str,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        check_upload(request, key)?;
        self.store.gives_urls(key)?;
        let vended = upload_key(self, request, key).await?;
        self.store
            .object_put_url(&vended, key, size, checksum_sha256, expires_secs)
    }

    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        check_upload(request, key)?;
        self.store.gives_urls(key)?;
        let vended = upload_key(self, request, key).await?;
        self.store
            .upload_part_url(&vended, key, upload_id, part, expires_secs)
    }

    async fn put_part(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> Result<UploadedPart, StorageError> {
        let vended = upload_key(self, request, key).await?;
        self.store
            .upload_put_part(&vended, key, upload_id, part, body)
            .await
    }

    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        let vended = upload_key(self, request, key).await?;
        self.store.upload_list_parts(&vended, key, upload_id).await
    }

    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        let vended = upload_key(self, request, key).await?;
        self.store
            .upload_complete(&vended, key, upload_id, parts)
            .await
    }

    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        let vended = upload_key(self, request, key).await?;
        self.store.upload_abort(&vended, key, upload_id).await
    }
}

#[cfg(test)]
mod tests {
    //! Tests of the id check, the session name and the cache.

    use std::collections::HashMap;

    use uuid::Uuid;

    use super::{
        AccessMode, CacheKey, Cached, Prefix, StorageError, VendedKey, is_id, make_room,
        session_name,
    };

    #[test]
    fn a_full_cache_takes_keys_from_the_principal_with_the_most() -> Result<(), StorageError> {
        let start = jiff::Timestamp::UNIX_EPOCH;
        let entry = |principal: &str, n: i64| {
            let expires_at = start + jiff::SignedDuration::from_secs(n);
            let key = CacheKey {
                principal_id: principal.to_owned(),
                object_id: "vol".to_owned(),
                prefix: Prefix::folder(&format!("o/{n}/"))?,
                mode: AccessMode::Read,
                member_id: None,
            };
            let cut = Cached {
                key: VendedKey {
                    access_key_id: String::new(),
                    secret_access_key: String::new(),
                    session_token: None,
                    expires_at: Some(expires_at),
                },
                key_id: Uuid::nil(),
                at: start,
                expires_at,
            };
            Ok::<_, StorageError>((key, cut))
        };
        // The quiet principal's key is the nearest its end of all.
        let mut cache: HashMap<_, _> = (1..=99)
            .map(|n| entry("greedy", n))
            .collect::<Result<_, _>>()?;
        cache.extend([entry("quiet", 0)?]);
        make_room(&mut cache);
        assert_eq!(cache.len(), 90);
        assert!(cache.contains_key(&entry("quiet", 0)?.0));
        for n in 1..=99 {
            assert_eq!(cache.contains_key(&entry("greedy", n)?.0), n > 10, "{n}");
        }
        Ok(())
    }

    const BODY: &str = "0123456789abcdefghjkmnpqrs";

    #[test]
    fn any_lower_case_prefix_is_an_id() {
        for prefix in ["sp", "usr", "vol", "team", "x"] {
            assert!(is_id(&format!("{prefix}_{BODY}")), "{prefix}");
        }
    }

    #[test]
    fn malformed_ids_are_refused() {
        for id in [
            String::new(),
            BODY.to_owned(),
            format!("_{BODY}"),
            format!("Usr_{BODY}"),
            format!("us1_{BODY}"),
            format!("usr_{}", &BODY[1..]),
            format!("usr_{BODY}0"),
            format!("usr_{}A", &BODY[1..]),
            format!("usr_{}-", &BODY[1..]),
            format!("usr_x_{}", &BODY[2..]),
        ] {
            assert!(!is_id(&id), "{id}");
        }
    }

    #[test]
    fn session_name_names_both_ids_within_64() {
        let principal = format!("usr_{BODY}");
        let object = format!("vol_{BODY}");
        let name = session_name(&principal, &object);
        assert_eq!(name, format!("k-{principal}-{object}"));
        assert_eq!(name.len(), 63);
    }

    #[test]
    fn session_name_is_truncated_to_64() {
        let principal = format!("team_{BODY}");
        let object = format!("tbl_{BODY}");
        let name = session_name(&principal, &object);
        assert_eq!(name.len(), 64);
        assert!(format!("k-{principal}-{object}").starts_with(&name));
        assert_eq!(session_name(&format!("sp_{BODY}"), &object).len(), 62);
    }
}
