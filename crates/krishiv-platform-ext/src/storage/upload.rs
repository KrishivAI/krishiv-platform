// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Uploads in parts (D9) onto one write handle's staging key: the start with `x-amz-checksum-algorithm: SHA256`,
//! a part's pre-signed URL that signs the part's own size and SHA-256 as the upload's start declared them
//! ([`PartSpec`]), a part sent by the backend itself, the completion with `If-None-Match: *` (create-only) and
//! the abort. Every call is signed with a key cut for its request, mode `write` on that one staging key, never
//! with a wider one.
//!
//! The abort is by upload id: no key mode holds `ListMultipartUploads`, so whoever started an upload keeps its
//! id (the handle row) and housekeeping aborts by it.

use sha2::{Digest, Sha256};

use super::s3::{HttpResponse, S3Store, S3Transport, credentials, error_code, header};
use super::sigv4::{self, HttpRequest, Method, Scope};
use super::{
    AccessMode, KeyGrant, KeyRequest, Place, Prefix, Reserved, StorageBackend, StorageError,
    VendedKey, checksum, xml,
};

/// The most parts of one upload (S3's limit).
pub const MAX_UPLOAD_PARTS: u16 = 10_000;

/// The most bytes of one uploaded file (D9: 5 GB), below the 5 GiB that one part copy moves.
pub const MAX_UPLOAD_BYTES: u64 = 5_000_000_000;

/// The longest a part's URL is valid, in seconds.
pub const MAX_PART_URL_SECS: u32 = 15 * 60;

/// One stored part, as the completion names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedPart {
    /// The part number, 1 to [`MAX_UPLOAD_PARTS`].
    pub number: u16,
    /// The part's `ETag`, quoted as the store sent it.
    pub etag: String,
    /// The part's SHA-256, base64.
    pub checksum_sha256: String,
}

/// One part the store holds of an upload not completed yet, as its listing gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPart {
    /// The part number, 1 to [`MAX_UPLOAD_PARTS`].
    pub number: u16,
    /// The part's size in bytes.
    pub size: u64,
    /// The part's `ETag`, quoted as the store sent it.
    pub etag: String,
    /// The part's SHA-256, base64; `None` when the store's listing gives none.
    pub checksum_sha256: Option<String>,
}

/// One part as the upload's start declared it: its URL signs `size` as the request's `content-length` and
/// `checksum_sha256` as its `x-amz-checksum-sha256`, so the store takes no other bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartSpec {
    /// The part number, 1 to [`MAX_UPLOAD_PARTS`].
    pub number: u16,
    /// The part's size in bytes.
    pub size: u64,
    /// The part's SHA-256, base64.
    pub checksum_sha256: String,
}

/// A pre-signed URL for one part: send `PUT` to `url` with exactly `headers` (the part's `content-length` and
/// `x-amz-checksum-sha256` are among them and signed, so the store refuses any other bytes). Its `Debug` hides
/// the URL, which carries the signature and a session token.
#[derive(Clone, PartialEq, Eq)]
pub struct PartUrl {
    /// The URL.
    pub url: String,
    /// The headers the `PUT` must carry.
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for PartUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PartUrl")
            .field("url", &"<redacted>")
            .field("headers", &self.headers)
            .finish()
    }
}

/// The check every backend runs first for an upload call: mode `write`, on one exact staging key of a volume
/// (`v/<volume id>/.staging/<handle id>`), which is the request's own prefix, so the key cut reaches that one
/// object only. Which handle it is stays the catalog's check.
///
/// # Errors
/// [`StorageError::ModeRefused`] for another mode; [`StorageError::WrongShape`] for anything but one exact
/// staging key equal to the request's prefix.
pub fn check_upload(request: &KeyRequest, key: &Prefix) -> Result<(), StorageError> {
    if request.mode != AccessMode::Write {
        return Err(StorageError::ModeRefused {
            mode: request.mode,
            caller: request.caller,
        });
    }
    let shape = |expected| StorageError::WrongShape {
        prefix: key.to_string(),
        expected,
    };
    if key.is_folder() || key.place() != Place::VolumeReserved(Reserved::Staging) {
        return Err(shape("one exact key in a volume's .staging/"));
    }
    if request.prefix != *key {
        return Err(shape("the key the request was cut for"));
    }
    Ok(())
}

/// Part numbers are 1 to [`MAX_UPLOAD_PARTS`]; a completion names at least one, in rising order.
pub(super) fn check_parts(key: &Prefix, numbers: &[u16]) -> Result<(), StorageError> {
    let in_range = |n: &u16| (1..=MAX_UPLOAD_PARTS).contains(n);
    let rising = numbers.windows(2).all(|w| w[0] < w[1]);
    if !numbers.is_empty() && numbers.iter().all(in_range) && rising {
        Ok(())
    } else {
        Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "part numbers 1 to 10000, at least one, in rising order",
        })
    }
}

/// The key an S3 backend signs an upload call with, after [`check_upload`].
pub(super) async fn upload_key(
    backend: &impl StorageBackend,
    request: &KeyRequest,
    key: &Prefix,
) -> Result<VendedKey, StorageError> {
    check_upload(request, key)?;
    match backend.cut_key(request).await? {
        KeyGrant::Key(vended) => Ok(vended),
        KeyGrant::None => Err(StorageError::Config {
            reason: "an S3 backend cut no key",
        }),
    }
}

impl<T: S3Transport> S3Store<T> {
    /// `http`, a `PUT` of the object's key, as the `UploadPart` of part `part`.
    fn as_part(mut http: HttpRequest, upload_id: &str, part: u16) -> HttpRequest {
        http.query = vec![
            ("partNumber".to_owned(), part.to_string()),
            ("uploadId".to_owned(), upload_id.to_owned()),
        ];
        http
    }

    fn refused(op: &'static str, key: &Prefix, response: &HttpResponse) -> StorageError {
        StorageError::Refused {
            operation: op,
            key: key.to_string(),
            status: response.status,
            code: error_code(&response.body),
        }
    }

    /// `CreateMultipartUpload` on `key` with `x-amz-checksum-algorithm: SHA256`; the upload id.
    pub(super) async fn upload_start(
        &self,
        vended: &VendedKey,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        const OP: &str = "CreateMultipartUpload";
        let full = self.in_bucket(key)?;
        let mut http = self.request(Method::Post, Some(full.as_str()));
        http.query = vec![("uploads".to_owned(), String::new())];
        http.headers
            .push(("x-amz-checksum-algorithm".to_owned(), "SHA256".to_owned()));
        let response = self.send_as(vended, http, key.as_str()).await?;
        if response.status != 200 || !error_code(&response.body).is_empty() {
            return Err(Self::refused(OP, key, &response));
        }
        std::str::from_utf8(&response.body)
            .ok()
            .and_then(|doc| xml::first(doc, "UploadId"))
            .filter(|id| !id.is_empty())
            .ok_or(StorageError::BadResponse {
                operation: OP,
                key: key.to_string(),
                reason: "no <UploadId>",
            })
    }

    /// A pre-signed `UploadPart` URL for `part`, signing its size (`content-length`) and SHA-256, valid
    /// `expires_secs`.
    pub(super) fn upload_part_url(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        check_parts(key, &[part.number])?;
        if expires_secs > MAX_PART_URL_SECS {
            return Err(StorageError::Signing {
                reason: "a part's URL is valid at most 15 minutes",
            });
        }
        let full = self.in_bucket(key)?;
        let put = self.public_request(Method::Put, full.as_str())?;
        let mut http = Self::as_part(put, upload_id, part.number);
        http.headers
            .push(("content-length".to_owned(), part.size.to_string()));
        http.headers.push((
            "x-amz-checksum-sha256".to_owned(),
            part.checksum_sha256.clone(),
        ));
        self.presigned_upload(vended, http, expires_secs)
    }

    /// A pre-signed create-only `PutObject` URL on `key`, signing `content-length`, the SHA-256 and
    /// `if-none-match: *`, valid `expires_secs`.
    pub(super) fn object_put_url(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        size: u64,
        checksum_sha256: &str,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        if expires_secs > MAX_PART_URL_SECS {
            return Err(StorageError::Signing {
                reason: "a PUT URL is valid at most 15 minutes",
            });
        }
        let full = self.in_bucket(key)?;
        let mut http = self.public_request(Method::Put, full.as_str())?;
        http.headers
            .push(("content-length".to_owned(), size.to_string()));
        http.headers.push((
            "x-amz-checksum-sha256".to_owned(),
            checksum_sha256.to_owned(),
        ));
        http.headers
            .push(("if-none-match".to_owned(), "*".to_owned()));
        self.presigned_upload(vended, http, expires_secs)
    }

    /// `http` pre-signed with `vended`, with the headers its sender must send.
    fn presigned_upload(
        &self,
        vended: &VendedKey,
        mut http: HttpRequest,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        let scope = Scope {
            region: self.region(),
            service: "s3",
            content_sha256_header: true,
        };
        sigv4::presign(
            &mut http,
            &credentials(vended),
            &scope,
            self.now(),
            expires_secs,
        )?;
        Ok(PartUrl {
            url: http.url(),
            headers: http
                .headers
                .into_iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("host"))
                .collect(),
        })
    }

    /// `UploadPart` of `body` as part `part`, carrying its SHA-256.
    pub(super) async fn upload_put_part(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> Result<UploadedPart, StorageError> {
        const OP: &str = "UploadPart";
        check_parts(key, &[part])?;
        let full = self.in_bucket(key)?;
        let put = self.request(Method::Put, Some(full.as_str()));
        let mut http = Self::as_part(put, upload_id, part);
        let checksum_sha256 = checksum::base64(&Sha256::digest(&body));
        http.headers
            .push(("x-amz-checksum-sha256".to_owned(), checksum_sha256.clone()));
        http.body = body;
        let response = self.send_as(vended, http, key.as_str()).await?;
        if response.status != 200 || !error_code(&response.body).is_empty() {
            return Err(Self::refused(OP, key, &response));
        }
        let etag = header(&response, "etag").filter(|e| !e.is_empty()).ok_or(
            StorageError::BadResponse {
                operation: OP,
                key: key.to_string(),
                reason: "no ETag",
            },
        )?;
        Ok(UploadedPart {
            number: part,
            etag,
            checksum_sha256,
        })
    }

    /// `ListParts`, every page: the parts the upload holds, by rising number. An upload the store no longer knows
    /// is its `404 NoSuchUpload`.
    pub(super) async fn upload_list_parts(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        const OP: &str = "ListParts";
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let full = self.in_bucket(key)?;
        let mut parts: Vec<StoredPart> = Vec::new();
        loop {
            let mut http = self.request(Method::Get, Some(full.as_str()));
            http.query = vec![("uploadId".to_owned(), upload_id.to_owned())];
            if let Some(last) = parts.last() {
                let marker = ("part-number-marker".to_owned(), last.number.to_string());
                http.query.push(marker);
            }
            let response = self.send_as(vended, http, key.as_str()).await?;
            if response.status != 200 || !error_code(&response.body).is_empty() {
                return Err(Self::refused(OP, key, &response));
            }
            let doc = std::str::from_utf8(&response.body).map_err(|_| bad("not UTF-8"))?;
            let page = xml::elements(doc, "Part");
            let more = xml::first(doc, "IsTruncated").as_deref() == Some("true");
            if more && page.is_empty() {
                return Err(bad("a truncated page has no part"));
            }
            for part in page {
                let number = xml::first(part, "PartNumber")
                    .and_then(|n| n.parse().ok())
                    .ok_or(bad("a part has no number"))?;
                // Rising numbers also end the loop: a store that ignored the marker would give page 1 for ever.
                if parts.last().is_some_and(|last| last.number >= number) {
                    return Err(bad("the parts' numbers do not rise"));
                }
                parts.push(StoredPart {
                    number,
                    size: xml::first(part, "Size")
                        .and_then(|s| s.parse().ok())
                        .ok_or(bad("a part has no size"))?,
                    etag: xml::first(part, "ETag")
                        .filter(|e| !e.is_empty())
                        .ok_or(bad("a part has no ETag"))?,
                    checksum_sha256: xml::first(part, "ChecksumSHA256").filter(|c| !c.is_empty()),
                });
            }
            if !more {
                return Ok(parts);
            }
        }
    }

    /// `CompleteMultipartUpload` naming `parts` with `If-None-Match: *`. What a failure leaves is told as
    /// [`StorageBackend::put_new`] tells it: a `404 NoSuchUpload` is unknown too, since it is also what a retry
    /// after a completion whose answer was lost gets.
    pub(super) async fn upload_complete(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        const OP: &str = "CompleteMultipartUpload";
        let numbers: Vec<u16> = parts.iter().map(|p| p.number).collect();
        check_parts(key, &numbers)?;
        let full = self.in_bucket(key)?;
        let mut http = self.request(Method::Post, Some(full.as_str()));
        http.query = vec![("uploadId".to_owned(), upload_id.to_owned())];
        http.headers
            .push(("content-type".to_owned(), "application/xml".to_owned()));
        http.headers
            .push(("if-none-match".to_owned(), "*".to_owned()));
        let mut body = String::from("<CompleteMultipartUpload>");
        for part in parts {
            body.push_str(&format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag><ChecksumSHA256>{}</ChecksumSHA256></Part>",
                part.number,
                xml::escape(&part.etag),
                xml::escape(&part.checksum_sha256)
            ));
        }
        body.push_str("</CompleteMultipartUpload>");
        http.body = body.into_bytes();
        let unknown = |source| StorageError::WriteUnknown {
            key: key.to_string(),
            source: Box::new(source),
        };
        let response = self
            .send_as(vended, http, key.as_str())
            .await
            .map_err(|e| match e {
                e @ StorageError::Io { .. } => unknown(e),
                e => e,
            })?;
        let code = error_code(&response.body);
        match (response.status, code.as_str()) {
            // Completion may fail after its 200 has been sent: the body is then an `<Error>`.
            (200, "") => Ok(()),
            (412, _) => Err(StorageError::AlreadyExists {
                key: key.to_string(),
            }),
            (404, "NoSuchUpload") => Err(unknown(Self::refused(OP, key, &response))),
            (status, _) if (400..500).contains(&status) && status != 408 => {
                Err(Self::refused(OP, key, &response))
            }
            _ => Err(unknown(Self::refused(OP, key, &response))),
        }
    }

    /// `AbortMultipartUpload`; an upload already gone (`404 NoSuchUpload`) is aborted all the same.
    pub(super) async fn upload_abort(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        const OP: &str = "AbortMultipartUpload";
        let full = self.in_bucket(key)?;
        let mut http = self.request(Method::Delete, Some(full.as_str()));
        http.query = vec![("uploadId".to_owned(), upload_id.to_owned())];
        let response = self.send_as(vended, http, key.as_str()).await?;
        match (response.status, error_code(&response.body).as_str()) {
            (200 | 204, "") | (404, "NoSuchUpload") => Ok(()),
            _ => Err(Self::refused(OP, key, &response)),
        }
    }
}
