// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One whole object of an S3-compatible store: read with a byte bound, and written once under a vended
//! key.

use std::io::ErrorKind;

use sha2::{Digest as _, Sha256};

use super::s3::{S3Store, S3Transport, error_code, exact, header};
use super::sigv4::{HttpRequest, Method};
use super::{
    HttpResponse, ObjectStat, Prefix, StorageError, VendedKey, check_put_new_data,
    check_staged_events, within_write_timeout, xml,
};

impl<T: S3Transport> S3Store<T> {
    /// The whole object at one exact key, with the store's own key, when it is at most `max` bytes.
    ///
    /// One `GetObject` asks for the range `bytes=0-<max>`, one byte past the bound, so a store that honours
    /// ranges (AWS, MinIO) never sends more than that. One that ignores the range is cut off by the transport
    /// ([`S3Transport::send`]'s response limit, the bound or 64 KiB (an error document's limit) if that is more). A part of an
    /// object is never answered: the bytes received must be as many as the store says the object has. An empty
    /// object has no such range (a `416`), so a `HeadObject` then confirms its size.
    ///
    /// # Errors
    /// [`StorageError::NotFound`] (`404 NoSuchKey`; a `404` of the bucket is a refusal, but a
    /// `HeadObject`'s `404` has no body to tell them apart and is `NotFound`);
    /// [`StorageError::TooLargeToRead`]; [`StorageError::WrongShape`] for a folder; [`StorageError::Refused`],
    /// [`StorageError::BadResponse`] or [`StorageError::Io`].
    pub async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.read_as(self.key(), key, max).await
    }

    /// [`read`](Self::read), with the `GetObject` signed with `vended`.
    pub(super) async fn read_as(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        max: u64,
    ) -> Result<Vec<u8>, StorageError> {
        const OP: &str = "GetObject";
        exact(key)?;
        let full = self.in_bucket(key)?;
        let mut http = self.request(Method::Get, Some(full.as_str()));
        // Stores read the range's end as a signed 64-bit number.
        let end = max.min(i64::MAX.unsigned_abs());
        http.headers
            .push(("range".to_owned(), format!("bytes=0-{end}")));
        http.max_response_body = Some(max.saturating_add(1).max(MAX_ERROR_DOCUMENT));
        let too_large = || StorageError::TooLargeToRead {
            key: key.to_string(),
            max,
        };
        let sent = self.send_as(vended, http, key.as_str()).await;
        let response = sent.map_err(|e| match e {
            StorageError::Io { source, .. } if source.kind() == ErrorKind::FileTooLarge => {
                too_large()
            }
            e => e,
        })?;
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let total = match response.status {
            200 => match header(&response, "content-length") {
                Some(v) => v.parse().map_err(|_| bad("a bad Content-Length"))?,
                None => received(&response),
            },
            206 => {
                let (end, total) = header(&response, "content-range")
                    .as_deref()
                    .and_then(content_range)
                    .ok_or(bad("a partial answer does not say the object's size"))?;
                // The range sent must be the body sent: `bytes 0-1/4` with four bytes is not an answer.
                if end.checked_add(1) != Some(received(&response)) || end >= total {
                    return Err(bad("a partial answer's range is not its body"));
                }
                total
            }
            416 => return self.read_empty(key, &full).await,
            status => {
                let code = error_code(&response.body);
                if status == 404 && code == "NoSuchKey" {
                    return Err(StorageError::NotFound {
                        key: key.to_string(),
                    });
                }
                return Err(StorageError::Refused {
                    operation: OP,
                    key: key.to_string(),
                    status,
                    code,
                });
            }
        };
        if total > max || received(&response) > max {
            return Err(too_large());
        }
        if received(&response) != total {
            return Err(bad("not the whole object"));
        }
        Ok(response.body)
    }

    /// The SHA-256 of the whole object at one exact key, with the store's own key, read in ranges of
    /// [`HASH_RANGE`] bytes (one `GetObject` each, every one after the first conditional on the first's `ETag`), so
    /// no more than one range is held at once whatever the object's size. Costs one request per range.
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::TooLargeToRead`] past `max`; [`StorageError::BadResponse`] for
    /// an answer that is not the range asked for, a first range of several with no `ETag`, or an object that
    /// changed (a `412`, a `416` or another size) while it was read;
    /// [`StorageError::Refused`] or [`StorageError::Io`].
    pub async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        const OP: &str = "GetObject";
        exact(key)?;
        let full = self.in_bucket(key)?;
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let too_large = || StorageError::TooLargeToRead {
            key: key.to_string(),
            max,
        };
        let mut hasher = Sha256::new();
        let mut start = 0u64;
        let mut seen: Option<(u64, Option<String>)> = None;
        loop {
            let mut http = self.request(Method::Get, Some(full.as_str()));
            let end = start.saturating_add(HASH_RANGE - 1);
            http.headers
                .push(("range".to_owned(), format!("bytes={start}-{end}")));
            if let Some((_, Some(etag))) = &seen {
                http.headers.push(("if-match".to_owned(), etag.clone()));
            }
            http.max_response_body = Some(HASH_RANGE.max(MAX_ERROR_DOCUMENT));
            let response = self.send(http, key.as_str()).await.map_err(|e| match e {
                StorageError::Io { source, .. } if source.kind() == ErrorKind::FileTooLarge => {
                    bad("an answer longer than the range asked for")
                }
                e => e,
            })?;
            let (last, total) = match response.status {
                // A store that ignores the range sends the whole object, which fits in one range here.
                200 if start == 0 => {
                    let n = received(&response);
                    match header(&response, "content-length") {
                        Some(v) if v.parse::<u64>().ok() != Some(n) => {
                            return Err(bad("not the whole object"));
                        }
                        _ => {}
                    }
                    (n.checked_sub(1), n)
                }
                206 => {
                    let (first, last, total) = header(&response, "content-range")
                        .as_deref()
                        .and_then(range_of)
                        .ok_or(bad("a partial answer does not say the object's size"))?;
                    if first != start
                        || last.checked_add(1).and_then(|e| e.checked_sub(first))
                            != Some(received(&response))
                        || last >= total
                    {
                        return Err(bad("a partial answer's range is not its body"));
                    }
                    (Some(last), total)
                }
                416 if start == 0 => {
                    self.read_empty(key, &full).await?;
                    return Ok(Sha256::digest([]).into());
                }
                // A later range the store cannot satisfy: the object shrank since the first answer.
                412 | 416 if seen.is_some() => {
                    return Err(bad("the object changed while it was read"));
                }
                status => {
                    let code = error_code(&response.body);
                    if status == 404 && code == "NoSuchKey" {
                        return Err(StorageError::NotFound {
                            key: key.to_string(),
                        });
                    }
                    return Err(StorageError::Refused {
                        operation: OP,
                        key: key.to_string(),
                        status,
                        code,
                    });
                }
            };
            if total > max {
                return Err(too_large());
            }
            match &seen {
                Some((size, _)) if *size != total => {
                    return Err(bad("the object changed while it was read"));
                }
                Some(_) => {}
                None => {
                    let etag = header(&response, "etag");
                    // Without an `ETag` the later ranges could carry no condition (S3 and MinIO always send one).
                    if etag.is_none() && last.is_some_and(|last| last + 1 < total) {
                        return Err(bad("a partial answer with no ETag"));
                    }
                    seen = Some((total, etag));
                }
            }
            hasher.update(&response.body);
            match last {
                Some(last) if last + 1 < total => start = last + 1,
                _ => return Ok(hasher.finalize().into()),
            }
        }
    }

    /// Exactly the `len` bytes from byte `offset` of the object at one exact key while it has `etag`, with the
    /// store's own key: one `GetObject` with `Range` and `If-Match`. A `len` of 0 asks nothing.
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::BadResponse`] for an object that no longer has `etag` or ends
    /// before the range does, or an answer that is not the range asked for; [`StorageError::Refused`] or
    /// [`StorageError::Io`].
    pub async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        const OP: &str = "GetObject";
        exact(key)?;
        let full = self.in_bucket(key)?;
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let Some(ahead) = len.checked_sub(1) else {
            return Ok(Vec::new());
        };
        let end = offset
            .checked_add(ahead)
            .ok_or(bad("a range past the largest object"))?;
        let mut http = self.request(Method::Get, Some(full.as_str()));
        http.headers
            .push(("range".to_owned(), format!("bytes={offset}-{end}")));
        http.headers.push(("if-match".to_owned(), etag.to_owned()));
        http.max_response_body = Some(len.max(MAX_ERROR_DOCUMENT));
        let response = self.send(http, key.as_str()).await.map_err(|e| match e {
            StorageError::Io { source, .. } if source.kind() == ErrorKind::FileTooLarge => {
                bad("an answer longer than the range asked for")
            }
            e => e,
        })?;
        match response.status {
            // A store that ignores the range sends the whole object: the range only when it is all of it.
            200 if offset == 0 && received(&response) == len => Ok(response.body),
            200 => Err(bad("the whole object for a range of it")),
            206 => {
                let (first, last, total) = header(&response, "content-range")
                    .as_deref()
                    .and_then(range_of)
                    .ok_or(bad("a partial answer does not say its range"))?;
                if (first, last) != (offset, end) || last >= total || received(&response) != len {
                    return Err(bad("a partial answer is not the range asked for"));
                }
                Ok(response.body)
            }
            412 | 416 => Err(bad("the object changed while it was read")),
            status => {
                let code = error_code(&response.body);
                if status == 404 && code == "NoSuchKey" {
                    return Err(StorageError::NotFound {
                        key: key.to_string(),
                    });
                }
                Err(StorageError::Refused {
                    operation: OP,
                    key: key.to_string(),
                    status,
                    code,
                })
            }
        }
    }

    /// The answer for a key whose range from byte 0 the store could not satisfy: no bytes, when it is empty.
    async fn read_empty(&self, key: &Prefix, full: &Prefix) -> Result<Vec<u8>, StorageError> {
        const OP: &str = "HeadObject";
        let response = self
            .send(
                self.request(Method::Head, Some(full.as_str())),
                key.as_str(),
            )
            .await?;
        match response.status {
            200 if header(&response, "content-length").as_deref() == Some("0") => Ok(Vec::new()),
            200 => Err(StorageError::BadResponse {
                operation: OP,
                key: key.to_string(),
                reason: "the store refused the first bytes of an object that is not empty",
            }),
            404 => Err(StorageError::NotFound {
                key: key.to_string(),
            }),
            status => Err(StorageError::Refused {
                operation: OP,
                key: key.to_string(),
                status,
                code: error_code(&response.body),
            }),
        }
    }

    /// Whether the exact key `key` (the full key `full`, in the bucket) is listed: one `ListObjectsV2` with the key
    /// as its prefix and `max-keys=1`. The exact key sorts first among the keys it prefixes, so the first entry
    /// answers; `a/b.bak` beside a missing `a/b` is not `a/b`.
    ///
    /// # Errors
    /// [`StorageError::Refused`], [`StorageError::BadResponse`] or [`StorageError::Io`].
    pub(super) async fn is_listed(
        &self,
        key: &Prefix,
        full: &Prefix,
    ) -> Result<bool, StorageError> {
        const OP: &str = "ListObjectsV2";
        let mut http = self.request(Method::Get, None);
        http.query = vec![
            ("list-type".to_owned(), "2".to_owned()),
            ("prefix".to_owned(), full.as_str().to_owned()),
            ("max-keys".to_owned(), "1".to_owned()),
            ("encoding-type".to_owned(), "url".to_owned()),
        ];
        let response = self.send(http, key.as_str()).await?;
        if response.status != 200 {
            return Err(StorageError::Refused {
                operation: OP,
                key: key.to_string(),
                status: response.status,
                code: error_code(&response.body),
            });
        }
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let doc = std::str::from_utf8(&response.body).map_err(|_| bad("not UTF-8"))?;
        let Some(first) = xml::elements(doc, "Contents").into_iter().next() else {
            return Ok(false);
        };
        let raw = xml::first(first, "Key").ok_or(bad("an entry has no key"))?;
        let listed = xml::url_decode(&raw).ok_or(bad("a key is not URL-encoded UTF-8"))?;
        Ok(listed == full.as_str())
    }

    /// What is at one exact key, with the store's own key: `is_listed` first, then one `HeadObject` with
    /// `x-amz-checksum-mode: ENABLED`. Not listed, or listed and gone by the `HEAD` (a `404`), is `None`.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a folder; [`StorageError::Refused`], [`StorageError::BadResponse`] or
    /// [`StorageError::Io`].
    pub async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        const OP: &str = "HeadObject";
        exact(key)?;
        let full = self.in_bucket(key)?;
        if !self.is_listed(key, &full).await? {
            return Ok(None);
        }
        let mut http = self.request(Method::Head, Some(full.as_str()));
        http.headers
            .push(("x-amz-checksum-mode".to_owned(), "ENABLED".to_owned()));
        let response = self.send(http, key.as_str()).await?;
        match response.status {
            200 => {}
            // Deleted between the list and the `HEAD`; a `HEAD` has no body to say more.
            404 => return Ok(None),
            status => {
                return Err(StorageError::Refused {
                    operation: OP,
                    key: key.to_string(),
                    status,
                    code: error_code(&response.body),
                });
            }
        }
        let bad = |reason| StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason,
        };
        let present = |name| header(&response, name).filter(|v| !v.is_empty());
        Ok(Some(ObjectStat {
            etag: present("etag").ok_or(bad("no ETag"))?,
            size: header(&response, "content-length")
                .and_then(|v| v.parse().ok())
                .ok_or(bad("no Content-Length"))?,
            checksum_sha256: present("x-amz-checksum-sha256"),
            version_id: present("x-amz-version-id"),
            metadata: user_metadata(&response),
        }))
    }

    /// Writes `body` to the new key `key`, signed with the store's own key: for the platform's own files (a backup's
    /// parts), which no vended key reaches. No time limit but the transport's.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a folder; [`StorageError::AlreadyExists`]; [`StorageError::WriteUnknown`] when
    /// the object may or may not have been written; [`StorageError::Refused`] or [`StorageError::Io`].
    pub async fn put_if_absent(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        exact(key)?;
        self.put_new(self.key(), key, body).await
    }

    /// Writes `body` at the new key `key`, create-only ([`StorageError::AlreadyExists`] when it is there), signed
    /// with the store's own key: the sample install's copy of one bundle file into a catalog table's `data/`,
    /// checked by `check_put_new_data`. Not on [`StorageBackend`](super::StorageBackend), so no client or compute
    /// path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as
    /// [`StorageBackend::put_new`](super::StorageBackend::put_new).
    pub async fn put_new_data(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        check_put_new_data(key)?;
        within_write_timeout(key, self.put_new(self.key(), key, body)).await
    }

    /// Writes one batch of product-analytics events at the new key `key`, a file directly under
    /// [`EVENT_STAGING_PREFIX`](crate::EVENT_STAGING_PREFIX), create-only, signed with the store's own key. Not on
    /// [`StorageBackend`](super::StorageBackend), so no client or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as
    /// [`StorageBackend::put_new`](super::StorageBackend::put_new).
    pub async fn put_staged_events(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        check_staged_events(key)?;
        within_write_timeout(key, self.put_new(self.key(), key, body)).await
    }

    /// Writes `body` to the new key `key`, signed with `vended`: one `PutObject` with `If-None-Match: *`, which
    /// MinIO's `PutObject` keeps too, whatever the key's policy allows there.
    pub(super) async fn put_new(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        let http = self.create_only(key, body)?;
        written(key, self.send_as(vended, http, key.as_str()).await)
    }

    /// Writes one chunk of a task log at the new key `key`, create-only ([`StorageError::AlreadyExists`] when it is
    /// there), signed with the store's own key: the platform's log writer is the only writer of the hidden volume the
    /// logs lie in, so no key is vended for it. Not on [`StorageBackend`](super::StorageBackend), so no client or
    /// compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as
    /// [`StorageBackend::put_new`](super::StorageBackend::put_new).
    pub async fn put_log_chunk(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        super::check_log_chunk(key)?;
        super::within_write_timeout(key, async {
            let http = self.create_only(key, body)?;
            written(key, self.send(http, key.as_str()).await)
        })
        .await
    }

    /// Deletes every object of one run's logs, the folder `o/<org>/w/<ws>/v/<volume>/jobs/<run>/`, signed with the
    /// store's own key. A folder with nothing in it is no error, so a removal that was cut off can be repeated. Not on
    /// [`StorageBackend`](super::StorageBackend), so no client or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for anything but one run's folder, with nothing sent; the store's errors of the
    /// listing and the deletes.
    pub async fn remove_run_logs(&self, folder: &Prefix) -> Result<(), StorageError> {
        super::check_run_logs(folder)?;
        for entry in self.list(folder).await? {
            self.delete(&Prefix::key(&entry.key)?).await?;
        }
        Ok(())
    }

    /// The `PutObject` of `body` at `key` that fails when the key is there.
    fn create_only(&self, key: &Prefix, body: Vec<u8>) -> Result<HttpRequest, StorageError> {
        let full = self.in_bucket(key)?;
        let mut http = self.request(Method::Put, Some(full.as_str()));
        http.headers
            .push(("if-none-match".to_owned(), "*".to_owned()));
        http.body = body;
        Ok(http)
    }
}

/// What the answer to a create-only `PutObject` of `key` says about the write.
fn written(key: &Prefix, answer: Result<HttpResponse, StorageError>) -> Result<(), StorageError> {
    const OP: &str = "PutObject";
    let unknown = |source| StorageError::WriteUnknown {
        key: key.to_string(),
        source: Box::new(source),
    };
    let response = answer.map_err(|e| match e {
        // Lost on the way there or back; any other failure is before the send.
        e @ StorageError::Io { .. } => unknown(e),
        e => e,
    })?;
    let code = error_code(&response.body);
    let refused = |status| StorageError::Refused {
        operation: OP,
        key: key.to_string(),
        status,
        code: code.clone(),
    };
    match response.status {
        // `PutObject`'s success has an empty body; a 200 with anything else in it may not have written.
        200 if response.body.iter().all(u8::is_ascii_whitespace) => Ok(()),
        200 if code.is_empty() => Err(unknown(StorageError::BadResponse {
            operation: OP,
            key: key.to_string(),
            reason: "a write's 200 answer carries a body",
        })),
        412 => Err(StorageError::AlreadyExists {
            key: key.to_string(),
        }),
        // A 408 may come from something between that had passed the body on.
        status if (400..500).contains(&status) && status != 408 => Err(refused(status)),
        status => Err(unknown(refused(status))),
    }
}

/// The least room a read leaves for the answer's body, so a small bound does not cut off an error document.
const MAX_ERROR_DOCUMENT: u64 = 64 * 1024;

/// The last byte and the size in a `Content-Range: bytes 0-<end>/<size>` answer.
fn content_range(value: &str) -> Option<(u64, u64)> {
    match range_of(value)? {
        (0, end, total) => Some((end, total)),
        _ => None,
    }
}

/// The first and last byte and the size in a `Content-Range: bytes <first>-<last>/<size>` answer.
fn range_of(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()?, total.parse().ok()?))
}

/// How many bytes one `GetObject` of [`S3Store::sha256`] asks for.
pub const HASH_RANGE: u64 = 8 * 1024 * 1024;

/// How many bytes of body `response` holds.
fn received(response: &HttpResponse) -> u64 {
    u64::try_from(response.body.len()).unwrap_or(u64::MAX)
}

/// A response's `x-amz-meta-*` headers, names lower-cased without the `x-amz-meta-` start, sorted by name.
fn user_metadata(response: &HttpResponse) -> Vec<(String, String)> {
    const START: &str = "x-amz-meta-";
    let mut found: Vec<(String, String)> = response
        .headers
        .iter()
        .filter_map(|(name, value)| {
            let lower = name.to_ascii_lowercase();
            let rest = lower.strip_prefix(START)?;
            (!rest.is_empty()).then(|| (rest.to_owned(), value.clone()))
        })
        .collect();
    found.sort();
    found
}
