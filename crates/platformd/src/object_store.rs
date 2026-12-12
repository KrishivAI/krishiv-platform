// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The object store `platformd` is given by the install (the compose form's MinIO): `KRISHIV_OBJECT_STORE_URL`
//! (the endpoint, `http(s)://host[:port]`), `KRISHIV_OBJECT_STORE_BUCKET` and
//! `KRISHIV_OBJECT_STORE_CREDENTIALS_FILE` (a mounted secret holding `{"access_key_id","secret_access_key"}`, as
//! `install.sh` writes it). `KRISHIV_OBJECT_STORE_REGION` is optional (`us-east-1`, the region MinIO signs for).
//!
//! The settings are read and checked at start, so a missing or malformed one stops `serve` before any bind. With
//! none of the three set there is no object store (the folder form). Nothing here reaches the store yet: the
//! storage backend takes this configuration when it is mounted.

use std::fmt;
use std::path::Path;

use crate::serve::ServeError;

/// The endpoint's variable.
pub const URL: &str = "KRISHIV_OBJECT_STORE_URL";
/// The bucket's variable.
pub const BUCKET: &str = "KRISHIV_OBJECT_STORE_BUCKET";
/// The variable naming the credentials file (a mounted secret).
pub const CREDENTIALS_FILE: &str = "KRISHIV_OBJECT_STORE_CREDENTIALS_FILE";
/// The optional signing region's variable.
pub const REGION: &str = "KRISHIV_OBJECT_STORE_REGION";
/// The region used when [`REGION`] is not set.
pub const DEFAULT_REGION: &str = "us-east-1";

/// An S3-compatible store: endpoint, bucket, signing region and the static key from the credentials file.
#[derive(Clone, PartialEq, Eq)]
pub struct ObjectStoreConfig {
    /// `http(s)://host[:port]`, without a final `/`.
    pub endpoint: String,
    /// The bucket (path-style).
    pub bucket: String,
    /// The region requests are signed for.
    pub region: String,
    /// The key's id.
    pub access_key_id: String,
    /// The key's secret; never shown.
    pub secret_access_key: String,
}

impl fmt::Debug for ObjectStoreConfig {
    // The secret is not shown; the key id is not a secret, but it is left out as well.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObjectStoreConfig")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl ObjectStoreConfig {
    /// Reads the store's settings through `var`: `None` when none of [`URL`], [`BUCKET`] and
    /// [`CREDENTIALS_FILE`] is set.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable when one of the three is set and another is not, the endpoint
    /// or bucket is malformed, or the credentials file is unreadable or not the expected JSON object. The message
    /// never quotes the file's content.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let (url, bucket, file) = (var(URL), var(BUCKET), var(CREDENTIALS_FILE));
        if url.is_none() && bucket.is_none() && file.is_none() {
            return Ok(None);
        }
        let config = |e: String| ServeError::Config(e);
        let set = |value: Option<String>, name: &str| {
            value.ok_or_else(|| {
                config(format!(
                    "{name} is not set (the object store needs {URL}, {BUCKET} and {CREDENTIALS_FILE})"
                ))
            })
        };
        let (url, bucket, file) = (
            set(url, URL)?,
            set(bucket, BUCKET)?,
            set(file, CREDENTIALS_FILE)?,
        );
        let endpoint = endpoint(&url)
            .ok_or_else(|| config(format!("{URL}: `{url}` is not http(s)://host[:port]")))?;
        let bucket_ok = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if !bucket_ok {
            return Err(config(format!(
                "{BUCKET}: `{bucket}` is not 3 to 63 lower-case letters, digits, `-` or `.`"
            )));
        }
        let region = match var(REGION) {
            Some(r) if r.is_empty() => return Err(config(format!("{REGION} is empty"))),
            Some(r) => r,
            None => DEFAULT_REGION.to_owned(),
        };
        let (access_key_id, secret_access_key) = credentials(&file)?;
        Ok(Some(Self {
            endpoint,
            bucket,
            region,
            access_key_id,
            secret_access_key,
        }))
    }
}

/// `http(s)://host[:port]` with an optional final `/` removed, or `None`.
fn endpoint(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let ok = matches!(scheme, "http" | "https")
        && !host.is_empty()
        && !host.contains(['/', '?', '#', '@'])
        && !host.contains(char::is_whitespace);
    ok.then(|| format!("{scheme}://{host}"))
}

/// The key in the file at `path`: a JSON object with exactly the non-empty strings `access_key_id` and
/// `secret_access_key`.
fn credentials(path: &str) -> Result<(String, String), ServeError> {
    let text = std::fs::read_to_string(Path::new(path))
        .map_err(|e| ServeError::Config(format!("{CREDENTIALS_FILE}: cannot read {path}: {e}")))?;
    // A parse error may quote the secret: only the variable and the path are named.
    let malformed = || {
        ServeError::Config(format!(
            "{CREDENTIALS_FILE}: {path} is not a JSON object of exactly `access_key_id` and \
             `secret_access_key`, both non-empty strings"
        ))
    };
    let serde_json::Value::Object(map) = serde_json::from_str(&text).map_err(|_| malformed())?
    else {
        return Err(malformed());
    };
    let field = |name: &str| match map.get(name) {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    match (
        map.len(),
        field("access_key_id"),
        field("secret_access_key"),
    ) {
        (2, Some(id), Some(secret)) => Ok((id, secret)),
        _ => Err(malformed()),
    }
}
