// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An S3-compatible store behind an injected [`S3Transport`] (the HTTP client comes from
//! `krishiv-platform-outbound`), and key mode `static` on it.
//!
//! [`S3Store`] lists (`ListObjectsV2`, `encoding-type=url`, every page), deletes (`DeleteObject`; a missing key is
//! not an error) and copies (completed with the destination condition) with the backend's own key, path-style,
//! under a root folder in the bucket. [`StaticBackend`] hands every compute the one configured key.

use std::future::Future;
use std::time::Duration;

use super::read_url::{ReadUrl, read_url};
use super::sigv4::{self, Credentials, HttpRequest, Method, Scope};
use super::sts::PROBE_PREFIX;
use super::upload::{PartSpec, PartUrl, StoredPart, UploadedPart, check_upload, upload_key};
use super::xml;
use super::{
    Copied, CopyDeadline, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat,
    ObjectVersion, Prefix, StorageBackend, StorageError, TargetCondition, VendedKey, VersionCursor,
    VersionPage, check_caller, check_put_new, within_write_timeout,
};

/// An HTTP answer. Its `Debug` prints the body's length only (an `AssumeRole` answer holds a secret key and a
/// session token) and hides the secret headers.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// The headers.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl std::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &super::sigv4::redacted(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Sends a signed request (the platform's outbound HTTP client, or a test double).
pub trait S3Transport: Send + Sync {
    /// Sends `request` (already signed: send [`HttpRequest::url`] with its headers and body as they are), once: a
    /// retry of its own would read its first, lost success as another writer's object. Dropping the future need
    /// not stop the request.
    ///
    /// **[`HttpRequest::max_response_body`] is the transport's to keep**, whatever the store sends: it stops
    /// reading once the body is past it and fails with [`std::io::ErrorKind::FileTooLarge`], and only then.
    fn send(
        &self,
        request: HttpRequest,
    ) -> impl Future<Output = Result<HttpResponse, std::io::Error>> + Send;
}

/// Where an S3 endpoint is: `http(s)://host[:port]`, no path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) scheme: String,
    pub(crate) host: String,
}

impl Endpoint {
    pub(crate) fn parse(url: &str) -> Result<Self, StorageError> {
        let (scheme, rest) = url.split_once("://").ok_or(StorageError::Config {
            reason: "an endpoint is http(s)://host[:port]",
        })?;
        if scheme != "http" && scheme != "https" {
            return Err(StorageError::Config {
                reason: "an endpoint's scheme is http or https",
            });
        }
        let host = rest.strip_suffix('/').unwrap_or(rest);
        if host.is_empty()
            || host.contains(['/', '?', '#', '@'])
            || host.contains(char::is_whitespace)
        {
            return Err(StorageError::Config {
                reason: "an endpoint has a host and nothing after it",
            });
        }
        // A client names the host in lower case, with no dot after it, and leaves the scheme's own port out; the
        // signature covers what it sends.
        let host = host.to_ascii_lowercase();
        let (name, port) = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => (name, Some(port)),
            _ => (host.as_str(), None),
        };
        let name = name.trim_end_matches('.');
        if name.is_empty() {
            return Err(StorageError::Config {
                reason: "an endpoint is http(s)://host[:port]",
            });
        }
        let default_port = if scheme == "https" { "443" } else { "80" };
        let host = match port.filter(|port| !port.is_empty() && *port != default_port) {
            Some(port) => format!("{name}:{port}"),
            None => name.to_owned(),
        };
        Ok(Self {
            scheme: scheme.to_owned(),
            host,
        })
    }
}

/// The `credentials` view of a configured key.
pub(crate) fn credentials(key: &VendedKey) -> Credentials<'_> {
    Credentials {
        access_key_id: &key.access_key_id,
        secret_access_key: &key.secret_access_key,
        session_token: key.session_token.as_deref(),
    }
}

/// The `<Code>` of an error document, or empty.
pub(crate) fn error_code(body: &[u8]) -> String {
    std::str::from_utf8(body)
        .ok()
        .and_then(|doc| xml::first(doc, "Code"))
        .unwrap_or_default()
}

/// An S3-compatible bucket with a root folder, and the backend's own key for it.
#[derive(Debug, Clone)]
pub struct S3Store<T> {
    pub(crate) transport: T,
    endpoint: Endpoint,
    /// Where a pre-signed URL's holder reaches the store; `None`: nowhere, so none is signed.
    public_endpoint: Option<Endpoint>,
    region: String,
    bucket: String,
    /// The root folder inside the bucket, ending in `/`, or empty for the bucket's top.
    root: String,
    key: VendedKey,
    pub(crate) clock: fn() -> jiff::Timestamp,
    copy_guard: CopyGuard,
    copy_checksum: CopyChecksum,
}

impl<T: S3Transport> S3Store<T> {
    /// A store at `endpoint` (`http(s)://host[:port]`), path-style in `bucket`, under the folder `root` (`""` for
    /// the bucket's top), signed for `region` with `key`.
    ///
    /// # Errors
    /// [`StorageError::Config`] for a bad endpoint, bucket or region; [`StorageError::InvalidPrefix`] for a root
    /// that is not a normalised folder.
    pub fn new(
        transport: T,
        endpoint: &str,
        region: &str,
        bucket: &str,
        root: &str,
        key: VendedKey,
    ) -> Result<Self, StorageError> {
        let endpoint = Endpoint::parse(endpoint)?;
        let bucket_ok = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if !bucket_ok {
            return Err(StorageError::Config {
                reason: "a bucket name is 3 to 63 lower-case letters, digits, `-` or `.`",
            });
        }
        if region.is_empty() {
            return Err(StorageError::Config {
                reason: "a region is required to sign requests",
            });
        }
        let root = if root.is_empty() {
            String::new()
        } else {
            Prefix::folder(root)?.as_str().to_owned()
        };
        Ok(Self {
            transport,
            public_endpoint: Some(endpoint.clone()),
            endpoint,
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            root,
            key,
            clock: jiff::Timestamp::now,
            copy_guard: CopyGuard::default(),
            copy_checksum: CopyChecksum::default(),
        })
    }

    /// The same store with pre-signed URLs at `endpoint`, the address browsers and the CLI reach it at (the default:
    /// its own). A URL's signature covers the host, so it cannot be changed later.
    ///
    /// # Errors
    /// [`StorageError::Config`] when `endpoint` is not `http(s)://host[:port]`.
    pub fn with_public_endpoint(mut self, endpoint: &str) -> Result<Self, StorageError> {
        self.public_endpoint = Some(Endpoint::parse(endpoint)?);
        Ok(self)
    }

    /// The same store with no address outside its own network: every pre-signed URL, and the start of an upload, whose
    /// parts are sent to such URLs, is refused ([`StorageError::NoPublicAddress`]) before a key is cut for it. The
    /// backend's other calls work as before.
    #[must_use]
    pub fn without_public_endpoint(mut self) -> Self {
        self.public_endpoint = None;
        self
    }

    /// The address pre-signed URLs are at (`http(s)://host[:port]`), or `None` without one.
    #[must_use]
    pub fn public_address(&self) -> Option<String> {
        let endpoint = self.public_endpoint.as_ref()?;
        Some(format!("{}://{}", endpoint.scheme, endpoint.host))
    }

    /// The same store with another [`CopyGuard`] (the default lists the target first).
    #[must_use]
    pub fn with_copy_guard(mut self, guard: CopyGuard) -> Self {
        self.copy_guard = guard;
        self
    }

    /// The same store with another [`CopyChecksum`] (the default asks for none).
    #[must_use]
    pub fn with_copy_checksum(mut self, checksum: CopyChecksum) -> Self {
        self.copy_checksum = checksum;
        self
    }

    /// The same store with another clock (tests).
    #[must_use]
    pub fn with_clock(mut self, clock: fn() -> jiff::Timestamp) -> Self {
        self.clock = clock;
        self
    }

    /// The bucket.
    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The store's root folder in the bucket: empty, or a normalised folder ending in `/`.
    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The store's clock, now.
    pub(super) fn now(&self) -> jiff::Timestamp {
        (self.clock)()
    }

    pub(crate) fn key(&self) -> &VendedKey {
        &self.key
    }

    /// The region requests are signed for.
    #[must_use]
    pub fn region(&self) -> &str {
        &self.region
    }

    /// `prefix` as a prefix inside the bucket (the root folder put in front).
    ///
    /// # Errors
    /// [`StorageError::PrefixTooLong`] when the root and the prefix together pass the limit.
    pub fn in_bucket(&self, prefix: &Prefix) -> Result<Prefix, StorageError> {
        if self.root.is_empty() {
            return Ok(prefix.clone());
        }
        let full = format!("{}{}", self.root, prefix.as_str());
        if prefix.is_folder() {
            Prefix::folder(&full)
        } else {
            Prefix::key(&full)
        }
    }

    pub(super) fn request(&self, method: Method, key: Option<&str>) -> HttpRequest {
        let path = match key {
            Some(key) => format!("/{}/{key}", self.bucket),
            None => format!("/{}", self.bucket),
        };
        HttpRequest::new(method, &self.endpoint.scheme, &self.endpoint.host, &path)
    }

    /// Refuses a URL for `key` when the store has no public address, before a key is cut to sign it with.
    pub(super) fn gives_urls(&self, key: &Prefix) -> Result<(), StorageError> {
        match self.public_endpoint {
            Some(_) => Ok(()),
            None => Err(StorageError::NoPublicAddress {
                key: key.to_string(),
            }),
        }
    }

    /// A request for `key` at the store's public address, to be pre-signed for someone else to send.
    pub(super) fn public_request(
        &self,
        method: Method,
        key: &str,
    ) -> Result<HttpRequest, StorageError> {
        let Some(Endpoint { scheme, host }) = &self.public_endpoint else {
            return Err(StorageError::NoPublicAddress {
                key: key.to_owned(),
            });
        };
        let path = format!("/{}/{key}", self.bucket);
        Ok(HttpRequest::new(method, scheme, host, &path))
    }

    pub(super) async fn send(
        &self,
        request: HttpRequest,
        key: &str,
    ) -> Result<HttpResponse, StorageError> {
        self.send_as(&self.key, request, key).await
    }

    /// Sends `request` signed with `as_key` (a vended key, or the store's own).
    pub(super) async fn send_as(
        &self,
        as_key: &VendedKey,
        mut request: HttpRequest,
        key: &str,
    ) -> Result<HttpResponse, StorageError> {
        let scope = Scope {
            region: &self.region,
            service: "s3",
            content_sha256_header: true,
        };
        sigv4::sign(&mut request, &credentials(as_key), &scope, (self.clock)())?;
        self.transport
            .send(request)
            .await
            .map_err(|source| StorageError::Io {
                key: key.to_owned(),
                source,
            })
    }

    /// Every object under `prefix` (an exact key lists only itself), in key order; folder markers (keys ending in
    /// `/`) are left out.
    ///
    /// # Errors
    /// [`StorageError::Refused`], [`StorageError::BadResponse`] or [`StorageError::Io`].
    pub async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.list_until(prefix, None).await
    }

    /// The first `max` objects of [`S3Store::list`], with no more requests than they take.
    ///
    /// # Errors
    /// As [`S3Store::list`].
    pub async fn list_some(
        &self,
        prefix: &Prefix,
        max: usize,
    ) -> Result<Vec<ObjectEntry>, StorageError> {
        self.list_until(prefix, Some(max)).await
    }

    async fn list_until(
        &self,
        prefix: &Prefix,
        max: Option<usize>,
    ) -> Result<Vec<ObjectEntry>, StorageError> {
        const OP: &str = "ListObjectsV2";
        /// The most keys S3 puts in one page.
        const PAGE_KEYS: usize = 1000;
        let full = self.in_bucket(prefix)?;
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: prefix.to_string(),
            reason,
        };
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut request = self.request(Method::Get, None);
            request.query = vec![
                ("list-type".to_owned(), "2".to_owned()),
                ("prefix".to_owned(), full.as_str().to_owned()),
                ("encoding-type".to_owned(), "url".to_owned()),
            ];
            if let Some(max) = max {
                let keys = max.clamp(1, PAGE_KEYS).to_string();
                request.query.push(("max-keys".to_owned(), keys));
            }
            if let Some(t) = token.take() {
                request.query.push(("continuation-token".to_owned(), t));
            }
            let response = self.send(request, prefix.as_str()).await?;
            if response.status != 200 {
                return Err(StorageError::Refused {
                    operation: OP,
                    key: prefix.to_string(),
                    status: response.status,
                    code: error_code(&response.body),
                });
            }
            let doc = std::str::from_utf8(&response.body).map_err(|_| bad("not UTF-8"))?;
            for contents in xml::elements(doc, "Contents") {
                let raw = xml::first(contents, "Key").ok_or(bad("an entry has no key"))?;
                let key = xml::url_decode(&raw).ok_or(bad("a key is not URL-encoded UTF-8"))?;
                let size = xml::first(contents, "Size")
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or(bad("an entry has no size"))?;
                let Some(rel) = key.strip_prefix(&self.root) else {
                    return Err(bad("a key outside the asked prefix"));
                };
                if !full.covers(&key) {
                    continue;
                }
                if rel.ends_with('/') {
                    continue;
                }
                out.push(ObjectEntry {
                    key: rel.to_owned(),
                    size,
                });
            }
            if xml::first(doc, "IsTruncated").as_deref() != Some("true")
                || max.is_some_and(|max| out.len() >= max)
            {
                break;
            }
            match xml::first(doc, "NextContinuationToken") {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => return Err(bad("a truncated page has no continuation token")),
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out.truncate(max.unwrap_or(usize::MAX));
        Ok(out)
    }

    /// One page of `ListObjectVersions` under `prefix`; folder markers and delete markers are left out.
    ///
    /// # Errors
    /// [`StorageError::Refused`], [`StorageError::BadResponse`] or [`StorageError::Io`].
    pub async fn list_versions(
        &self,
        prefix: &Prefix,
        after: Option<&VersionCursor>,
    ) -> Result<VersionPage, StorageError> {
        const OP: &str = "ListObjectVersions";
        let full = self.in_bucket(prefix)?;
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: prefix.to_string(),
            reason,
        };
        let mut request = self.request(Method::Get, None);
        request.query = vec![
            ("versions".to_owned(), String::new()),
            ("prefix".to_owned(), full.as_str().to_owned()),
            ("encoding-type".to_owned(), "url".to_owned()),
        ];
        if let Some(cursor) = after {
            request
                .query
                .push(("key-marker".to_owned(), cursor.key_marker.clone()));
            if let Some(id) = &cursor.version_id_marker {
                request
                    .query
                    .push(("version-id-marker".to_owned(), id.clone()));
            }
        }
        let response = self.send(request, prefix.as_str()).await?;
        if response.status != 200 {
            return Err(StorageError::Refused {
                operation: OP,
                key: prefix.to_string(),
                status: response.status,
                code: error_code(&response.body),
            });
        }
        let doc = std::str::from_utf8(&response.body).map_err(|_| bad("not UTF-8"))?;
        let decoded = |raw: &str| xml::url_decode(raw).ok_or(bad("a key is not URL-encoded UTF-8"));
        let mut versions = Vec::new();
        for entry in xml::elements(doc, "Version") {
            let key = decoded(&xml::first(entry, "Key").ok_or(bad("a version has no key"))?)?;
            let version_id = xml::first(entry, "VersionId")
                .filter(|id| !id.is_empty())
                .ok_or(bad("a version has no id"))?;
            let size = xml::first(entry, "Size")
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(bad("a version has no size"))?;
            let latest = match xml::first(entry, "IsLatest").as_deref() {
                Some("true") => true,
                Some("false") => false,
                _ => return Err(bad("a version does not say whether it is the latest")),
            };
            let Some(rel) = key.strip_prefix(&self.root) else {
                return Err(bad("a key outside the asked prefix"));
            };
            if !full.covers(&key) || rel.ends_with('/') {
                continue;
            }
            versions.push(ObjectVersion {
                key: rel.to_owned(),
                version_id,
                size,
                latest,
            });
        }
        let truncated = match xml::first(doc, "IsTruncated").as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => return Err(bad("a page does not say whether it is truncated")),
        };
        let next = if truncated {
            let marker = xml::first(doc, "NextKeyMarker")
                .filter(|m| !m.is_empty())
                .ok_or(bad("a truncated page has no key marker"))?;
            Some(VersionCursor {
                key_marker: decoded(&marker)?,
                version_id_marker: xml::first(doc, "NextVersionIdMarker").filter(|m| !m.is_empty()),
            })
        } else {
            None
        };
        Ok(VersionPage { versions, next })
    }

    /// Deletes one exact key; a key that is not there is not an error.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a folder; [`StorageError::Refused`] or [`StorageError::Io`].
    pub async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        exact(key)?;
        let full = self.in_bucket(key)?;
        let response = self
            .send(
                self.request(Method::Delete, Some(full.as_str())),
                key.as_str(),
            )
            .await?;
        match response.status {
            200 | 204 | 404 => Ok(()),
            status => Err(StorageError::Refused {
                operation: "DeleteObject",
                key: key.to_string(),
                status,
                code: error_code(&response.body),
            }),
        }
    }

    /// Deletes one exact key with `If-Match: etag`: `false` on a `412` (another object is there) and on a `404`
    /// (none is). A store that ignores the header deletes whatever is there.
    ///
    /// # Errors
    /// As [`S3Store::delete`]; a `409` (a write of the key at the same time) is a retryable
    /// [`StorageError::Refused`].
    pub async fn delete_match(&self, key: &Prefix, etag: &str) -> Result<bool, StorageError> {
        exact(key)?;
        let full = self.in_bucket(key)?;
        let mut request = self.request(Method::Delete, Some(full.as_str()));
        request
            .headers
            .push(("if-match".to_owned(), etag.to_owned()));
        let response = self.send(request, key.as_str()).await?;
        match response.status {
            200 | 204 => Ok(true),
            404 | 412 => Ok(false),
            status => Err(StorageError::Refused {
                operation: "DeleteObject",
                key: key.to_string(),
                status,
                code: error_code(&response.body),
            }),
        }
    }

    /// Makes the bucket, for an install whose store is its own: `false` when this key's account already has it. A
    /// bucket someone else has is refused, never used.
    ///
    /// # Errors
    /// [`StorageError::Refused`] or [`StorageError::Io`], both with the bucket's name as their key.
    pub async fn make_bucket(&self) -> Result<bool, StorageError> {
        let mut request = self.request(Method::Put, None);
        // S3 takes no constraint for its first region, and needs one for every other.
        if self.region != "us-east-1" {
            request.body = format!(
                "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                 <LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>",
                xml::escape(&self.region)
            )
            .into_bytes();
        }
        let response = self.send(request, &self.bucket).await?;
        let code = error_code(&response.body);
        match response.status {
            200 => Ok(true),
            409 if code == "BucketAlreadyOwnedByYou" => Ok(false),
            status => Err(StorageError::Refused {
                operation: "CreateBucket",
                key: self.bucket.clone(),
                status,
                code,
            }),
        }
    }

    /// The copy probe at start, run by a store with [`CopyChecksum::Sha256`] in every key mode (nothing to do
    /// with [`CopyChecksum::None`]): it puts a small source with its `x-amz-checksum-sha256` under
    /// [`PROBE_PREFIX`], copies it as [`S3Store::copy`] does (one `UploadPartCopy` into an upload created with
    /// `x-amz-checksum-algorithm: SHA256`; a refused copy aborts its own upload), then deletes the target and the
    /// source, pass or fail. A copy that did not go the SHA256 way (the store kept no SHA-256 of the put, so the
    /// source's `HEAD` has none and the upload is a plain one) fails the probe too: the setting would do nothing
    /// there. When the put gets no answer at all, nothing is deleted (each delete would wait out its own
    /// timeout); if the put had reached the store and only its answer was lost, the source stays under
    /// [`PROBE_PREFIX`].
    ///
    /// The deletes leave nothing on an unversioned bucket. On a versioned one each start leaves two noncurrent
    /// versions and two delete markers under [`PROBE_PREFIX`] until the bucket's lifecycle rule expires them.
    ///
    /// # Errors
    /// [`StorageError::CopyProbe`]: naming `krishiv.platform.storage.copyChecksum = none` when the store refuses
    /// the put, the SHA256 upload, its part copy or its completion with a 400 or 501 (MinIO refuses every part copy),
    /// or keeps no SHA-256 of the put; naming the backend's key for a 401 or 403 of any step and for other refusals;
    /// naming the endpoint when the store does not answer or answers what S3 does not. A probe that copied but
    /// could not delete its objects fails start the same way.
    pub async fn probe_copy_checksum(&self) -> Result<(), StorageError> {
        if self.copy_checksum == CopyChecksum::None {
            return Ok(());
        }
        let probe_failed = |e: StorageError| StorageError::CopyProbe {
            hint: copy_probe_hint(&e),
            source: Box::new(e),
        };
        let stamp = (self.clock)().as_nanosecond();
        let source = Prefix::key(&format!("{PROBE_PREFIX}/copy-{stamp}-src"))?;
        let target = Prefix::key(&format!("{PROBE_PREFIX}/copy-{stamp}-dst"))?;
        let copied = match self.probe_put(&source).await {
            Err(e @ StorageError::Io { .. }) => return Err(probe_failed(e)),
            Err(e) => Err(e),
            Ok(()) => self.probe_copy(&source, &target).await,
        };
        let deleted_target = self.delete(&target).await;
        let deleted_source = self.delete(&source).await;
        copied
            .and(deleted_target)
            .and(deleted_source)
            .map_err(probe_failed)
    }

    /// The probe's copy: as [`S3Store::copy`], and an error when the upload was not a SHA256 one.
    async fn probe_copy(&self, source: &Prefix, target: &Prefix) -> Result<(), StorageError> {
        let (_, sha256_upload) = self
            .copy_way(&CopyRequest::new(source.clone(), target.clone()), None)
            .await?;
        if sha256_upload {
            Ok(())
        } else {
            Err(StorageError::BadResponse {
                operation: "HeadObject",
                key: source.to_string(),
                reason: NO_SOURCE_SHA256,
            })
        }
    }

    /// The probe's source: [`PROBE_BODY`] with its `x-amz-checksum-sha256`.
    async fn probe_put(&self, source: &Prefix) -> Result<(), StorageError> {
        const OP: &str = "PutObject";
        let full = self.in_bucket(source)?;
        let mut http = self.request(Method::Put, Some(full.as_str()));
        http.headers.push((
            "x-amz-checksum-sha256".to_owned(),
            PROBE_BODY_SHA256_BASE64.to_owned(),
        ));
        http.body = PROBE_BODY.to_vec();
        let response = self.send(http, source.as_str()).await?;
        if response.status != 200 {
            return Err(StorageError::Refused {
                operation: OP,
                key: source.to_string(),
                status: response.status,
                code: error_code(&response.body),
            });
        }
        Ok(())
    }

    /// Copies one exact key to another inside the bucket.8 says, never replacing what `request`'s target
    /// condition does not name (a `CopyObject` with a condition is a 501 on AWS, and under a create-only
    /// statement one without it is a 403):
    ///
    /// 1. `HeadObject` on the source (its version where named; `If-Match` on the caller's `ETag` where given;
    ///    `x-amz-checksum-mode: ENABLED`): `ETag`, size, `Content-Type`, whether it has a SHA-256. A source over
    ///    5 GiB, one part's limit, is refused (ranged parts come with the keeper, ST-T9).
    /// 2. With [`CopyGuard::List`] (a MinIO release whose completion ignores the condition): a new key is
    ///    listed (`max-keys=1`), an existing one `HEAD`ed and its `ETag` compared, for an empty source too.
    /// 3. **An empty source is not copied**: the target is a `PutObject` of no bytes with the destination
    ///    condition, the type, the request's metadata and the SHA-256 of no bytes.
    /// 4. `CreateMultipartUpload` with the source's `Content-Type` and the request's `x-amz-meta-*` (never the
    ///    source's), and with [`CopyChecksum::Sha256`] `x-amz-checksum-algorithm: SHA256` when the source has a
    ///    SHA-256 (MinIO refuses every part copy into such an upload, [`CopyChecksum`]).
    /// 5. One `UploadPartCopy` with `x-amz-copy-source-if-match` on the source's `ETag` (and its version).
    /// 6. `CompleteMultipartUpload` with `If-None-Match: *` or `If-Match` on the target's `ETag`.
    /// 7. On a failure after step 4, `AbortMultipartUpload` (its own failure is not reported). The abort runs
    ///    only when the copy's future is polled to its end: a caller that drops it (a timeout) leaves the
    ///    upload to the store's stale-upload expiry or lifecycle rule.
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] (new key taken); [`StorageError::TargetChanged`] (existing key not the
    /// named one, or gone: a `404 NoSuchKey` for `If-Match`); [`StorageError::SourceGone`];
    /// [`StorageError::SourceChanged`] (the source's `ETag` is not the judged one);
    /// [`StorageError::TooLargeToCopy`]; [`StorageError::WrongShape`] for a folder;
    /// [`StorageError::Config`] for a metadata name or value S3 cannot carry; [`StorageError::Refused`] (a `409`
    /// `ConditionalRequestConflict` of the completion is one: the caller runs the whole copy again),
    /// [`StorageError::BadResponse`] or [`StorageError::Io`].
    pub async fn copy(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        self.copy_by(request, None).await
    }

    /// [`S3Store::copy`], the target not written once `deadline` has passed ([`StorageError::Expired`]).
    ///
    /// # Errors
    /// As [`S3Store::copy`].
    pub async fn copy_by(
        &self,
        request: &CopyRequest,
        deadline: Option<&CopyDeadline>,
    ) -> Result<Copied, StorageError> {
        self.copy_way(request, deadline)
            .await
            .map(|(copied, _)| copied)
    }

    /// [`S3Store::copy`], and whether its upload was created with `x-amz-checksum-algorithm: SHA256`.
    async fn copy_way(
        &self,
        request: &CopyRequest,
        deadline: Option<&CopyDeadline>,
    ) -> Result<(Copied, bool), StorageError> {
        let (source, target) = (&request.source, &request.target);
        exact(source)?;
        exact(target)?;
        let metadata = copy_metadata(&request.metadata)?;
        let from = self.in_bucket(source)?;
        let to = self.in_bucket(target)?;
        let head = self.head(request, &from).await?;
        if head.size > MAX_COPY_BYTES {
            return Err(StorageError::TooLargeToCopy {
                key: source.to_string(),
                size: head.size,
                max: MAX_COPY_BYTES,
            });
        }
        // Before the empty put too: `List` is the guard for a store whose condition is not trusted, and an
        // empty source's `PutObject` would rest on that condition alone.
        if self.copy_guard == CopyGuard::List {
            self.check_target(request, &to).await?;
        }
        if head.size == 0 {
            return self
                .put_empty(request, &to, &head, &metadata, deadline)
                .await
                .map(|copied| (copied, false));
        }
        let sha256_upload = self.sha256_upload(&head);
        let upload_id = self.create_upload(target, &to, &head, &metadata).await?;
        let done = async {
            let part = self
                .upload_part_copy(request, &from, &to, &upload_id, &head)
                .await?;
            self.complete_upload(request, &to, &upload_id, &part, deadline)
                .await
        }
        .await;
        if done.is_err() {
            let mut abort = self.request(Method::Delete, Some(to.as_str()));
            abort.query = vec![("uploadId".to_owned(), upload_id)];
            // A failed abort leaves an upload that the store's expiry removes; the copy's own error is the answer.
            let _ = self.send(abort, target.as_str()).await;
        }
        done.map(|copied| (copied, sha256_upload))
    }

    /// Whether a copy of `head`'s source asks for a SHA256 upload.
    fn sha256_upload(&self, head: &SourceHead) -> bool {
        head.has_sha256 && self.copy_checksum == CopyChecksum::Sha256
    }

    /// The source's `HEAD` for `request`: by version, conditional on the judged `ETag`.
    async fn head(&self, request: &CopyRequest, from: &Prefix) -> Result<SourceHead, StorageError> {
        const OP: &str = "HeadObject";
        let source = &request.source;
        let mut http = self.request(Method::Head, Some(from.as_str()));
        if let Some(v) = &request.source_version {
            http.query = vec![("versionId".to_owned(), v.clone())];
        }
        http.headers
            .push(("x-amz-checksum-mode".to_owned(), "ENABLED".to_owned()));
        if let Some(etag) = &request.source_etag {
            http.headers.push(("if-match".to_owned(), etag.clone()));
        }
        let response = self.send(http, source.as_str()).await?;
        match response.status {
            200 => {}
            // A `HEAD` has no body: a missing key or version is the status alone.
            404 => {
                return Err(StorageError::SourceGone {
                    key: source.to_string(),
                });
            }
            412 => {
                return Err(StorageError::SourceChanged {
                    key: source.to_string(),
                });
            }
            status => {
                return Err(StorageError::Refused {
                    operation: OP,
                    key: source.to_string(),
                    status,
                    code: error_code(&response.body),
                });
            }
        }
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: source.to_string(),
            reason,
        };
        let etag = match &request.source_etag {
            Some(judged) => judged.clone(),
            None => header(&response, "etag").ok_or(bad("no ETag"))?,
        };
        let size = header(&response, "content-length")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(bad("no Content-Length"))?;
        Ok(SourceHead {
            etag,
            size,
            content_type: header(&response, "content-type"),
            has_sha256: header(&response, "x-amz-checksum-sha256").is_some_and(|c| !c.is_empty()),
        })
    }

    /// Sends the request that writes a copy's target: not after the request's deadline, and for at most
    /// [`COPY_WRITE_TIMEOUT`]. An answer that did not come is [`StorageError::WriteUnknown`] or
    /// [`StorageError::WriteTimeout`]: the store may hold the request and apply it later.
    async fn send_write(
        &self,
        request: &CopyRequest,
        http: HttpRequest,
        deadline: Option<&CopyDeadline>,
    ) -> Result<HttpResponse, StorageError> {
        let key = request.target.as_str();
        if let Some(deadline) = deadline {
            deadline.check(key)?;
        }
        let response = tokio::time::timeout(COPY_WRITE_TIMEOUT, self.send(http, key))
            .await
            .map_err(|_| StorageError::WriteTimeout {
                key: key.to_owned(),
            })?
            .map_err(|e| StorageError::WriteUnknown {
                key: key.to_owned(),
                source: Box::new(e),
            })?;
        if may_have_applied(response.status) {
            return Err(StorageError::WriteUnknown {
                key: key.to_owned(),
                source: Box::new(StorageError::Refused {
                    operation: "copy",
                    key: key.to_owned(),
                    status: response.status,
                    code: error_code(&response.body),
                }),
            });
        }
        Ok(response)
    }

    /// [`S3Store::delete_match`] under a lease: not sent once `deadline` has passed, waited for at most
    /// [`COPY_WRITE_TIMEOUT`], and an answer that does not say whether the object went is
    /// [`StorageError::write_is_unknown`], as a copy's.
    pub(super) async fn delete_match_by(
        &self,
        key: &Prefix,
        etag: &str,
        deadline: Option<&CopyDeadline>,
    ) -> Result<bool, StorageError> {
        if let Some(deadline) = deadline {
            deadline.check(key.as_str())?;
        }
        let unknown = |source: StorageError| StorageError::WriteUnknown {
            key: key.as_str().to_owned(),
            source: Box::new(source),
        };
        tokio::time::timeout(COPY_WRITE_TIMEOUT, self.delete_match(key, etag))
            .await
            .map_err(|_| StorageError::WriteTimeout {
                key: key.as_str().to_owned(),
            })?
            .map_err(|e| match e {
                StorageError::Io { .. } => unknown(e),
                StorageError::Refused { status, .. } if may_have_applied(status) => unknown(e),
                e => e,
            })
    }

    /// The target's destination condition as a header.
    fn condition(request: &CopyRequest) -> (String, String) {
        match &request.target_condition {
            TargetCondition::Absent => ("if-none-match".to_owned(), "*".to_owned()),
            TargetCondition::Etag(etag) => ("if-match".to_owned(), etag.clone()),
        }
    }

    /// Whether an answer of `status` with `code` is a failed destination condition: a `412`, or under
    /// [`TargetCondition::Etag`] the `404 NoSuchKey` a store sends for `If-Match` on a key with no current
    /// object (the named target is gone, so it changed). A `404 NoSuchUpload` names the upload and stays a
    /// refusal.
    fn is_condition_failed(request: &CopyRequest, status: u16, code: &str) -> bool {
        status == 412
            || (status == 404
                && code == "NoSuchKey"
                && matches!(request.target_condition, TargetCondition::Etag(_)))
    }

    /// The error for a failed destination condition.
    fn condition_failed(request: &CopyRequest) -> StorageError {
        let key = request.target.to_string();
        match request.target_condition {
            TargetCondition::Absent => StorageError::AlreadyExists { key },
            TargetCondition::Etag(_) => StorageError::TargetChanged { key },
        }
    }

    /// : an empty source is a `PutObject` of no bytes on the target.
    async fn put_empty(
        &self,
        request: &CopyRequest,
        to: &Prefix,
        head: &SourceHead,
        metadata: &[(String, String)],
        deadline: Option<&CopyDeadline>,
    ) -> Result<Copied, StorageError> {
        const OP: &str = "PutObject";
        let target = &request.target;
        let mut http = self.request(Method::Put, Some(to.as_str()));
        if let Some(t) = &head.content_type {
            http.headers.push(("content-type".to_owned(), t.clone()));
        }
        http.headers.extend(metadata.iter().cloned());
        http.headers.push((
            "x-amz-checksum-sha256".to_owned(),
            EMPTY_SHA256_BASE64.to_owned(),
        ));
        http.headers.push(Self::condition(request));
        let response = self.send_write(request, http, deadline).await?;
        let code = error_code(&response.body);
        match response.status {
            status if Self::is_condition_failed(request, status, &code) => {
                Err(Self::condition_failed(request))
            }
            200 if code.is_empty() => Ok(Copied {
                etag: header(&response, "etag"),
                version_id: header(&response, "x-amz-version-id"),
            }),
            status => Err(StorageError::Refused {
                operation: OP,
                key: target.to_string(),
                status,
                code,
            }),
        }
    }

    /// [`CopyGuard::List`]'s check of the target before the upload.
    async fn check_target(&self, request: &CopyRequest, to: &Prefix) -> Result<(), StorageError> {
        let target = &request.target;
        match &request.target_condition {
            TargetCondition::Absent => {
                if self.is_listed(target, to).await? {
                    return Err(StorageError::AlreadyExists {
                        key: target.to_string(),
                    });
                }
                Ok(())
            }
            TargetCondition::Etag(etag) => {
                const OP: &str = "HeadObject";
                let response = self
                    .send(
                        self.request(Method::Head, Some(to.as_str())),
                        target.as_str(),
                    )
                    .await?;
                match response.status {
                    200 if header(&response, "etag").as_deref() == Some(etag.as_str()) => Ok(()),
                    200 | 404 => Err(StorageError::TargetChanged {
                        key: target.to_string(),
                    }),
                    status => Err(StorageError::Refused {
                        operation: OP,
                        key: target.to_string(),
                        status,
                        code: error_code(&response.body),
                    }),
                }
            }
        }
    }

    async fn create_upload(
        &self,
        target: &Prefix,
        to: &Prefix,
        head: &SourceHead,
        metadata: &[(String, String)],
    ) -> Result<String, StorageError> {
        const OP: &str = "CreateMultipartUpload";
        let mut request = self.request(Method::Post, Some(to.as_str()));
        request.query = vec![("uploads".to_owned(), String::new())];
        if let Some(t) = &head.content_type {
            request.headers.push(("content-type".to_owned(), t.clone()));
        }
        request.headers.extend(metadata.iter().cloned());
        if self.sha256_upload(head) {
            request
                .headers
                .push(("x-amz-checksum-algorithm".to_owned(), "SHA256".to_owned()));
        }
        let response = self.send(request, target.as_str()).await?;
        let code = error_code(&response.body);
        if response.status != 200 || !code.is_empty() {
            return Err(StorageError::Refused {
                operation: OP,
                key: target.to_string(),
                status: response.status,
                code,
            });
        }
        std::str::from_utf8(&response.body)
            .ok()
            .and_then(|doc| xml::first(doc, "UploadId"))
            .filter(|id| !id.is_empty())
            .ok_or(StorageError::BadResponse {
                operation: OP,
                key: target.to_string(),
                reason: "no <UploadId>",
            })
    }

    async fn upload_part_copy(
        &self,
        request: &CopyRequest,
        from: &Prefix,
        to: &Prefix,
        upload_id: &str,
        head: &SourceHead,
    ) -> Result<CopiedPart, StorageError> {
        const OP: &str = "UploadPartCopy";
        let (source, target) = (&request.source, &request.target);
        let mut http = self.request(Method::Put, Some(to.as_str()));
        http.query = vec![
            ("partNumber".to_owned(), "1".to_owned()),
            ("uploadId".to_owned(), upload_id.to_owned()),
        ];
        let mut copy_source = format!(
            "/{}/{}",
            self.bucket,
            sigv4::uri_encode(from.as_str(), false)
        );
        if let Some(v) = &request.source_version {
            copy_source.push_str("?versionId=");
            copy_source.push_str(&sigv4::uri_encode(v, true));
        }
        http.headers
            .push(("x-amz-copy-source".to_owned(), copy_source));
        http.headers
            .push(("x-amz-copy-source-if-match".to_owned(), head.etag.clone()));
        let response = self.send(http, target.as_str()).await?;
        let code = error_code(&response.body);
        match (response.status, code.as_str()) {
            (412, _) => {
                return Err(StorageError::SourceChanged {
                    key: source.to_string(),
                });
            }
            // : a part copy's 404 is the source, unless it names the upload.
            (404, "NoSuchKey" | "NoSuchVersion") => {
                return Err(StorageError::SourceGone {
                    key: source.to_string(),
                });
            }
            // A copy may fail after its 200 has been sent: the body is then an `<Error>`.
            (200, "") => {}
            (status, _) => {
                return Err(StorageError::Refused {
                    operation: OP,
                    key: target.to_string(),
                    status,
                    code,
                });
            }
        }
        let doc = std::str::from_utf8(&response.body).unwrap_or_default();
        let etag =
            xml::first(doc, "ETag")
                .filter(|e| !e.is_empty())
                .ok_or(StorageError::BadResponse {
                    operation: OP,
                    key: target.to_string(),
                    reason: "no <ETag>",
                })?;
        Ok(CopiedPart {
            etag,
            checksum_sha256: xml::first(doc, "ChecksumSHA256").filter(|c| !c.is_empty()),
        })
    }

    async fn complete_upload(
        &self,
        request: &CopyRequest,
        to: &Prefix,
        upload_id: &str,
        part: &CopiedPart,
        deadline: Option<&CopyDeadline>,
    ) -> Result<Copied, StorageError> {
        const OP: &str = "CompleteMultipartUpload";
        let target = &request.target;
        let mut http = self.request(Method::Post, Some(to.as_str()));
        http.query = vec![("uploadId".to_owned(), upload_id.to_owned())];
        http.headers
            .push(("content-type".to_owned(), "application/xml".to_owned()));
        http.headers.push(Self::condition(request));
        let checksum = part
            .checksum_sha256
            .as_deref()
            .map(|c| format!("<ChecksumSHA256>{}</ChecksumSHA256>", xml::escape(c)))
            .unwrap_or_default();
        http.body = format!(
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag>{checksum}</Part></CompleteMultipartUpload>",
            xml::escape(&part.etag)
        )
        .into_bytes();
        let response = self.send_write(request, http, deadline).await?;
        let code = error_code(&response.body);
        match response.status {
            status if Self::is_condition_failed(request, status, &code) => {
                Err(Self::condition_failed(request))
            }
            // Completion may fail after its 200 has been sent: the body is then an `<Error>`.
            200 if code.is_empty() => {
                let doc = std::str::from_utf8(&response.body).unwrap_or_default();
                Ok(Copied {
                    etag: xml::first(doc, "ETag").filter(|e| !e.is_empty()),
                    version_id: header(&response, "x-amz-version-id"),
                })
            }
            status => Err(StorageError::Refused {
                operation: OP,
                key: target.to_string(),
                status,
                code,
            }),
        }
    }
}

/// The copy probe's source bytes.
const PROBE_BODY: &[u8] = b"krishiv copy probe";

/// The base64 SHA-256 of [`PROBE_BODY`].
const PROBE_BODY_SHA256_BASE64: &str = "FytlEPVBXiJqW2SWEUlQwUPg418SMvb2IvAjD2R90NY=";

/// The probe's `BadResponse` reason when its source's `HEAD` has no SHA-256.
const NO_SOURCE_SHA256: &str =
    "no x-amz-checksum-sha256 on the probe's source (the store kept none of the put)";

/// Whether a write answered with `status` may still have been applied, or be applied later: a timeout (`408`) or a
/// server's or proxy's failure. A `501` says the store does not do what was asked, so nothing was written.
const fn may_have_applied(status: u16) -> bool {
    status == 408 || (status >= 500 && status != 501)
}

/// What to configure when the copy probe fails with `error`: by status first (a 401 or 403 of any step is the
/// key's, whatever the step), then by step.
fn copy_probe_hint(error: &StorageError) -> &'static str {
    const KEY: &str =
        "the store refused the probe's objects: check the backend's key and the store's root";
    match error {
        StorageError::Refused {
            status: 401 | 403, ..
        } => KEY,
        StorageError::Refused {
            operation:
                "PutObject" | "CreateMultipartUpload" | "UploadPartCopy" | "CompleteMultipartUpload",
            status: 400 | 501,
            ..
        } => {
            "the store refused a put with a SHA-256 or a SHA256 part copy: set \
             krishiv.platform.storage.copyChecksum = none"
        }
        StorageError::BadResponse {
            reason: NO_SOURCE_SHA256,
            ..
        } => {
            "the store keeps no SHA-256 of an object, so a copy cannot carry one: set \
             krishiv.platform.storage.copyChecksum = none"
        }
        StorageError::BadResponse { .. } => {
            "the store answered the probe with what S3 does not: check the store's endpoint"
        }
        StorageError::Io { .. } => "the store did not answer: check the store's endpoint",
        _ => KEY,
    }
}

/// The base64 SHA-256 of no bytes, the checksum of an empty copy's `PutObject`.
const EMPTY_SHA256_BASE64: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

/// A header of `response`, by name in any case.
pub(super) fn header(response: &HttpResponse, name: &str) -> Option<String> {
    response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

/// The request's metadata as `x-amz-meta-*` headers: a name is lower-case ASCII letters, digits and `-`, a
/// value printable ASCII, so nothing the catalog passes can add a header or break one.
fn copy_metadata(metadata: &[(String, String)]) -> Result<Vec<(String, String)>, StorageError> {
    // Two entries of one name become two headers that S3 joins with a comma, and the signature then fails
    // (nit).
    let mut names: Vec<&str> = metadata.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(StorageError::Config {
            reason: "a copy's metadata names a header more than once",
        });
    }
    metadata
        .iter()
        .map(|(name, value)| {
            let name_ok = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            let value_ok = value.bytes().all(|b| (0x20..0x7f).contains(&b));
            if name_ok && value_ok {
                Ok((format!("x-amz-meta-{name}"), value.clone()))
            } else {
                Err(StorageError::Config {
                    reason: "a copy's metadata name is lower-case letters, digits and `-`, its value printable ASCII",
                })
            }
        })
        .collect()
}

/// The longest a store is waited for on the request that writes a copy's target. The request copies no bytes: the
/// parts were copied before it.
pub const COPY_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// The largest object one `UploadPartCopy` copies (5 GiB).
pub const MAX_COPY_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// How [`S3Store::copy`] makes sure it does not replace a target it was not told to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CopyGuard {
    /// Only the store's destination condition on `CompleteMultipartUpload` (the default: AWS (m) and MinIO
    /// RELEASE.2026-11-09, `krishiv-platform-ext-tests`' `minio_copy`, keep it).
    #[default]
    Store,
    /// Check the target first, then complete with the condition: for a MinIO release where the contract probe
    /// finds the completion ignores it. A write between the check and the completion is then replaced: its bytes
    /// stay a noncurrent version on a versioned bucket and are lost on an unversioned one. An empty source's
    /// `PutObject` of no bytes is checked the same way first.
    List,
}

/// Whether [`S3Store::copy`] asks the store for a SHA-256 of the target.
///
/// MinIO RELEASE.2026-11-09 refuses **every** `UploadPartCopy` into an upload created with
/// `x-amz-checksum-algorithm: SHA256` (`InvalidArgument`, "checksum missing, want SHA256"), whether or not the
/// source has a SHA-256, and with the checksum or the algorithm sent on the part as well (`minio_copy`'s
/// `minio_refuses_a_sha256_part_copy`). The copy on MinIO therefore asks for none, and its target has no
/// checksum. AWS is unprobed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CopyChecksum {
    /// No checksum is asked; the target has none (MinIO; the default until an AWS run says otherwise).
    #[default]
    None,
    /// A SHA-256 upload when the source has a SHA-256: the target's checksum is the one-part composite.
    Sha256,
}

impl CopyChecksum {
    /// The store setting that names it.
    pub const KEY: &'static str = "krishiv.platform.storage.copyChecksum";

    /// The setting's value: `none` or `sha256`.
    ///
    /// # Errors
    /// [`StorageError::Config`] for any other value.
    pub fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "none" => Ok(Self::None),
            "sha256" => Ok(Self::Sha256),
            _ => Err(StorageError::Config {
                reason: "krishiv.platform.storage.copyChecksum is `none` or `sha256`",
            }),
        }
    }
}

/// What a copy needs of its source.
#[derive(Debug)]
struct SourceHead {
    /// The judged `ETag`: the caller's, or the `HEAD`'s.
    etag: String,
    size: u64,
    content_type: Option<String>,
    /// Whether the source carries a SHA-256 checksum.
    has_sha256: bool,
}

/// The one part an `UploadPartCopy` made.
#[derive(Debug)]
struct CopiedPart {
    etag: String,
    checksum_sha256: Option<String>,
}

pub(super) fn exact(prefix: &Prefix) -> Result<(), StorageError> {
    if prefix.is_folder() {
        Err(StorageError::WrongShape {
            prefix: prefix.to_string(),
            expected: "one exact key",
        })
    } else {
        Ok(())
    }
}

/// Key mode `static`: one configured key for an S3-compatible store, handed to every compute, so there is
/// isolation between installations only.
#[derive(Debug)]
pub struct StaticBackend<T> {
    store: S3Store<T>,
}

impl<T: S3Transport> StaticBackend<T> {
    /// A `static` backend on `store`; the store's key is the one every compute gets.
    #[must_use]
    pub fn new(store: S3Store<T>) -> Self {
        Self { store }
    }

    /// The store's copy probe at start, [`S3Store::probe_copy_checksum`].
    ///
    /// # Errors
    /// As [`S3Store::probe_copy_checksum`].
    pub async fn probe_copy_checksum(&self) -> Result<(), StorageError> {
        self.store.probe_copy_checksum().await
    }

    /// Makes the store's bucket, [`S3Store::make_bucket`].
    ///
    /// # Errors
    /// As [`S3Store::make_bucket`].
    pub async fn make_bucket(&self) -> Result<bool, StorageError> {
        self.store.make_bucket().await
    }
}

impl<T: S3Transport> StorageBackend for StaticBackend<T> {
    fn key_mode(&self) -> KeyMode {
        KeyMode::Static
    }

    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        check_caller(request)?;
        Ok(KeyGrant::Key(self.store.key.clone()))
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
        within_write_timeout(key, async {
            match self.cut_key(request).await? {
                KeyGrant::Key(vended) => self.store.put_new(&vended, key, body).await,
                KeyGrant::None => Err(StorageError::Config {
                    reason: "an S3 backend cut no key",
                }),
            }
        })
        .await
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
        COPY_WRITE_TIMEOUT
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
