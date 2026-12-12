// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `cargo xtask workspace-lints`: every crate takes the workspace's lints, and those forbid
//! `unsafe` (platform security CI for 0.1, `forbid(unsafe_code)` in every crate).
//!
//! A crate without `[lints] workspace = true` builds with none of the workspace's lints, so
//! `unsafe_code = "forbid"` would not reach it; a crate's own lint table would let it lower one.
//! `forbid` itself cannot be lowered by an `#[allow]` or `#[expect]` in the source.

use std::path::Path;

use serde::Deserialize;

/// The levels the root manifest must set in `[workspace.lints.rust]`.
const REQUIRED_RUST: &[(&str, &str)] = &[("unsafe_code", "forbid")];

#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Package {
    id: String,
    name: String,
    manifest_path: String,
}

/// Checks the root manifest's text: each [`REQUIRED_RUST`] level is set as given.
fn check_root(text: &str) -> Vec<String> {
    let doc: toml::Table = match toml::from_str(text) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("Cargo.toml: {e}")],
    };
    let rust = doc
        .get("workspace")
        .and_then(|w| w.get("lints"))
        .and_then(|l| l.get("rust"));
    REQUIRED_RUST
        .iter()
        .filter_map(|(lint, level)| {
            // A lint is a level string or a table `{ level = "...", priority = N }`.
            let found = rust.and_then(|r| r.get(*lint)).and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("level").and_then(toml::Value::as_str))
            });
            (found != Some(*level)).then(|| {
                format!(
                    "Cargo.toml: [workspace.lints.rust] must set {lint} = \"{level}\" (found {})",
                    found.map_or_else(|| "nothing".to_owned(), |f| format!("\"{f}\""))
                )
            })
        })
        .collect()
}

/// Checks one member manifest's text: its `[lints]` is exactly `workspace = true`.
fn check_member(name: &str, path: &str, text: &str) -> Option<String> {
    let doc: toml::Table = match toml::from_str(text) {
        Ok(doc) => doc,
        Err(e) => return Some(format!("{path}: {e}")),
    };
    let lints = doc.get("lints").and_then(toml::Value::as_table);
    let inherits = lints.is_some_and(|l| {
        l.len() == 1 && l.get("workspace").and_then(toml::Value::as_bool) == Some(true)
    });
    (!inherits).then(|| {
        format!(
            "{path}: crate `{name}` must have `[lints]` with only `workspace = true`, so the \
             workspace lints (unsafe_code = \"forbid\") apply to it"
        )
    })
}

/// Checks the root manifest and every workspace member of `cargo metadata` JSON.
pub(crate) fn check(root: &Path, metadata: &str) -> Result<(), Vec<String>> {
    let md: Metadata =
        serde_json::from_str(metadata).map_err(|e| vec![format!("cargo metadata: {e}")])?;
    let root_text = std::fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|e| vec![format!("Cargo.toml: {e}")])?;
    let mut errors = check_root(&root_text);
    for pkg in md
        .packages
        .iter()
        .filter(|p| md.workspace_members.contains(&p.id))
    {
        let shown = Path::new(&pkg.manifest_path)
            .strip_prefix(root)
            .map_or_else(|_| pkg.manifest_path.clone(), |p| p.display().to_string());
        match std::fs::read_to_string(&pkg.manifest_path) {
            Ok(text) => errors.extend(check_member(&pkg.name, &shown, &text)),
            Err(e) => errors.push(format!("{shown}: {e}")),
        }
    }
    if errors.is_empty() {
        println!("workspace-lints: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::{check_member, check_root};

    #[test]
    fn the_root_must_forbid_unsafe() {
        assert!(check_root("[workspace.lints.rust]\nunsafe_code = \"forbid\"\n").is_empty());
        assert!(
            check_root("[workspace.lints.rust]\nunsafe_code = { level = \"forbid\" }\n").is_empty()
        );
        assert_eq!(
            check_root("[workspace.lints.rust]\nunsafe_code = \"deny\"\n").len(),
            1,
            "deny can be lowered by an allow in the source; forbid cannot"
        );
        assert_eq!(check_root("[workspace]\nmembers = []\n").len(), 1);
    }

    #[test]
    fn a_member_must_inherit_and_add_nothing() {
        let ok = "[package]\nname = \"a\"\n[lints]\nworkspace = true\n";
        assert_eq!(check_member("a", "crates/a/Cargo.toml", ok), None);
        for bad in [
            "[package]\nname = \"a\"\n",
            "[package]\nname = \"a\"\n[lints]\nworkspace = false\n",
            "[package]\nname = \"a\"\n[lints.rust]\nunsafe_code = \"allow\"\n",
            "[package]\nname = \"a\"\n[lints]\nworkspace = true\n[lints.rust]\nunsafe_code = \"allow\"\n",
        ] {
            assert!(
                check_member("a", "crates/a/Cargo.toml", bad).is_some(),
                "{bad}"
            );
        }
    }

    #[test]
    fn this_workspace_passes() {
        let root = crate::files::test_root();
        let text = std::fs::read_to_string(root.join("Cargo.toml")).unwrap_or_default();
        assert!(check_root(&text).is_empty());
        let xtask = std::fs::read_to_string(root.join("xtask/Cargo.toml")).unwrap_or_default();
        assert_eq!(check_member("xtask", "xtask/Cargo.toml", &xtask), None);
    }
}
