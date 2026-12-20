// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The test scope of a pull request (PR/queue CI split): the workspace crates a PR's changed paths touch and every
//! workspace crate that depends on them, by any kind of dependency (a dev-dependency runs the changed code in its
//! tests). A path outside every crate that is not documentation or the console (the root manifest, the lock file,
//! `.sqlx/`, `.config/`, toolchain and lint files, workflows, scripts) can change any test, so it gives the whole
//! workspace. The merge queue and nightly always test the whole workspace; a push to `main` runs no tests.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::policy;

#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
    workspace_root: String,
}

#[derive(Debug, Deserialize)]
struct Package {
    id: String,
    name: String,
    manifest_path: String,
    dependencies: Vec<Dependency>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    name: String,
}

/// The crates to test, sorted; `None` is the whole workspace. `paths` are repository-relative.
pub(crate) fn scope(
    metadata_json: &str,
    paths: &[&str],
) -> Result<Option<BTreeSet<String>>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let md: Metadata =
        serde_json::from_str(metadata_json).map_err(|e| format!("invalid cargo metadata: {e}"))?;
    let root = format!("{}/", md.workspace_root.trim_end_matches('/'));
    let members: BTreeSet<&str> = md.workspace_members.iter().map(String::as_str).collect();
    // Each member's directory relative to the root, with a trailing slash; the root package (none here) has "".
    let mut dirs: Vec<(String, &str)> = Vec::new();
    for p in md
        .packages
        .iter()
        .filter(|p| members.contains(p.id.as_str()))
    {
        let rel = p
            .manifest_path
            .strip_prefix(&root)
            .and_then(|m| m.strip_suffix("Cargo.toml"))
            .ok_or_else(|| format!("{}: manifest {} is outside {root}", p.name, p.manifest_path))?;
        dirs.push((rel.to_owned(), p.name.as_str()));
    }
    // The longest directory first, so a nested crate wins over its parent.
    dirs.sort_by_key(|(d, _)| std::cmp::Reverse(d.len()));
    let mut touched: BTreeSet<&str> = BTreeSet::new();
    for path in paths {
        if path.starts_with("ui/") || policy::is_docs(path) {
            continue;
        }
        match dirs
            .iter()
            .find(|(d, _)| !d.is_empty() && path.starts_with(d.as_str()))
        {
            Some((_, name)) => {
                touched.insert(name);
            }
            None => return Ok(None),
        }
    }
    // Reverse dependencies among the members, to a fixed point.
    let mut users: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let names: BTreeSet<&str> = dirs.iter().map(|(_, n)| *n).collect();
    for p in md
        .packages
        .iter()
        .filter(|p| members.contains(p.id.as_str()))
    {
        for d in p
            .dependencies
            .iter()
            .filter(|d| names.contains(d.name.as_str()))
        {
            users
                .entry(d.name.as_str())
                .or_default()
                .push(p.name.as_str());
        }
    }
    let mut todo: Vec<&str> = touched.iter().copied().collect();
    while let Some(n) = todo.pop() {
        for u in users.get(n).into_iter().flatten() {
            if touched.insert(u) {
                todo.push(u);
            }
        }
    }
    if touched.len() == names.len() {
        return Ok(None);
    }
    Ok(Some(touched.into_iter().map(str::to_owned).collect()))
}

#[cfg(test)]
#[path = "test_scope_tests.rs"]
mod tests;
