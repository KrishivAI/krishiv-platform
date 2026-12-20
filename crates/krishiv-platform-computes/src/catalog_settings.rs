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
//! - **Storage.** In key mode `none` `loadTable` vends no key: the engine reads the managed folder with its own
//!   I/O (`allowed-prefixes`), confined to the workspace's folder `<root>o/<org>/w/<ws>/` by
//!   `krishiv.io.local.allowedRoots` (engine `ServerLocations`: whole path components, links resolved). The local
//!   backend reads that folder in place; the docker backend does not mount it, so its members read no managed table.
//! - **No `${name}` in a statement's text.** The engine would replace it with that setting's value, this file's
//!   folders and addresses among them; a statement cannot set a variable (its session only reads), so nothing is lost.
//! - **Which catalogs.** The engine's declared catalogs are fixed at start (server mode), so the list is the
//!   workspace's catalogs when the member starts, with `samples` always among them: a sample install after the start
//!   is then readable without a restart (before it, the catalog answers not found). A catalog whose folded name the
//!   engine cannot declare (it takes `[a-z_][a-z0-9_]*`, and refuses `spark_catalog`, `system`, `delegation`,
//!   `vended`) is left out and named in [`CatalogSettings::skipped`]; another engine client reaches it by its
//!   warehouse. A workspace name holding a stand-in (`<member-token>`, `<client-ca>`, `<compute-internal-url>`) is
//!   refused, since the backend would replace it inside the warehouse value.
//! - **Engine version.** `token = file:` read per request and `option.actAsUser` need an engine with engine PR #1239;
//!   an older engine refuses the unknown option and does not start, so whoever wires these settings into the
//!   compute loop checks the engine's version or revision first.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Component, Path};

/// The stand-in, in an engine setting's value, for the path of the member's token file, which only the backend
/// knows (as `<client-ca>` is for the member's client trust anchor): the backend crate's, which the backends replace.
pub use crate::backend::MEMBER_TOKEN_PATH;

use crate::backend::{CLIENT_CA_PATH, COMPUTE_INTERNAL_URL};
use krishiv_platform_types::names::fold;

/// The catalog a sample install makes (`samples::install`), declared on every member.
pub const SAMPLES_CATALOG: &str = "samples";

/// Catalog names the engine reserves.
const RESERVED: &[&str] = &["spark_catalog", "system", "delegation", "vended"];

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
    /// The workspace's managed folder, `<root>o/<org>/w/<ws>/`, an absolute local path.
    pub managed_folder: &'a Path,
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
    /// The Iceberg root is not an `http(s)://` URL without user information, query or fragment, or is `http://` on
    /// an address that is not loopback.
    #[error(
        "the Iceberg root for computes must be https://, or http:// on a loopback address, with no credentials"
    )]
    Root,
    /// The managed folder is not an absolute path without `.` or `..`, or holds a `,` (the engine's list separator).
    #[error("the managed folder must be an absolute path without `.`, `..`, `,`, `<` or `>`")]
    Folder,
    /// The workspace name would not survive in a warehouse value (empty, or holds `/` or a control character).
    #[error("the workspace name cannot name a warehouse")]
    Workspace,
}

/// The engine settings of `inputs` (see the module docs).
///
/// # Errors
/// [`CatalogSettingsError`] naming the input that cannot be written.
pub fn catalog_settings(
    inputs: &CatalogInputs<'_>,
) -> Result<CatalogSettings, CatalogSettingsError> {
    let insecure = check_root(inputs.iceberg_root)?;
    let folder = check_folder(inputs.managed_folder)?;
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
    let mut settings = vec![
        ("krishiv.io.local.allowedRoots".to_owned(), folder),
        (
            "spark.sql.variable.substitute".to_owned(),
            "false".to_owned(),
        ),
    ];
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
            (key("auth"), "token".to_owned()),
            (key("token"), format!("file:{MEMBER_TOKEN_PATH}")),
            (key("option.actAsUser"), "true".to_owned()),
            (key("option.write"), "true".to_owned()),
            (key("storage"), "allowed-prefixes".to_owned()),
        ]);
        if insecure {
            settings.push((key("allowInsecure"), "true".to_owned()));
        }
    }
    settings.sort();
    skipped.sort();
    Ok(CatalogSettings { settings, skipped })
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
    let bad = || CatalogSettingsError::Root;
    if root.contains(['@', '?', '#', '\\'])
        || root.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(bad());
    }
    let (secure, rest) = if let Some(rest) = root.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = root.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(bad());
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => {
            let (host, after) = v6.split_once(']').ok_or_else(bad)?;
            // After `]`: nothing, or `:<port>`.
            if !(after.is_empty() || after.strip_prefix(':').is_some_and(is_port)) {
                return Err(bad());
            }
            host
        }
        None => match authority.split_once(':') {
            Some((host, port)) if is_port(port) => host,
            Some(_) => return Err(bad()),
            None => authority,
        },
    };
    if host.is_empty() {
        return Err(bad());
    }
    if secure {
        return Ok(false);
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback());
    if loopback { Ok(true) } else { Err(bad()) }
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
            managed_folder: folder,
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
}
