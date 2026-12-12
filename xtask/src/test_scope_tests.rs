// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tests of the pull request's test scope.

use super::*;

/// `cargo metadata` JSON: members `(name, dir, deps)` under `/ws`, plus one registry package `serde`.
fn metadata(members: &[(&str, &str, &[&str])]) -> String {
    let mut packages: Vec<serde_json::Value> = members
        .iter()
        .map(|(name, dir, deps)| {
            serde_json::json!({
                "id": format!("path+file:///ws/{dir}#{name}@0.1.0"),
                "name": name,
                "manifest_path": format!("/ws/{dir}/Cargo.toml"),
                "dependencies": deps.iter().map(|d| serde_json::json!({"name": d})).collect::<Vec<_>>(),
            })
        })
        .collect();
    packages.push(serde_json::json!({
        "id": "registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0",
        "name": "serde",
        "manifest_path": "/reg/serde/Cargo.toml",
        "dependencies": [],
    }));
    let ids: Vec<String> = members
        .iter()
        .map(|(name, dir, _)| format!("path+file:///ws/{dir}#{name}@0.1.0"))
        .collect();
    serde_json::json!({"packages": packages, "workspace_members": ids, "workspace_root": "/ws"})
        .to_string()
}

fn ws() -> String {
    metadata(&[
        ("types", "crates/types", &["serde"]),
        ("store", "crates/store", &["types"]),
        ("api", "crates/api", &["store", "types"]),
        ("testkit", "crates/testkit", &[]),
        ("records", "crates/records", &["types"]),
        ("platformd", "crates/platformd", &["api"]),
        ("xtask", "xtask", &[]),
    ])
}

/// The scope of `paths` as a list; `None` is the whole workspace.
fn names(md: &str, paths: &[&str]) -> Option<Vec<String>> {
    scope(md, paths)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .map(|s| s.into_iter().collect())
}

#[test]
fn a_crate_change_tests_the_crate_and_its_dependents() {
    let got = names(&ws(), &["crates/store/src/lib.rs"]);
    assert_eq!(
        got,
        Some(vec!["api".into(), "platformd".into(), "store".into()])
    );
}

#[test]
fn a_dev_dependency_counts_as_a_dependent() {
    let md = metadata(&[
        ("a", "crates/a", &[]),
        ("b", "crates/b", &["a"]),
        ("c", "crates/c", &[]),
    ]);
    let got = names(&md, &["crates/a/tests/it.rs"]);
    assert_eq!(got, Some(vec!["a".into(), "b".into()]));
}

#[test]
fn docs_and_the_console_add_no_crate() {
    let got = names(
        &ws(),
        &[
            "crates/testkit/src/x.rs",
            "docs/a.md",
            "ui/apps/console/x.ts",
            "README.md",
        ],
    );
    assert_eq!(got, Some(vec!["testkit".into()]));
}

#[test]
fn a_path_outside_every_crate_tests_the_workspace() {
    for p in [
        "Cargo.lock",
        "Cargo.toml",
        ".sqlx/query-1.json",
        ".config/nextest.toml",
        ".github/workflows/ci.yml",
    ] {
        assert_eq!(names(&ws(), &["crates/testkit/src/x.rs", p]), None, "{p}");
    }
}

#[test]
fn a_crate_named_like_a_prefix_of_another_is_not_matched_by_it() {
    let md = metadata(&[("a", "crates/a", &[]), ("ab", "crates/ab", &[])]);
    assert_eq!(
        names(&md, &["crates/ab/src/lib.rs"]),
        Some(vec!["ab".into()])
    );
}

#[test]
fn every_crate_in_scope_is_the_workspace() {
    let md = metadata(&[("a", "crates/a", &[]), ("b", "crates/b", &["a"])]);
    assert_eq!(names(&md, &["crates/a/src/lib.rs"]), None);
}

#[test]
fn no_paths_is_the_workspace() {
    assert_eq!(names(&ws(), &[]), None);
}

#[test]
fn xtask_is_a_crate_of_its_own() {
    assert_eq!(
        names(&ws(), &["xtask/src/main.rs"]),
        Some(vec!["xtask".into()])
    );
}

#[test]
fn bad_metadata_is_an_error() {
    assert!(scope("{}", &["crates/a/src/lib.rs"]).is_err());
    let outside = r#"{"packages":[{"id":"x","name":"x","manifest_path":"/elsewhere/Cargo.toml","dependencies":[]}],
                      "workspace_members":["x"],"workspace_root":"/ws"}"#;
    assert!(scope(outside, &["crates/a/src/lib.rs"]).is_err());
}

#[test]
fn a_member_nested_in_another_is_matched_by_the_longer_directory() {
    let md = metadata(&[
        ("outer", "crates/outer", &[]),
        ("inner", "crates/outer/inner", &[]),
        ("c", "crates/c", &[]),
    ]);
    assert_eq!(
        names(&md, &["crates/outer/inner/src/lib.rs"]),
        Some(vec!["inner".into()])
    );
    assert_eq!(
        names(&md, &["crates/outer/src/lib.rs"]),
        Some(vec!["outer".into()])
    );
}

#[test]
fn a_markdown_file_in_a_crate_counts_for_that_crate() {
    assert_eq!(
        names(&ws(), &["crates/testkit/README.md"]),
        Some(vec!["testkit".into()])
    );
}
