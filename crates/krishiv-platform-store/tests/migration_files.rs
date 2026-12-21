// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Migration file names: `<UTC timestamp YYYYMMDDHHMMSS>_<module>_<what>.sql`, versions unique and in order, each
//! file starting with its SPDX and copyright lines and setting `lock_timeout` before any statement. "Later than
//! every version on main" is the `migrations` gate's, which knows main.

use std::error::Error;
use std::fs;
use std::path::Path;

const SPDX: &str = "-- SPDX-License-Identifier: AGPL-3.0-only";
const LOCK_TIMEOUT: &str = "SET lock_timeout = '5s';";

/// A real UTC date and time, `YYYYMMDDHHMMSS`.
fn timestamp_ok(version: &str) -> bool {
    if version.len() != 14 || !version.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let field = |from: usize, to: usize| version[from..to].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (field(0, 4), field(4, 6), field(6, 8));
    let (hour, minute, second) = (field(8, 10), field(10, 12), field(12, 14));
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}

/// `<module>_<what>`: both non-empty, lower case, digits and `_`, `<what>` may hold more `_`.
fn module_and_what_ok(rest: &str) -> bool {
    let allowed = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    rest.split_once('_').is_some_and(|(module, what)| {
        !module.is_empty()
            && !what.is_empty()
            && !what.starts_with('_')
            && !what.ends_with('_')
            && allowed(module)
            && allowed(what)
    })
}

/// The SPDX line exactly, a copyright line, and `lock_timeout` as the first statement: only comments and blank
/// lines come before it, so it limits every statement's lock wait.
///
/// The one other form is a `-- no-transaction` file (sqlx's marker, which must be its first line, before the SPDX
/// line) that holds one `CREATE [UNIQUE] INDEX CONCURRENTLY` or `DROP INDEX CONCURRENTLY` statement: that cannot run in a
/// transaction, and sqlx sends a file's statements as one query, which Postgres runs as one, so a `SET` before it
/// would make it fail. Its build waits for older transactions rather than for a lock, and blocks no reads or writes.
fn text_ok(text: &str) -> Result<(), &'static str> {
    let no_tx = text.starts_with("-- no-transaction\n");
    let mut lines = text.lines().skip(usize::from(no_tx));
    if lines.next() != Some(SPDX) {
        return Err("SPDX line");
    }
    let copyright = lines.next().unwrap_or_default();
    let year = copyright.strip_prefix("-- Copyright ").and_then(|r| {
        // New files name Krishiv AI; older ones keep "Krishiv authors", because sqlx's checksum of an applied
        // migration covers its comments (licensing.toml, `former_holder`).
        r.strip_suffix(" Krishiv AI")
            .or_else(|| r.strip_suffix(" Krishiv authors"))
    });
    if !year.is_some_and(|y| y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit())) {
        return Err("copyright line");
    }
    let code: Vec<&str> = lines
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("--"))
        .collect();
    let first = code.first().copied();
    if no_tx {
        let concurrent = first.is_some_and(|l| {
            [
                "CREATE INDEX CONCURRENTLY ",
                "CREATE UNIQUE INDEX CONCURRENTLY ",
                "DROP INDEX CONCURRENTLY ",
            ]
            .iter()
            .any(|form| l.starts_with(form))
        });
        // One statement: one `;` in all the code, and it ends the code (two statements on one line are two, and
        // Postgres runs them as one implicit transaction, which a concurrent build refuses).
        let joined = code.join("\n");
        if !concurrent || joined.matches(';').count() != 1 || !joined.ends_with(';') {
            return Err("one CREATE or DROP INDEX CONCURRENTLY statement in a no-transaction file");
        }
        return Ok(());
    }
    if first != Some(LOCK_TIMEOUT) {
        return Err("lock_timeout as the first statement");
    }
    Ok(())
}

/// What is wrong with one migration file, if anything; its version otherwise.
fn check(name: &str, text: &str) -> Result<String, String> {
    let stem = name
        .strip_suffix(".sql")
        .ok_or(format!("{name}: not a .sql file"))?;
    let (version, rest) = stem
        .split_once('_')
        .ok_or(format!("{name}: no `_` after the version"))?;
    if !timestamp_ok(version) {
        return Err(format!("{name}: version is not a UTC timestamp"));
    }
    if !module_and_what_ok(rest) {
        return Err(format!("{name}: `<module>_<what>` in lower case"));
    }
    text_ok(text).map_err(|what| format!("{name}: {what}"))?;
    Ok(version.to_owned())
}

#[test]
fn migration_files_are_named_and_start_as_the_rules_say() -> Result<(), Box<dyn Error>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut versions = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let text = fs::read_to_string(&path)?;
        versions.push(check(&name, &text)?);
    }
    let mut sorted = versions.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        versions.len(),
        "two migrations share a version"
    );
    assert!(!versions.is_empty());
    Ok(())
}

#[test]
fn the_rules_refuse_what_they_should() {
    let good = format!(
        "{SPDX}\n-- Copyright 2026 Krishiv AI\n-- What it does.\n{LOCK_TIMEOUT}\nCREATE TABLE t ();\n"
    );
    assert_eq!(
        check("20240229235959_store_create_table.sql", &good).as_deref(),
        Ok("20240229235959")
    );
    for name in [
        "20260230120000_store_create_table.sql",
        "20261127250000_store_create_table.sql",
        "20261127126000_store_create_table.sql",
        "20230229120000_store_create_table.sql",
        "20261327120000_store_create_table.sql",
        "20261127200000_store_.sql",
        "20261127200000__create_table.sql",
        "20261127200000_store.sql",
        "20261127200000_Store_create.sql",
    ] {
        assert!(check(name, &good).is_err(), "{name} passed");
    }
    let name = "20261127200000_store_create_table.sql";
    for text in [
        format!("{SPDX}\n{LOCK_TIMEOUT}\n"),
        format!("{SPDX} extra\n-- Copyright 2026 Krishiv AI\n{LOCK_TIMEOUT}\n"),
        format!("{SPDX}\n-- Copyright 2026 Krishiv AI\n-- {LOCK_TIMEOUT}\nCREATE TABLE t ();\n"),
        format!("{SPDX}\n-- Copyright 2026 Krishiv AI\nCREATE TABLE t ();\n{LOCK_TIMEOUT}\n"),
    ] {
        assert!(check(name, &text).is_err(), "{text:?} passed");
    }
    let head = format!("-- no-transaction\n{SPDX}\n-- Copyright 2026 Krishiv AI\n-- Why.\n");
    let index = "CREATE INDEX CONCURRENTLY i\n    ON t (a);\n";
    assert!(check(name, &format!("{head}{index}")).is_ok());
    assert!(check(name, &format!("{head}DROP INDEX CONCURRENTLY i;\n")).is_ok());
    let unique = "CREATE UNIQUE INDEX CONCURRENTLY i ON t (a);\n";
    assert!(check(name, &format!("{head}{unique}")).is_ok());
    for text in [
        format!("{head}{LOCK_TIMEOUT}\n{index}"),
        format!("{head}{index}CREATE INDEX CONCURRENTLY j ON t (b);\n"),
        format!("{head}CREATE TABLE t ();\n"),
        format!("{head}CREATE INDEX CONCURRENTLY i ON t (a); SELECT 1;\n"),
        format!("{head}CREATE INDEX CONCURRENTLY i ON t (a); SELECT 1\n"),
        format!("{SPDX}\n-- no-transaction\n-- Copyright 2026 Krishiv AI\n{index}"),
        format!("{SPDX}\n-- Copyright 2026 Krishiv AI\n{index}"),
    ] {
        assert!(check(name, &text).is_err(), "{text:?} passed");
    }
}
