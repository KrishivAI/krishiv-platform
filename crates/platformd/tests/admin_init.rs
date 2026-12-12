// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The binary reads `krishiv admin init` as `platformd init` (ux finding K1: the console, the API's hints and the
//! docs name `krishiv admin init`, and the install links `krishiv` to `platformd`). The runs below stop at the
//! argument check, so no database is needed.

use std::error::Error;
use std::process::Command;

type TestResult = Result<(), Box<dyn Error>>;

fn run(words: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_platformd"))
        .args(words)
        .env_clear()
        .output()?;
    Ok((out.status.code(), String::from_utf8(out.stderr)?))
}

#[test]
fn admin_init_reaches_init() -> TestResult {
    // A flag init refuses: the answer is init's own usage error, not an unknown subcommand.
    let (code, stderr) = run(&["admin", "init", "--force"])?;
    assert_eq!(code, Some(2), "{stderr}");
    // The answer names the command the person typed (ux K1c), and the usage line both names.
    let Some(rest) = stderr.strip_prefix("krishiv admin init: ") else {
        return Err(format!("not named `krishiv admin init`: {stderr}").into());
    };
    assert!(!stderr.contains("unknown command"), "{stderr}");
    assert!(
        stderr.contains("usage: krishiv admin init (or platformd init) "),
        "{stderr}"
    );
    // The same words without `admin` give the same answer under init's own name.
    assert_eq!(
        run(&["init", "--force"])?,
        (code, format!("platformd init: {rest}"))
    );
    Ok(())
}

#[test]
fn admin_alone_or_before_another_word_stays_unknown() -> TestResult {
    for words in [&["admin"][..], &["admin", "serve"], &["init", "admin"]] {
        let (code, stderr) = run(words)?;
        assert_eq!(code, Some(2), "{words:?}: {stderr}");
        if words[0] == "admin" {
            assert!(
                stderr.contains("unknown command `admin`"),
                "{words:?}: {stderr}"
            );
        }
    }
    Ok(())
}
