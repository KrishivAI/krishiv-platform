// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `cargo xtask metrics-reference [--check]`: the metrics reference
//! (`docs/reference/platform-metrics.md`), written from the registry of `krishiv-platform-telemetry`.

use std::path::Path;

use krishiv_platform_telemetry::metrics::reference;

const FILE: &str = "docs/reference/platform-metrics.md";

/// Writes the reference, or with `--check` fails when the committed file differs.
pub(crate) fn command(root: &Path, args: &[String]) -> Result<(), Vec<String>> {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => {
            return Err(vec![format!(
                "metrics-reference: unknown arguments {args:?} (usage: cargo xtask metrics-reference [--check])"
            )]);
        }
    };
    let path = root.join(FILE);
    let text = reference();
    let failed = |e: std::io::Error| vec![format!("{FILE}: {e}")];
    if check {
        if std::fs::read_to_string(&path).map_err(failed)? != text {
            return Err(vec![format!(
                "{FILE} is not what the registry writes; run `cargo xtask metrics-reference` and commit it"
            )]);
        }
    } else {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(failed)?;
        }
        std::fs::write(&path, text).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory this test made itself (`create_dir` fails on one that exists, so a leftover of an earlier run
    /// is never reused), removed when dropped.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> std::io::Result<Self> {
            use std::os::unix::fs::DirBuilderExt as _;
            // A test-only scratch directory, created exclusively (0700, failing on an existing name); no security
            // decision reads it.
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let base = std::env::temp_dir();
            let pid = std::process::id();
            for attempt in 0_u32.. {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos());
                let path = base.join(format!("krishiv-metrics-{pid}-{nanos}-{attempt}"));
                match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Ok(Self(path)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {}
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::other("no free scratch directory"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writes_the_page_and_the_check_fails_on_any_other_text()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::new()?;
        let root = scratch.0.clone();
        let check = [String::from("--check")];
        let missing = command(&root, &check);
        let written = command(&root, &[]);
        let current = command(&root, &check);
        let text = std::fs::read_to_string(root.join(FILE));
        std::fs::write(root.join(FILE), "stale\n")?;
        let stale = command(&root, &check);
        let unknown = command(&root, &[String::from("--bless")]);
        drop(scratch);
        assert!(missing.is_err());
        assert_eq!(written, Ok(()));
        assert_eq!(current, Ok(()));
        assert_eq!(text?, reference());
        assert!(stale.is_err_and(|e| e[0].contains("not what the registry writes")));
        assert!(unknown.is_err_and(|e| e[0].contains("unknown arguments")));
        Ok(())
    }
}
