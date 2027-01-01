// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine settings that let a member read its workspace's catalogs through `platformd`'s Iceberg REST surface
//! (J6-E): one declared `iceberg-rest` catalog per workspace catalog, and the workspace's managed folder as the
//! engine's only allowed local root.
//!
//! Each catalog `C` of workspace `ws`, whose engine name `c` is its fold (Rust's `str::to_lowercase`, as the engine
//! folds every catalog identifier), becomes:
//!
//! ```text
//! krishiv.catalog.<c>.type             = iceberg-rest
//! krishiv.catalog.<c>.uri              = <the compute-internal Iceberg root, .../internal/compute/v1/iceberg/>
//! krishiv.catalog.<c>.warehouse        = <ws>/<C>      (the name as written; the platform resolves it by the fold)
//! krishiv.catalog.<c>.auth             = token
//! krishiv.catalog.<c>.token            = file:<member-token>
//! krishiv.catalog.<c>.option.actAsUser = true
//! krishiv.catalog.<c>.option.write     = true
//! krishiv.catalog.<c>.option.metricViewsUrl = <listener>/internal/compute/v1/w/<ws id>   (only for an engine that takes it)
//! krishiv.catalog.<c>.storage          = allowed-prefixes
//! krishiv.catalog.<c>.allowInsecure    = true          (only for an http:// root on a loopback address)
//! krishiv.io.local.allowedRoots        = <the workspace's managed folder>
//! spark.sql.variable.substitute        = false
//! ```
//!
//! - **Who the catalog sees**: the member presents its own compute-internal token, which the engine reads from the
//!   member's token file for every request (`token = file:`), and names the statement's principal in
//!   `x-krishiv-act-as-user` (`option.actAsUser`): the act-as user `platformd` bound to the engine session.
//!   `platformd` takes the header only with a `kind=compute` token, and only when that principal owns an open
//!   statement on the token's member, else `KRISHIV_CATALOG_PRINCIPAL_REQUIRED`. The file's path is the stand-in
//!   [`MEMBER_TOKEN_PATH`], which the backend replaces with the member's own token file, as it does `<client-ca>`. No
//!   token is ever written into the settings.
//! - **Writing** (`option.write`): without it the engine takes every table of the catalog as read-only. It gives
//!   nobody a right: a session that only reads refuses a write, so does the engine role of every statement today,
//!   and `platformd` checks the statement's principal at each commit.
//! - **Metric views** (`option.metricViewsUrl`): where the engine keeps and finds the catalog's metric views. It sends
//!   the same credential there as to the Iceberg root, so the address is held to the same rule. Without it the engine
//!   refuses `CREATE VIEW ... WITH METRICS` in the catalog.
//! - **Storage.** In key mode `none` `loadTable` vends no key: the engine reads the managed folder with its own
//!   I/O (`allowed-prefixes`), confined to the workspace's folder `<root>o/<org>/w/<ws>/` by
//!   `krishiv.io.local.allowedRoots` (engine `ServerLocations`: whole path components, links resolved). The local
//!   backend reads that folder in place; the docker backend does not mount it, so its members read no managed table.
//! - **Storage in a bucket** ([`CatalogStorage::Vended`]). `loadTable` hands the engine a short-lived key for the one
//!   table, and the engine reads and writes with that key only:
//!
//!   ```text
//!   krishiv.catalog.<c>.storage  = vended          (in place of allowed-prefixes)
//!   fs.s3a.endpoint              = <the store's address as members reach it>
//!   fs.s3a.endpoint.region       = <its region>
//!   fs.s3a.path.style.access     = true
//!   krishiv.io.local.allowedRoots = <the workspace's local folder>   (left out without one: then no local path)
//!   ```
//!
//!   The store's address is the install's, never one from a catalog's answer. No setting holds a key, and
//!   `krishiv.io.objectStore.allowedPrefixes` is never written: a path in the bucket is not readable by itself. Only
//!   the statement path has it: the engine keeps a handed-out key per caller, and a member token is one caller for
//!   everybody, so [`CatalogAuth::MemberToken`] is refused with it.
//! - **No `${name}` in a statement's text.** The engine would replace it with that setting's value, this file's
//!   folders and addresses among them; a statement cannot set a variable (its session only reads), so nothing is lost.
//! - **Which catalogs.** The engine's declared catalogs are fixed at start (server mode), so the list is the
//!   workspace's catalogs when the member starts (a catalog made later gets the compute a new member once nothing
//!   runs on it: `pass/catalogs.rs`), with `samples` always among them: a sample install after the start
//!   is then readable without a restart (before it, the catalog answers not found). A catalog whose folded name the
//!   engine cannot declare (it takes `[a-z_][a-z0-9_]*`, and refuses `spark_catalog`, `system`, `delegation`,
//!   `vended`) is left out and named in [`CatalogSettings::skipped`]; another engine client reaches it by its
//!   warehouse. A workspace name holding a stand-in (`<member-token>`, `<client-ca>`, `<compute-internal-url>`) is
//!   refused, since the backend would replace it inside the warehouse value.
//! - **The statement path** ([`CatalogAuth::Statement`], design C-6). On a member whose stored act-as path is
//!   `statement` the member token names nobody: each catalog trades the statement's signed act-as assertion for a
//!   statement token at the listener's token route, and the engine verifies that assertion first:
//!
//!   ```text
//!   krishiv.catalog.<c>.auth                    = delegated      (in place of auth, token and option.actAsUser)
//!   krishiv.catalog.<c>.delegation              = exchange
//!   krishiv.catalog.<c>.audience                = krishiv:internal:compute
//!   krishiv.catalog.<c>.tokenEndpoint           = <listener>/internal/compute/v1/statement/token
//!   krishiv.catalog.<c>.actorToken              = none
//!   krishiv.auth.impersonation.signedAssertion  = true
//!   krishiv.auth.impersonation.assertion.issuer = <listener>          (the `iss` platformd signs)
//!   krishiv.auth.impersonation.assertion.audience = krishiv:member:<member id>
//!   krishiv.auth.impersonation.assertion.jwksUri  = <listener>/internal/compute/v1/statement/keys
//!   krishiv.auth.impersonation.assertion.algorithms = ES256
//!   krishiv.auth.impersonation.assertion.maxLifetime = 24h
//!   krishiv.auth.impersonation.assertion.allowInsecureIssuer = true   (only for an http:// listener on loopback)
//!   krishiv.catalog.delegation.maxExchangesPerMinute         = 100000
//!   krishiv.catalog.delegation.maxDistinctExchangesPerMinute = 100000
//!   ```
//!
//!   Each statement is its own claim set (its id is the token's scope), so the engine's per-person limits (60
//!   exchanges and 20 distinct sets a minute) would fail a person's 21st statement in a minute: they are raised far
//!   above any admitted statement rate, and the token route keeps limits of its own. Only an engine built with
//!   `oidc` takes these keys; the compute loop chooses this path only for such an engine.
//! - **Engine version.** `token = file:` read per request and `option.actAsUser` need an engine with engine PR #1239;
//!   an older engine refuses the unknown option and does not start, so whoever wires these settings into the
//!   compute loop checks the engine's version or revision first.
//!   `option.metricViewsUrl` is refused the same way before engine 0.4.0 (engine PR #1548).

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Component, Path};

use uuid::Uuid;

/// The stand-in, in an engine setting's value, for the path of the member's token file, which only the backend
/// knows (as `<client-ca>` is for the member's client trust anchor): the backend crate's, which the backends replace.
pub use crate::backend::MEMBER_TOKEN_PATH;

use crate::backend::{CLIENT_CA_PATH, COMPUTE_INTERNAL_URL};
use krishiv_platform_types::names::fold;

/// The catalog a sample install makes (`samples::install`), declared on every member.
pub const SAMPLES_CATALOG: &str = "samples";

/// Catalog names the engine reserves.
const RESERVED: &[&str] = &["spark_catalog", "system", "delegation", "vended"];

/// The audience of every compute-internal token (`krishiv-platform-http`'s `COMPUTE_INTERNAL_AUDIENCE`; platformd's
/// tests hold the two equal).
pub const COMPUTE_INTERNAL_AUDIENCE: &str = "krishiv:internal:compute";

/// The statement routes' root on the compute-internal listener (platformd's `STATEMENT_ROOT`; its tests hold the two
/// equal).
pub const STATEMENT_ROOT: &str = "/internal/compute/v1/statement";

/// The audience of the act-as assertions for member `member` (`krishiv-platform-identity`'s `member_audience`;
/// platformd's tests hold the two equal).
#[must_use]
pub fn member_audience(member: Uuid) -> String {
    format!("krishiv:member:{member}")
}

/// The engine's per-person exchange limits on the statement path (see the module docs).
const EXCHANGES_PER_MINUTE: &str = "100000";

/// How a member's catalog calls name the person they act for: the member's stored act-as path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogAuth<'a> {
    /// The member's own token, naming the statement's principal in `x-krishiv-act-as-user`.
    MemberToken,
    /// A statement token per statement, exchanged from the assertion `platformd` signs.
    Statement {
        /// The compute-internal listener's root as a member reaches it (`http://127.0.0.1:port`): the assertions'
        /// issuer, under which the token and key routes sit.
        listener_root: &'a str,
        /// The member: the assertions' audience.
        member: Uuid,
    },
}

/// Where the workspace's managed tables lie, and how a member reaches them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogStorage<'a> {
    /// In a folder on this machine: the workspace's managed folder, `<root>o/<org>/w/<ws>/`, an absolute local path.
    Folder(&'a Path),
    /// In a bucket, with a short-lived key per table and caller.
    Vended {
        /// The workspace's folder on the local disk (loads and pipeline state), an absolute path; `None`: the member
        /// reads and writes no local path.
        local_folder: Option<&'a Path>,
        /// The store's address as members reach it, `http(s)://host[:port]`. Plain HTTP is taken on any host.
        endpoint: &'a str,
        /// The store's region.
        region: &'a str,
    },
}

/// What [`catalog_settings`] is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogInputs<'a> {
    /// The compute-internal listener's Iceberg REST root as a member reaches it (`.../internal/compute/v1/iceberg/`),
    /// without a query or fragment.
    pub iceberg_root: &'a str,
    /// The workspace's name: the first part of each warehouse.
    pub workspace_name: &'a str,
    /// The workspace's catalogs by name, when the member starts.
    pub catalogs: &'a [String],
    /// The workspace's managed storage.
    pub storage: CatalogStorage<'a>,
    /// The member's act-as path.
    pub auth: CatalogAuth<'a>,
    /// The workspace's metric view address on the compute-internal listener (`.../internal/compute/v1/w/<ws id>`);
    /// `None` for an engine that does not take `option.metricViewsUrl`, which refuses it at start.
    pub metric_views_url: Option<&'a str>,
}

/// The settings, sorted by key, and the catalogs left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSettings {
    /// The engine settings, sorted by key, for [`crate::backend::MemberSpec::engine_config`].
    pub settings: Vec<(String, String)>,
    /// Catalog names the engine cannot declare, sorted.
    pub skipped: Vec<String>,
}

/// Why no settings could be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogSettingsError {
    /// The Iceberg root, the listener or the metric view address is not an `http(s)://` URL without user information,
    /// query or fragment, or is `http://` on an address that is not loopback.
    #[error(
        "an address for computes must be https://, or http:// on a loopback address, with no credentials"
    )]
    Root,
    /// The managed folder is not an absolute path without `.` or `..`, or holds a `,` (the engine's list separator).
    #[error("the managed folder must be an absolute path without `.`, `..`, `,`, `<` or `>`")]
    Folder,
    /// The workspace name would not survive in a warehouse value (empty, or holds `/` or a control character).
    #[error("the workspace name cannot name a warehouse")]
    Workspace,
    /// The object store's address is not `http(s)://host[:port]`, or its region is not a plain name.
    #[error(
        "the object store for computes must be http(s)://host[:port] with no path or credentials, and its region a plain name"
    )]
    Store,
    /// Tables in a bucket on a member whose catalog calls carry the member token.
    #[error(
        "managed tables in an object store need a compute that runs each statement as its owner"
    )]
    StoreNeedsStatements,
}

/// The engine settings of `inputs` (see the module docs).
///
/// # Errors
/// [`CatalogSettingsError`] naming the input that cannot be written.
pub fn catalog_settings(
    inputs: &CatalogInputs<'_>,
) -> Result<CatalogSettings, CatalogSettingsError> {
    let insecure = check_root(inputs.iceberg_root)?;
    if let Some(url) = inputs.metric_views_url {
        // The engine decides on plain http here by itself: `allowInsecure` is not about this address.
        check_root(url)?;
    }
    let (storage, storage_settings) = storage_settings(inputs.storage, inputs.auth)?;
    let ws = inputs.workspace_name;
    if ws.is_empty()
        || ws.contains('/')
        || ws.chars().any(char::is_control)
        || [MEMBER_TOKEN_PATH, CLIENT_CA_PATH, COMPUTE_INTERNAL_URL]
            .iter()
            .any(|stand_in| ws.contains(stand_in))
    {
        return Err(CatalogSettingsError::Workspace);
    }
    // By engine name (the fold); a workspace's live catalogs have distinct folds (their `name_key`s are unique).
    let mut names: BTreeMap<String, &str> = BTreeMap::new();
    for name in inputs.catalogs.iter().map(String::as_str) {
        names.entry(fold(name)).or_insert(name);
    }
    names
        .entry(SAMPLES_CATALOG.to_owned())
        .or_insert(SAMPLES_CATALOG);
    let mut settings = storage_settings;
    settings.push((
        "spark.sql.variable.substitute".to_owned(),
        "false".to_owned(),
    ));
    let statement = match inputs.auth {
        CatalogAuth::MemberToken => None,
        CatalogAuth::Statement {
            listener_root,
            member,
        } => {
            let insecure = check_root(listener_root)?;
            let root = listener_root.trim_end_matches('/');
            // Only the origin: the issuer is compared with `iss` as written.
            if root.matches('/').count() != 2 {
                return Err(CatalogSettingsError::Root);
            }
            let assertion = |field: &str| format!("krishiv.auth.impersonation.assertion.{field}");
            settings.extend([
                (
                    "krishiv.auth.impersonation.signedAssertion".to_owned(),
                    "true".to_owned(),
                ),
                (assertion("issuer"), root.to_owned()),
                (assertion("audience"), member_audience(member)),
                (assertion("jwksUri"), format!("{root}{STATEMENT_ROOT}/keys")),
                (assertion("algorithms"), "ES256".to_owned()),
                (assertion("maxLifetime"), "24h".to_owned()),
                (
                    "krishiv.catalog.delegation.maxExchangesPerMinute".to_owned(),
                    EXCHANGES_PER_MINUTE.to_owned(),
                ),
                (
                    "krishiv.catalog.delegation.maxDistinctExchangesPerMinute".to_owned(),
                    EXCHANGES_PER_MINUTE.to_owned(),
                ),
            ]);
            if insecure {
                settings.push((assertion("allowInsecureIssuer"), "true".to_owned()));
            }
            Some((format!("{root}{STATEMENT_ROOT}/token"), insecure))
        }
    };
    let mut skipped = Vec::new();
    for (engine_name, name) in names {
        if !declarable(&engine_name) {
            skipped.push(name.to_owned());
            continue;
        }
        let key = |field: &str| format!("krishiv.catalog.{engine_name}.{field}");
        settings.extend([
            (key("type"), "iceberg-rest".to_owned()),
            (key("uri"), inputs.iceberg_root.to_owned()),
            (key("warehouse"), format!("{ws}/{name}")),
            (key("option.write"), "true".to_owned()),
            (key("storage"), storage.to_owned()),
        ]);
        if let Some(url) = inputs.metric_views_url {
            settings.push((key("option.metricViewsUrl"), url.to_owned()));
        }
        match &statement {
            None => settings.extend([
                (key("auth"), "token".to_owned()),
                (key("token"), format!("file:{MEMBER_TOKEN_PATH}")),
                (key("option.actAsUser"), "true".to_owned()),
            ]),
            Some((endpoint, _)) => settings.extend([
                (key("auth"), "delegated".to_owned()),
                (key("delegation"), "exchange".to_owned()),
                (key("audience"), COMPUTE_INTERNAL_AUDIENCE.to_owned()),
                (key("tokenEndpoint"), endpoint.clone()),
                (key("actorToken"), "none".to_owned()),
            ]),
        }
        // One flag for the catalog's URLs: the Iceberg root and, on the statement path, the token endpoint.
        if insecure || statement.as_ref().is_some_and(|(_, insecure)| *insecure) {
            settings.push((key("allowInsecure"), "true".to_owned()));
        }
    }
    settings.sort();
    skipped.sort();
    Ok(CatalogSettings { settings, skipped })
}

/// The `storage` of every catalog, and the settings of the storage itself.
fn storage_settings(
    storage: CatalogStorage<'_>,
    auth: CatalogAuth<'_>,
) -> Result<(&'static str, Vec<(String, String)>), CatalogSettingsError> {
    let roots = |folder: &Path| {
        check_folder(folder).map(|f| ("krishiv.io.local.allowedRoots".to_owned(), f))
    };
    match storage {
        CatalogStorage::Folder(folder) => Ok(("allowed-prefixes", vec![roots(folder)?])),
        CatalogStorage::Vended {
            local_folder,
            endpoint,
            region,
        } => {
            if auth == CatalogAuth::MemberToken {
                return Err(CatalogSettingsError::StoreNeedsStatements);
            }
            let mut settings = vec![
                ("fs.s3a.endpoint".to_owned(), check_store(endpoint)?),
                ("fs.s3a.endpoint.region".to_owned(), check_region(region)?),
                ("fs.s3a.path.style.access".to_owned(), "true".to_owned()),
            ];
            if let Some(folder) = local_folder {
                settings.push(roots(folder)?);
            }
            Ok(("vended", settings))
        }
    }
}

/// The object store's address as the engine setting's value, without a final `/`.
fn check_store(endpoint: &str) -> Result<String, CatalogSettingsError> {
    let bad = || CatalogSettingsError::Store;
    let text = endpoint.strip_suffix('/').unwrap_or(endpoint);
    // `<` and `>` would let a stand-in into the value.
    if text.contains(['<', '>', ',']) || text.matches('/').count() != 2 {
        return Err(bad());
    }
    match split_url(text) {
        Some(_) => Ok(text.to_owned()),
        None => Err(bad()),
    }
}

/// The store's region as the engine setting's value.
fn check_region(region: &str) -> Result<String, CatalogSettingsError> {
    let plain = !region.is_empty()
        && region
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if plain {
        Ok(region.to_owned())
    } else {
        Err(CatalogSettingsError::Store)
    }
}

/// The engine names a member of a workspace with these live catalogs declares, sorted: what [`catalog_settings`] writes
/// for them, `samples` always among them and the names the engine cannot declare left out.
#[must_use]
pub fn declared_names(catalogs: &[String]) -> Vec<String> {
    let mut names: Vec<String> = catalogs
        .iter()
        .map(|name| fold(name))
        .chain([SAMPLES_CATALOG.to_owned()])
        .filter(|name| declarable(name))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The engine names of the catalogs `settings` declare, sorted.
#[must_use]
pub fn declared_in(settings: &[(String, String)]) -> Vec<String> {
    let mut names: Vec<String> = settings
        .iter()
        .filter_map(|(key, _)| {
            key.strip_prefix("krishiv.catalog.")?
                .strip_suffix(".type")
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Whether the engine declares a catalog of this (folded) name.
fn declarable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !RESERVED.contains(&name)
}

/// A URL's port: a number from 0 to 65535, in ASCII digits.
fn is_port(port: &str) -> bool {
    port.chars().all(|c| c.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Checks the root; `true` for a loopback `http://` root (the engine's `allowInsecure`).
fn check_root(root: &str) -> Result<bool, CatalogSettingsError> {
    let (secure, host) = split_url(root).ok_or(CatalogSettingsError::Root)?;
    if secure {
        return Ok(false);
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback());
    if loopback {
        Ok(true)
    } else {
        Err(CatalogSettingsError::Root)
    }
}

/// Whether `url` is `https`, and its host; `None` for anything but an `http(s)://` URL without user information, query
/// or fragment.
fn split_url(url: &str) -> Option<(bool, &str)> {
    if url.contains(['@', '?', '#', '\\'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']')?;
            // After `]`: nothing, or `:<port>`.
            if !(after.is_empty() || after.strip_prefix(':').is_some_and(is_port)) {
                return None;
            }
            host
        }
        None => match authority.split_once(':') {
            Some((host, port)) if is_port(port) => host,
            Some(_) => return None,
            None => authority,
        },
    };
    (!host.is_empty()).then_some((secure, host))
}

/// The folder as the engine setting's value.
fn check_folder(folder: &Path) -> Result<String, CatalogSettingsError> {
    let text = folder.to_str().ok_or(CatalogSettingsError::Folder)?;
    // On the text: `Path::components` drops a `.` in the middle, and the engine compares what is written.
    let plain = folder.is_absolute()
        && text
            .split('/')
            .all(|segment| segment != "." && segment != "..")
        && folder
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    // `,` separates the engine's list; `<` and `>` would let a stand-in into the value.
    if !plain || text.contains([',', '<', '>']) || text.chars().any(char::is_control) {
        return Err(CatalogSettingsError::Folder);
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn inputs<'a>(root: &'a str, catalogs: &'a [String], folder: &'a Path) -> CatalogInputs<'a> {
        CatalogInputs {
            iceberg_root: root,
            workspace_name: "acme",
            catalogs,
            storage: CatalogStorage::Folder(folder),
            auth: CatalogAuth::MemberToken,
            metric_views_url: None,
        }
    }

    fn get<'a>(s: &'a CatalogSettings, key: &str) -> Option<&'a str> {
        s.settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn each_catalog_is_declared_with_the_member_token_for_the_statements_user()
    -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/var/lib/krishiv/lake/o/org1/w/ws1");
        let catalogs = vec!["acme".to_owned()];
        let s = catalog_settings(&inputs(
            "https://platform.example/internal/compute/v1/iceberg/",
            &catalogs,
            &folder,
        ))?;
        let mut sorted = s.settings.clone();
        sorted.sort();
        assert_eq!(s.settings, sorted, "sorted by key");
        assert_eq!(
            get(&s, "krishiv.io.local.allowedRoots"),
            Some("/var/lib/krishiv/lake/o/org1/w/ws1")
        );
        assert_eq!(get(&s, "spark.sql.variable.substitute"), Some("false"));
        for c in ["acme", "samples"] {
            let k = |f: &str| format!("krishiv.catalog.{c}.{f}");
            assert_eq!(get(&s, &k("type")), Some("iceberg-rest"));
            assert_eq!(
                get(&s, &k("uri")),
                Some("https://platform.example/internal/compute/v1/iceberg/")
            );
            assert_eq!(get(&s, &k("warehouse")), Some(format!("acme/{c}").as_str()));
            assert_eq!(get(&s, &k("auth")), Some("token"));
            assert_eq!(get(&s, &k("token")), Some("file:<member-token>"));
            assert_eq!(get(&s, &k("option.actAsUser")), Some("true"));
            assert_eq!(get(&s, &k("option.write")), Some("true"));
            assert_eq!(get(&s, &k("storage")), Some("allowed-prefixes"));
            assert_eq!(get(&s, &k("allowInsecure")), None, "https needs none");
        }
        assert!(s.skipped.is_empty());
        assert!(
            s.settings
                .iter()
                .all(|(k, v)| !k.ends_with(".token") || v == "file:<member-token>"),
            "only the stand-in, never a token"
        );
        Ok(())
    }

    #[test]
    fn the_names_wanted_are_the_names_the_settings_declare() -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        for catalogs in [
            &[][..],
            &["main", "Analytics", "Sales-EU", "samples", "2024"][..],
        ] {
            let catalogs: Vec<String> = catalogs.iter().map(|&c| c.to_owned()).collect();
            let s = catalog_settings(&inputs("https://p/iceberg/", &catalogs, &folder))?;
            assert_eq!(declared_in(&s.settings), declared_names(&catalogs));
        }
        assert_eq!(
            declared_names(&["Main".to_owned(), "Sales-EU".to_owned()]),
            ["main", "samples"]
        );
        Ok(())
    }

    #[test]
    fn metric_views_are_declared_only_with_an_address_and_on_both_paths()
    -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        let catalogs = vec!["acme".to_owned()];
        let url = "http://127.0.0.1:7001/internal/compute/v1/w/ws1";
        for path in [
            inputs("https://p/iceberg/", &catalogs, &folder),
            statement("http://127.0.0.1:7001", &catalogs, &folder),
        ] {
            let without = catalog_settings(&path)?;
            assert!(
                !without
                    .settings
                    .iter()
                    .any(|(k, _)| k.contains("metricViews")),
                "an older engine refuses the option at start"
            );
            let with = catalog_settings(&CatalogInputs {
                metric_views_url: Some(url),
                ..path.clone()
            })?;
            for c in ["acme", "samples"] {
                let key = format!("krishiv.catalog.{c}.option.metricViewsUrl");
                assert_eq!(get(&with, &key), Some(url));
            }
            // Nothing else changes: no other setting, no weaker transport.
            let rest: Vec<_> = with
                .settings
                .into_iter()
                .filter(|(k, _)| !k.ends_with(".option.metricViewsUrl"))
                .collect();
            assert_eq!(rest, without.settings);
            for bad in [
                "http://10.0.0.5/internal/compute/v1/w/ws1",
                "https://u:p@platform.example/w/ws1",
                "https://platform.example/w/ws1?x=y",
                "not a url",
            ] {
                assert_eq!(
                    catalog_settings(&CatalogInputs {
                        metric_views_url: Some(bad),
                        ..path.clone()
                    }),
                    Err(CatalogSettingsError::Root),
                    "{bad}: the credential would go there"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn samples_is_declared_once_even_when_it_exists() -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        let catalogs = vec!["samples".to_owned(), "samples".to_owned()];
        let s = catalog_settings(&inputs("https://p/iceberg/", &catalogs, &folder))?;
        let types = s
            .settings
            .iter()
            .filter(|(k, _)| k.ends_with(".type"))
            .count();
        assert_eq!(types, 1);
        Ok(())
    }

    #[test]
    fn a_catalog_the_engine_cannot_declare_is_named_not_written() -> Result<(), CatalogSettingsError>
    {
        let folder = PathBuf::from("/lake/o/a/w/b");
        let catalogs: Vec<String> = [
            "Sales-EU", "système", "system", "vended", "9lives", "ok_2", "Sales",
        ]
        .map(str::to_owned)
        .into();
        let s = catalog_settings(&inputs("https://p/iceberg/", &catalogs, &folder))?;
        assert_eq!(
            s.skipped,
            ["9lives", "Sales-EU", "system", "système", "vended"]
        );
        assert!(get(&s, "krishiv.catalog.ok_2.type").is_some());
        // Declared under the fold, the warehouse keeps the name as written.
        assert_eq!(
            get(&s, "krishiv.catalog.sales.warehouse"),
            Some("acme/Sales")
        );
        assert!(
            !s.settings
                .iter()
                .any(|(k, _)| k.contains("Sales") || k.contains("system."))
        );
        Ok(())
    }

    #[test]
    fn plain_http_only_on_loopback() -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        for root in [
            "http://127.0.0.1:8080/iceberg/",
            "http://localhost:8080/iceberg/",
            "http://[::1]:1/iceberg/",
        ] {
            let s = catalog_settings(&inputs(root, &[], &folder))?;
            assert_eq!(
                get(&s, "krishiv.catalog.samples.allowInsecure"),
                Some("true"),
                "{root}"
            );
        }
        for root in [
            "http://10.0.0.5/iceberg/",
            "http://platform.example/iceberg/",
            "https://u:p@platform.example/iceberg/",
            "https://platform.example/iceberg/?token=x",
            "ftp://platform.example/iceberg/",
            "http://[::1]x/iceberg/",
            "http://[::1]:8x/iceberg/",
            "http://[::1]:/iceberg/",
            "http://localhost:8x/iceberg/",
            "http://localhost:99999/iceberg/",
            "http://localhost:+80/iceberg/",
            "http://127.0.0.1:/iceberg/",
            "https://platform.example:443x/iceberg/",
            "not a url",
        ] {
            assert_eq!(
                catalog_settings(&inputs(root, &[], &folder)),
                Err(CatalogSettingsError::Root),
                "{root}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_folder_and_workspace_are_checked() {
        for folder in ["relative/o/a", "/lake/../etc", "/lake/./o", "/lake/a,b"] {
            assert_eq!(
                catalog_settings(&inputs("https://p/iceberg/", &[], Path::new(folder))),
                Err(CatalogSettingsError::Folder),
                "{folder}"
            );
        }
        let folder = PathBuf::from("/lake/o/a/w/b");
        for ws in [
            "",
            "a/b",
            "a\nb",
            "w<member-token>",
            "<client-ca>",
            "x<compute-internal-url>",
        ] {
            let mut i = inputs("https://p/iceberg/", &[], &folder);
            i.workspace_name = ws;
            assert_eq!(
                catalog_settings(&i),
                Err(CatalogSettingsError::Workspace),
                "{ws:?}"
            );
        }
    }

    const MEMBER: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

    fn statement<'a>(
        listener: &'a str,
        catalogs: &'a [String],
        folder: &'a Path,
    ) -> CatalogInputs<'a> {
        let mut i = inputs(
            "http://127.0.0.1:7001/internal/compute/v1/iceberg/",
            catalogs,
            folder,
        );
        i.auth = CatalogAuth::Statement {
            listener_root: listener,
            member: MEMBER,
        };
        i
    }

    #[test]
    fn a_statement_member_exchanges_the_assertion_and_sends_no_member_token()
    -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        let catalogs = vec!["acme".to_owned()];
        let s = catalog_settings(&statement("http://127.0.0.1:7001", &catalogs, &folder))?;
        let mut sorted = s.settings.clone();
        sorted.sort();
        assert_eq!(s.settings, sorted, "sorted by key");
        for c in ["acme", "samples"] {
            let k = |f: &str| format!("krishiv.catalog.{c}.{f}");
            assert_eq!(get(&s, &k("type")), Some("iceberg-rest"));
            assert_eq!(get(&s, &k("auth")), Some("delegated"));
            assert_eq!(get(&s, &k("delegation")), Some("exchange"));
            assert_eq!(get(&s, &k("audience")), Some("krishiv:internal:compute"));
            assert_eq!(
                get(&s, &k("tokenEndpoint")),
                Some("http://127.0.0.1:7001/internal/compute/v1/statement/token")
            );
            assert_eq!(get(&s, &k("actorToken")), Some("none"));
            assert_eq!(get(&s, &k("allowInsecure")), Some("true"));
            assert_eq!(get(&s, &k("option.write")), Some("true"));
            assert_eq!(get(&s, &k("token")), None, "no member token");
            assert_eq!(get(&s, &k("option.actAsUser")), None, "no act-as header");
        }
        assert!(
            !s.settings
                .iter()
                .any(|(_, v)| v.contains(MEMBER_TOKEN_PATH)),
            "the member token is in no setting"
        );
        let a = |f: &str| format!("krishiv.auth.impersonation.assertion.{f}");
        assert_eq!(
            get(&s, "krishiv.auth.impersonation.signedAssertion"),
            Some("true")
        );
        assert_eq!(get(&s, &a("issuer")), Some("http://127.0.0.1:7001"));
        assert_eq!(
            get(&s, &a("audience")),
            Some("krishiv:member:01900000-0000-7000-8000-000000000001")
        );
        assert_eq!(
            get(&s, &a("jwksUri")),
            Some("http://127.0.0.1:7001/internal/compute/v1/statement/keys")
        );
        assert_eq!(get(&s, &a("algorithms")), Some("ES256"));
        assert_eq!(get(&s, &a("maxLifetime")), Some("24h"));
        assert_eq!(get(&s, &a("allowInsecureIssuer")), Some("true"));
        for limit in ["maxExchangesPerMinute", "maxDistinctExchangesPerMinute"] {
            let v = get(&s, &format!("krishiv.catalog.delegation.{limit}"))
                .and_then(|v| v.parse::<u32>().ok());
            assert!(v.is_some_and(|v| v >= 10_000), "{limit} raised: {v:?}");
        }
        Ok(())
    }

    #[test]
    fn the_statement_listener_is_an_origin_and_plain_http_only_on_loopback()
    -> Result<(), CatalogSettingsError> {
        let folder = PathBuf::from("/lake/o/a/w/b");
        // A trailing slash is dropped: the issuer is compared as written with the `iss` platformd signs.
        let s = catalog_settings(&statement("https://platform.example/", &[], &folder))?;
        assert_eq!(
            get(&s, "krishiv.auth.impersonation.assertion.issuer"),
            Some("https://platform.example")
        );
        assert_eq!(
            get(
                &s,
                "krishiv.auth.impersonation.assertion.allowInsecureIssuer"
            ),
            None
        );
        // The Iceberg root of these inputs is loopback http, so the catalog still takes plain http for it.
        assert_eq!(
            get(&s, "krishiv.catalog.samples.allowInsecure"),
            Some("true")
        );
        for listener in [
            "http://10.0.0.5:7001",
            "http://127.0.0.1:7001/internal",
            "https://u:p@platform.example",
            "not a url",
        ] {
            assert_eq!(
                catalog_settings(&statement(listener, &[], &folder)),
                Err(CatalogSettingsError::Root),
                "{listener}"
            );
        }
        Ok(())
    }

    fn in_bucket<'a>(
        catalogs: &'a [String],
        endpoint: &'a str,
        local_folder: Option<&'a Path>,
    ) -> CatalogInputs<'a> {
        let mut i = statement("http://127.0.0.1:7001", catalogs, Path::new("/unused"));
        i.storage = CatalogStorage::Vended {
            local_folder,
            endpoint,
            region: "us-east-1",
        };
        i
    }

    #[test]
    fn tables_in_a_bucket_are_read_with_the_key_of_each_table_and_by_no_path()
    -> Result<(), CatalogSettingsError> {
        let catalogs = vec!["acme".to_owned()];
        let local = PathBuf::from("/var/lib/krishiv/local/o/a/w/b");
        let s = catalog_settings(&in_bucket(&catalogs, "http://minio:9000/", Some(&local)))?;
        let mut sorted = s.settings.clone();
        sorted.sort();
        assert_eq!(s.settings, sorted, "sorted by key");
        for c in ["acme", "samples"] {
            assert_eq!(
                get(&s, &format!("krishiv.catalog.{c}.storage")),
                Some("vended")
            );
            assert_eq!(
                get(&s, &format!("krishiv.catalog.{c}.auth")),
                Some("delegated")
            );
        }
        assert_eq!(get(&s, "fs.s3a.endpoint"), Some("http://minio:9000"));
        assert_eq!(get(&s, "fs.s3a.endpoint.region"), Some("us-east-1"));
        assert_eq!(get(&s, "fs.s3a.path.style.access"), Some("true"));
        assert_eq!(
            get(&s, "krishiv.io.local.allowedRoots"),
            Some("/var/lib/krishiv/local/o/a/w/b")
        );
        assert!(
            !s.settings.iter().any(|(k, _)| {
                let k = k.to_ascii_lowercase();
                k.contains("objectstore") || k.contains("access.key") || k.contains("secret")
            }),
            "no allowed bucket path and no key: {:?}",
            s.settings
        );

        let s = catalog_settings(&in_bucket(&catalogs, "https://s3.example", None))?;
        assert_eq!(
            get(&s, "krishiv.io.local.allowedRoots"),
            None,
            "without a local folder no local path is allowed"
        );
        Ok(())
    }

    #[test]
    fn tables_in_a_bucket_need_the_statement_path() {
        let mut i = in_bucket(&[], "http://minio:9000", None);
        i.auth = CatalogAuth::MemberToken;
        assert_eq!(
            catalog_settings(&i),
            Err(CatalogSettingsError::StoreNeedsStatements)
        );
    }

    #[test]
    fn the_stores_address_region_and_local_folder_are_checked() {
        for endpoint in [
            "",
            "minio:9000",
            "s3://bucket",
            "http://u:p@minio:9000",
            "http://minio:9000/bucket",
            "http://minio:9000?x=y",
            "http://minio:9x",
            "http://<client-ca>",
            "http://minio, other",
        ] {
            assert_eq!(
                catalog_settings(&in_bucket(&[], endpoint, None)),
                Err(CatalogSettingsError::Store),
                "{endpoint:?}"
            );
        }
        for region in ["", "eu west", "<member-token>"] {
            let mut i = in_bucket(&[], "http://minio:9000", None);
            i.storage = CatalogStorage::Vended {
                local_folder: None,
                endpoint: "http://minio:9000",
                region,
            };
            assert_eq!(
                catalog_settings(&i),
                Err(CatalogSettingsError::Store),
                "{region:?}"
            );
        }
        assert_eq!(
            catalog_settings(&in_bucket(
                &[],
                "http://minio:9000",
                Some(Path::new("/local/../etc"))
            )),
            Err(CatalogSettingsError::Folder)
        );
    }
}
