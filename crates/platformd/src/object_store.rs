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
//! `KRISHIV_OBJECT_STORE_KEY_MODE` says which keys uploads and downloads are signed with: `static`,
//! the default, the one key of the credentials file; `sts`, a key for each place, cut by the store's STS and recorded
//! before it is used. `KRISHIV_OBJECT_STORE_STS_DIALECT` is `aws`, the default, which needs `_STS_URL` and `_STS_ROLE_ARN`
//! too, or `minio`, which needs neither (MinIO answers STS at the store's own address). The three stop the start without `sts`.
//!
//! The settings are read and checked at start, so a missing or malformed one stops `serve` before any bind. With
//! none of the three set there is no object store (the folder form). The volumes' files
//! live in it ([`crate::volume_files`]); the managed tables stay on the storage root, which may be a prefix of
//! the same bucket ([`crate::managed`]).

use std::fmt;
use std::net::IpAddr;
use std::path::Path;

use krishiv_platform_ext::storage::policy::PolicyDialect;
use krishiv_platform_ext::storage::{S3Store, VendedKey};

use crate::s3_transport::StoreTransport;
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
/// The variable of the key mode: `static` (the default) or `sts`.
pub const KEY_MODE: &str = "KRISHIV_OBJECT_STORE_KEY_MODE";
/// The variable of the STS's address; with the dialect `minio` the store's own ([`URL`]) unless set.
pub const STS_URL: &str = "KRISHIV_OBJECT_STORE_STS_URL";
/// The variable of the role keys are cut for; the dialect `minio` needs none.
pub const STS_ROLE_ARN: &str = "KRISHIV_OBJECT_STORE_STS_ROLE_ARN";
/// The variable of the session policies' dialect: `aws` (the default) or `minio`.
pub const STS_DIALECT: &str = "KRISHIV_OBJECT_STORE_STS_DIALECT";
/// The region used when [`REGION`] is not set.
pub const DEFAULT_REGION: &str = "us-east-1";

/// Which keys uploads and downloads are signed with ([`KEY_MODE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreKeys {
    /// The one key of the credentials file.
    Static,
    /// Keys the store's STS cuts, each for one place.
    Sts(StsSettings),
}

/// Where and how keys are cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StsSettings {
    /// `http(s)://host[:port]`, without a final `/`.
    pub endpoint: String,
    /// The role; `None` on MinIO.
    pub role_arn: Option<String>,
    /// How the session policies are written.
    pub dialect: PolicyDialect,
}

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
    /// What uploads and downloads are signed with.
    pub keys: StoreKeys,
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
            .field("keys", &self.keys)
            .finish_non_exhaustive()
    }
}

impl ObjectStoreConfig {
    /// Reads the store's settings through `var`: `None` when none of [`URL`], [`BUCKET`] and
    /// [`CREDENTIALS_FILE`] is set (then no key mode but `static` can be).
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable when one of the three is set and another is not, the endpoint,
    /// bucket, [`MAKE_BUCKET`] or a key setting is malformed, an `STS` variable is set without the key mode `sts`, or the credentials file is unreadable or not the expected JSON object. The message
    /// never quotes the file's content.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let (url, bucket, file) = (var(URL), var(BUCKET), var(CREDENTIALS_FILE));
        if url.is_none() && bucket.is_none() && file.is_none() {
            if var(KEY_MODE).as_deref() == Some("sts") {
                return Err(ServeError::Config(format!(
                    "{KEY_MODE} is sts, but there is no object store ({URL} is not set)"
                )));
            }
            return keys(&var, "").map(|_| None);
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
        let endpoint = address(URL, &url)?;
        let public_endpoint = match var(PUBLIC_URL) {
            Some(public) => Some(address(PUBLIC_URL, &public)?),
            None => None,
        };
        if !crate::managed::is_bucket(&bucket) {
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
        let keys = keys(&var, &endpoint)?;
        let (access_key_id, secret_access_key) = credentials(CREDENTIALS_FILE, &file)?;
        Ok(Some(Self {
            endpoint,
            public_endpoint,
            bucket,
            make_bucket,
            region,
            keys,
            access_key_id,
            secret_access_key,
        }))
    }

    /// The store under `root` in the bucket (`""` for its top), with the key of the credentials file and no address
    /// for people: it signs no URL.
    pub(crate) fn open(&self, root: &str) -> Result<S3Store<StoreTransport>, ServeError> {
        let refused = |e: &dyn fmt::Display| ServeError::Config(format!("the object store: {e}"));
        let key = VendedKey {
            access_key_id: self.access_key_id.clone(),
            secret_access_key: self.secret_access_key.clone(),
            session_token: None,
            expires_at: None,
        };
        S3Store::new(
            StoreTransport::new().map_err(|e| refused(&e))?,
            &self.endpoint,
            &self.region,
            &self.bucket,
            root,
            key,
        )
        .map(S3Store::without_public_endpoint)
        .map_err(|e| refused(&e))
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

/// The key settings of a store at `store`.
fn keys(var: &impl Fn(&str) -> Option<String>, store: &str) -> Result<StoreKeys, ServeError> {
    let refused = |e: String| Err(ServeError::Config(e));
    match var(KEY_MODE).as_deref() {
        None | Some("static") => {
            // Ignoring them would leave one key for everything where the administrator asked for more.
            let unused = [STS_URL, STS_ROLE_ARN, STS_DIALECT]
                .into_iter()
                .find(|name| var(name).is_some());
            return match unused {
                Some(name) => refused(format!("{name} is set, but {KEY_MODE} is not sts")),
                None => Ok(StoreKeys::Static),
            };
        }
        Some("sts") => {}
        Some(other) => return refused(format!("{KEY_MODE}: `{other}` is not static or sts")),
    }
    let role_arn = var(STS_ROLE_ARN);
    if let Some(arn) = &role_arn
        && !is_role_arn(arn)
    {
        return refused(format!(
            "{STS_ROLE_ARN}: `{arn}` is not arn:aws:iam::<account>:role/<name>"
        ));
    }
    let dialect = match var(STS_DIALECT).as_deref() {
        None | Some("aws") => PolicyDialect::Aws,
        Some("minio") => PolicyDialect::Minio,
        Some(other) => return refused(format!("{STS_DIALECT}: `{other}` is not aws or minio")),
    };
    // No default is right for AWS: its stores answer no STS, and AssumeRole takes no request without a role.
    let needed = |name: &str| {
        refused(format!(
            "{name} is not set (with {KEY_MODE} sts, the dialect aws needs {STS_URL} and {STS_ROLE_ARN}; \
             for MinIO set {STS_DIALECT} to minio)"
        ))
    };
    let endpoint = match var(STS_URL) {
        Some(url) => address(STS_URL, &url)?,
        None if dialect == PolicyDialect::Minio => store.to_owned(),
        None => return needed(STS_URL),
    };
    if role_arn.is_none() && dialect == PolicyDialect::Aws {
        return needed(STS_ROLE_ARN);
    }
    Ok(StoreKeys::Sts(StsSettings {
        endpoint,
        role_arn,
        dialect,
    }))
}

/// Whether `arn` has the form of a role's ARN; whether the role exists is the STS's to say. Only the `aws` partition:
/// the session policies name `arn:aws:s3:::`, so keys cut from a role of another partition would allow nothing.
fn is_role_arn(arn: &str) -> bool {
    let parts: Vec<&str> = arn.splitn(6, ':').collect();
    let [scheme, partition, service, region, account, resource] = parts[..] else {
        return false;
    };
    scheme == "arn"
        && partition == "aws"
        && service == "iam"
        && region.is_empty()
        && !account.is_empty()
        && resource
            .strip_prefix("role/")
            .is_some_and(|name| !name.is_empty())
        && arn.bytes().all(|b| b.is_ascii_graphic())
}

/// The address `url` that the variable `name` holds.
fn address(name: &str, url: &str) -> Result<String, ServeError> {
    endpoint(url).ok_or_else(|| ServeError::Config(format!("{name}: not http(s)://host[:port]")))
}

/// The host of `http(s)://host[:port]`, without an IPv6 address's brackets.
pub(crate) fn host(url: &str) -> &str {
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
