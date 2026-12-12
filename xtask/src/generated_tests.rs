// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tests of `generated.rs`: the list's rules and running every check.

#![expect(
    clippy::unwrap_used,
    reason = "tests: a failed unwrap is the test failing"
)]

use super::*;

fn entry(path: &str, generate: &str, check: &str) -> String {
    format!(
        "[[file]]\npath = \"{path}\"\ngenerate = \"{generate}\"\ncheck = \"{check}\"\nspec = \"section 6.1\"\n"
    )
}

fn errors(text: &str) -> String {
    parse(text).err().unwrap().join("\n")
}

#[test]
fn the_real_list_parses() {
    let root = crate::files::test_root();
    let text = std::fs::read_to_string(root.join(LIST_PATH)).unwrap();
    let entries = parse(&text).unwrap();
    assert!(entries.iter().any(|e| e.path == "compat.json"));
    for e in &entries {
        assert!(
            root.join(&e.path).is_file(),
            "{} is listed but missing",
            e.path
        );
    }
}

#[test]
fn a_good_entry_passes() {
    let text = entry(
        "compat.json",
        "cargo xtask compat",
        "cargo xtask compat --check",
    );
    let entries = parse(&text).unwrap();
    assert_eq!(entries.len(), 1);
}

#[test]
fn refused_lists() {
    let cases = [
        (String::new(), "no `[[file]]`"),
        (entry("a", "sh -c x", "sh -c x --check"), "only `cargo xtask"),
        (entry("a", "cargo build", "cargo build --check"), "only `cargo xtask"),
        (entry("a", "cargo xtask", "cargo xtask --check"), "only `cargo xtask"),
        (
            entry("a", "cargo xtask generated", "cargo xtask generated --check"),
            "does not run itself",
        ),
        (
            entry("a", "cargo xtask precheck", "cargo xtask precheck --check"),
            "does not run itself",
        ),
        (
            entry("a", "cargo xtask compat; rm x", "cargo xtask compat; rm x --check"),
            "shell characters",
        ),
        (
            entry("a", "cargo xtask compat $(x)", "cargo xtask compat $(x) --check"),
            "shell characters",
        ),
        (
            entry("a", "cargo xtask compat", "cargo xtask other --check"),
            "plus `--check`",
        ),
        (
            entry("a", "cargo xtask compat", "cargo xtask compat"),
            "plus `--check`",
        ),
        (
            entry("/etc/x", "cargo xtask compat", "cargo xtask compat --check"),
            "relative to the root",
        ),
        (
            entry("../x", "cargo xtask compat", "cargo xtask compat --check"),
            "relative to the root",
        ),
        (
            format!(
                "{}{}",
                entry("a", "cargo xtask compat", "cargo xtask compat --check"),
                entry("a", "cargo xtask x", "cargo xtask x --check")
            ),
            "listed twice",
        ),
        (
            "[[file]]\npath = \"a\"\ngenerate = \"cargo xtask a\"\ncheck = \"cargo xtask a --check\"\nspec = \" \"\n"
                .to_owned(),
            "`spec` names",
        ),
        (
            format!(
                "{}extra = 1\n",
                entry("a", "cargo xtask a", "cargo xtask a --check")
            ),
            "unknown field",
        ),
    ];
    for (text, want) in cases {
        let got = errors(&text);
        assert!(got.contains(want), "{text:?}: wanted {want:?}, got {got:?}");
    }
}

#[test]
fn every_check_runs_and_each_failure_is_named() {
    let text = format!(
        "{}{}{}",
        entry("a.json", "cargo xtask a", "cargo xtask a --check"),
        entry(
            "b.json",
            "cargo xtask b --out b.json",
            "cargo xtask b --out b.json --check"
        ),
        entry("c.json", "cargo xtask c", "cargo xtask c --check"),
    );
    let entries = parse(&text).unwrap();
    let mut ran: Vec<Vec<String>> = Vec::new();
    let result = run_checks(&entries, |args| {
        ran.push(args.to_vec());
        match args[0].as_str() {
            "a" => Ok(false),
            "b" => Ok(true),
            _ => Err("no such file".to_owned()),
        }
    });
    let errors = result.err().unwrap();
    assert_eq!(
        ran,
        vec![
            vec!["a".to_owned(), "--check".to_owned()],
            vec![
                "b".into(),
                "--out".into(),
                "b.json".into(),
                "--check".into()
            ],
            vec!["c".to_owned(), "--check".to_owned()],
        ]
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].contains("`a.json` differs from what `cargo xtask a` writes"));
    assert!(errors[1].contains("`c.json`: `cargo xtask c --check` did not run: no such file"));
}

#[test]
fn all_checks_passing_is_ok() {
    let entries = parse(&entry("a", "cargo xtask a", "cargo xtask a --check")).unwrap();
    assert!(run_checks(&entries, |_| Ok(true)).is_ok());
}
