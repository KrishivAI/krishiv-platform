// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A pre-signed `GetObject` URL of one object (the open edition's reads), signed with a key cut
//! for its request, mode `read` on that one key. The URL names the store's public address.
//!
//! The store answers it as a download: the URL signs `Content-Disposition: attachment` and the type
//! `application/octet-stream`, so a stored page never runs as one on the store's host.

use super::s3::{S3Store, S3Transport, credentials};
use super::sigv4::{self, Method, Scope, uri_encode};
use super::{
    AccessMode, KeyGrant, KeyRequest, MAX_PART_URL_SECS, Prefix, StorageBackend, StorageError,
    VendedKey,
};

/// A pre-signed URL that reads one object: `GET` it with no header of its own. Its `Debug` hides it: whoever has
/// it reads the object.
#[derive(Clone, PartialEq, Eq)]
pub struct ReadUrl(String);

impl ReadUrl {
    /// The URL.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for ReadUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadUrl(<redacted>)")
    }
}

/// The check every backend runs first for a read URL: mode `read`, on one exact key, which is the request's own
/// prefix, so the key cut reaches that one object only.
///
/// # Errors
/// [`StorageError::ModeRefused`] for another mode; [`StorageError::WrongShape`] for a folder, or a key other than
/// the request's prefix.
pub fn check_read_url(request: &KeyRequest, key: &Prefix) -> Result<(), StorageError> {
    if request.mode != AccessMode::Read {
        return Err(StorageError::ModeRefused {
            mode: request.mode,
            caller: request.caller,
        });
    }
    if key.is_folder() || request.prefix != *key {
        return Err(StorageError::WrongShape {
            prefix: key.to_string(),
            expected: "the one exact key the request was cut for",
        });
    }
    Ok(())
}

/// [`StorageBackend::read_url`] of an S3 backend on `store`.
pub(super) async fn read_url<T: S3Transport>(
    backend: &impl StorageBackend,
    store: &S3Store<T>,
    request: &KeyRequest,
    key: &Prefix,
    file_name: &str,
    expires_secs: u32,
) -> Result<ReadUrl, StorageError> {
    check_read_url(request, key)?;
    store.gives_urls(key)?;
    match backend.cut_key(request).await? {
        KeyGrant::Key(vended) => store.object_url(&vended, key, file_name, expires_secs),
        KeyGrant::None => Err(StorageError::Config {
            reason: "an S3 backend cut no key",
        }),
    }
}

impl<T: S3Transport> S3Store<T> {
    fn object_url(
        &self,
        vended: &VendedKey,
        key: &Prefix,
        file_name: &str,
        expires_secs: u32,
    ) -> Result<ReadUrl, StorageError> {
        if expires_secs > MAX_PART_URL_SECS {
            return Err(StorageError::Signing {
                reason: "a read URL is valid at most 15 minutes",
            });
        }
        let full = self.in_bucket(key)?;
        let mut http = self.public_request(Method::Get, full.as_str())?;
        http.query = vec![
            (
                "response-content-disposition".to_owned(),
                // RFC 8187: every byte but the unreserved ones is `%XX`, so no name leaves the parameter.
                format!(
                    "attachment; filename*=UTF-8''{}",
                    uri_encode(file_name, true)
                ),
            ),
            (
                "response-content-type".to_owned(),
                "application/octet-stream".to_owned(),
            ),
        ];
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
        Ok(ReadUrl(http.url()))
    }
}
