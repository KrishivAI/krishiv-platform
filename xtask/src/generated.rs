// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `cargo xtask generated`: the `generated` gate. Runs the `check` of every file listed in `generated.toml`; a
//! check fails when the committed file differs from what its `generate` command writes. Commands are `cargo xtask
//! <args>` only, split on blanks and run without a shell.

use std::path::Path;
use std::process::Command;

use serde::Deserialize;

/// The list of generated files, at the root.
pub(crate) const LIST_PATH: &str = "generated.toml";

/// The only program a listed command may start, and its first argument.
const PREFIX: [&str; 2] = ["cargo", "xtask"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(default)]
    file: Vec<Entry>,
}

/// One generated file and the commands that write and compare it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The committed file, relative to the root.
    pub(crate) path: String,
    /// The command that writes it.
    pub(crate) generate: String,
    /// The command that fails when the committed file differs.
    pub(crate) check: String,
    /// Where the spec asks for it.
    pub(crate) spec: String,
}

/// The arguments after `cargo xtask` of one listed command, or why it is refused.
fn xtask_args(field: &str, command: &str) -> Result<Vec<String>, String> {
    let words: Vec<&str> = command.split_whitespace().collect();
    match words.as_slice() {
        [p0, p1, sub, rest @ ..] if [*p0, *p1] == PREFIX => {
            // `precheck` runs this gate, so it would start processes without end too (Fable 06d12cb, nit 1).
            if matches!(*sub, "generated" | "precheck") {
                return Err(format!("{field} `{command}`: the gate does not run itself"));
            }
            if command.chars().any(|c| "|&;<>$`\\\"'(){}*?".contains(c)) {
                return Err(format!(
                    "{field} `{command}`: runs without a shell, so shell characters are refused"
                ));
            }
            Ok(std::iter::once(*sub)
                .chain(rest.iter().copied())
                .map(str::to_owned)
                .collect())
        }
        _ => Err(format!(
            "{field} `{command}`: only `cargo xtask <command>` is run"
        )),
    }
}

/// Parses and checks the list: every entry has a unique, relative path and `cargo xtask` commands, and the
/// check is the generate command plus `--check`.
pub(crate) fn parse(text: &str) -> Result<Vec<Entry>, Vec<String>> {
    let list: List = toml::from_str(text).map_err(|e| vec![format!("{LIST_PATH}: {e}")])?;
    let mut errors = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for e in &list.file {
        let at = format!("{LIST_PATH} `{}`", e.path);
        if e.path.is_empty() || e.path.starts_with('/') || e.path.split('/').any(|s| s == "..") {
            errors.push(format!(
                "{at}: the path is relative to the root, without `..`"
            ));
        }
        if seen.contains(&e.path.as_str()) {
            errors.push(format!("{at}: listed twice"));
        }
        seen.push(&e.path);
        let generate = xtask_args("generate", &e.generate).map_err(|m| format!("{at}: {m}"));
        let check = xtask_args("check", &e.check).map_err(|m| format!("{at}: {m}"));
        match (generate, check) {
            (Ok(g), Ok(c)) => {
                let mut want = g;
                want.push("--check".to_owned());
                if c != want {
                    errors.push(format!(
                        "{at}: the check is the generate command plus `--check` (`{} --check`)",
                        e.generate.trim()
                    ));
                }
            }
            (g, c) => errors.extend(g.err().into_iter().chain(c.err())),
        }
        if e.spec.trim().is_empty() {
            errors.push(format!(
                "{at}: `spec` names where the spec asks for the file"
            ));
        }
    }
    if list.file.is_empty() {
        errors.push(format!(
            "{LIST_PATH}: no `[[file]]`; the gate checks nothing"
        ));
    }
    if errors.is_empty() {
        Ok(list.file)
    } else {
        Err(errors)
    }
}

/// Runs every entry's check through `run` (the arguments after `cargo xtask`; `Ok(true)` when it passed) and
/// collects one error per failed or unstartable check. Every check runs, also after a failure.
pub(crate) fn run_checks(
    entries: &[Entry],
    mut run: impl FnMut(&[String]) -> Result<bool, String>,
) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for e in entries {
        let Ok(args) = xtask_args("check", &e.check) else {
            errors.push(format!("`{}`: check `{}` refused", e.path, e.check));
            continue;
        };
        match run(&args) {
            Ok(true) => println!("ok: {} ({})", e.path, e.check),
            Ok(false) => errors.push(format!(
                "`{}` differs from what `{}` writes: run it and commit the result ({})",
                e.path, e.generate, e.spec
            )),
            Err(m) => errors.push(format!("`{}`: `{}` did not run: {m}", e.path, e.check)),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// `cargo xtask generated`: every check of `generated.toml`, each as its own `cargo xtask` process in the root.
pub(crate) fn generated(root: &Path, rest: &[String]) -> Result<(), Vec<String>> {
    if !rest.is_empty() {
        return Err(vec!["usage: cargo xtask generated".to_owned()]);
    }
    let text = std::fs::read_to_string(root.join(LIST_PATH))
        .map_err(|e| vec![format!("{LIST_PATH}: {e}")])?;
    let entries = parse(&text)?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| PREFIX[0].into());
    run_checks(&entries, |args| {
        Command::new(&cargo)
            .arg(PREFIX[1])
            .args(args)
            .current_dir(root)
            .status()
            .map(|s| s.success())
            .map_err(|e| e.to_string())
    })
}

#[cfg(test)]
#[path = "generated_tests.rs"]
mod tests;
