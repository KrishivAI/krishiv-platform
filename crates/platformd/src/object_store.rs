// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The object store `platformd` is given by the install (the compose form's MinIO): `KRISHIV_OBJECT_STORE_URL`
//! (the endpoint, `http(s)://host[:port]`), `KRISHIV_OBJECT_STORE_BUCKET` and
//! `KRISHIV_OBJECT_STORE_CREDENTIALS_FILE` (a mounted secret holding `{"access_key_id","secret_access_key"}`, as
//! `install.sh` writes it). `KRISHIV_OBJECT_STORE_REGION` is optional (`us-east-1`, the region MinIO signs for), and
//! so is `KRISHIV_OBJECT_STORE_PUBLIC_URL`: the store's address outside the install's network (the first one may be
//! a container's name). A signature covers the host, so a URL given to a browser is signed for the public address,
//! and the console's `connect-src` names the same one (`serve` adds it, `Console::connect_to`). Where people could not reach that address there is none
//! ([`ObjectStoreConfig::public_address`]), and no URL is given.
//!
//! An `https` store is checked against the public certificate roots only: one with a certificate of the operator's own
//! authority cannot be used yet.
//!
//! `KRISHIV_OBJECT_STORE_MAKE_BUCKET` is `true` only where the store is the install's own (`compose.yml`): `serve`
//! then makes the bucket. Everywhere else the bucket and its rules are the administrator's, and a missing one is an
//! error to see, not to repair.
//!
//! The settings are read and checked at start, so a missing or malformed one stops `serve` before any bind. With
//! none of the three set there is no object store (the folder form). The volumes' files
//! live in it ([`crate::volume_files`]); the managed tables stay on the storage root.

use std::fmt;
use std::net::IpAddr;
use std::path::Path;

use crate::serve::ServeError;

/// The endpoint's variable.
pub const URL: &str = "KRISHIV_OBJECT_STORE_URL";
/// The variable of the store's address as browsers and the CLI reach it; optional
/// ([`ObjectStoreConfig::public_address`] has the default).
pub const PUBLIC_URL: &str = "KRISHIV_OBJECT_STORE_PUBLIC_URL";
/// The bucket's variable.
pub const BUCKET: &str = "KRISHIV_OBJECT_STORE_BUCKET";
/// The variable that lets `serve` make the bucket (`true` or `false`, the default).
pub const MAKE_BUCKET: &str = "KRISHIV_OBJECT_STORE_MAKE_BUCKET";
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
    /// [`PUBLIC_URL`] as it is set, in the same form. What URLs are signed for is [`Self::public_address`].
    pub public_endpoint: Option<String>,
    /// The bucket (path-style).
    pub bucket: String,
    /// Whether `serve` makes the bucket when it is not there ([`MAKE_BUCKET`]).
    pub make_bucket: bool,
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
            .field("public_endpoint", &self.public_endpoint)
            .field("bucket", &self.bucket)
            .field("make_bucket", &self.make_bucket)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl ObjectStoreConfig {
    /// Reads the store's settings through `var`: `None` when none of [`URL`], [`BUCKET`] and
    /// [`CREDENTIALS_FILE`] is set.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable when one of the three is set and another is not, the endpoint,
    /// bucket or [`MAKE_BUCKET`] is malformed, or the credentials file is unreadable or not the expected JSON object. The message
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
        let address = |name: &str, url: &str| {
            endpoint(url).ok_or_else(|| config(format!("{name} is not http(s)://host[:port]")))
        };
        let endpoint = address(URL, &url)?;
        let public_endpoint = match var(PUBLIC_URL) {
            Some(public) => Some(address(PUBLIC_URL, &public)?),
            None => None,
        };
        if !bucket_name_ok(&bucket) {
            return Err(config(format!(
                "{BUCKET}: `{bucket}` is not 3 to 63 lower-case letters, digits, `-` or `.`"
            )));
        }
        let make_bucket = match var(MAKE_BUCKET).as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(config(format!(
                    "{MAKE_BUCKET}: `{other}` is not true or false"
                )));
            }
        };
        let region = match var(REGION) {
            Some(r) if r.is_empty() => return Err(config(format!("{REGION} is empty"))),
            Some(r) => r,
            None => DEFAULT_REGION.to_owned(),
        };
        let (access_key_id, secret_access_key) = credentials(CREDENTIALS_FILE, &file)?;
        Ok(Some(Self {
            endpoint,
            public_endpoint,
            bucket,
            make_bucket,
            region,
            access_key_id,
            secret_access_key,
        }))
    }

    /// The address pre-signed URLs name on an install whose console is at `console_url`: [`PUBLIC_URL`], else
    /// [`URL`] unless only the install's own network knows that name (one without a dot, as a container's, or one
    /// of a cluster). `None` when people cannot reach it, which is also a loopback address, set or not, while the
    /// console is opened from other machines.
    #[must_use]
    pub fn public_address(&self, console_url: &str) -> Option<&str> {
        let address = match &self.public_endpoint {
            Some(set) => set,
            None if private_name(host(&self.endpoint)) => return None,
            None => &self.endpoint,
        };
        (!is_loopback(host(address)) || is_loopback(host(console_url))).then_some(address)
    }
}

/// The host of `http(s)://host[:port]`, without an IPv6 address's brackets.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    if let Some((v6, _)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        return v6;
    }
    rest.split_once(':').map_or(rest, |(host, _)| host)
}

/// Whether `host` is this machine alone. The unspecified address is counted in: it names no other machine.
fn is_loopback(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(ip) => {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        }
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
    }
}

/// Whether `host` is a name that only a container network or a cluster resolves.
fn private_name(host: &str) -> bool {
    if host.parse::<IpAddr>().is_ok() || is_loopback(host) {
        return false;
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    !name.contains('.')
        || [".svc", ".cluster.local", ".internal"]
            .iter()
            .any(|end| name.ends_with(end))
}

/// Whether `bucket` is 3 to 63 lower-case letters, digits, `-` or `.`.
pub(crate) fn bucket_name_ok(bucket: &str) -> bool {
    (3..=63).contains(&bucket.len())
        && bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

/// `http(s)://host[:port]` with an optional final `/` removed, or `None`.
pub(crate) fn endpoint(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.strip_suffix('/').unwrap_or(rest);
    let ok = matches!(scheme, "http" | "https")
        && !host.is_empty()
        // Host characters only: the address is also written into the console's policy header.
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b));
    ok.then(|| format!("{scheme}://{host}"))
}

/// The key in the file at `path`: a JSON object with exactly the non-empty strings `access_key_id` and
/// `secret_access_key`. `setting` is what named the file, for the error.
pub(crate) fn credentials(setting: &str, path: &str) -> Result<(String, String), ServeError> {
    let text = std::fs::read_to_string(Path::new(path))
        .map_err(|e| ServeError::Config(format!("{setting}: cannot read {path}: {e}")))?;
    // A parse error may quote the secret: only the setting and the path are named.
    let malformed = || {
        ServeError::Config(format!(
            "{setting}: {path} is not a JSON object of exactly `access_key_id` and \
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
