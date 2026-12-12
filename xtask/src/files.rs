// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tracked files (`git ls-files`) and the 2,000-line cap of `cargo xtask file-size`.

use std::path::Path;
use std::process::Command;

/// No source file under `crates/*/src` or `xtask/src` grows past this many lines.
pub(crate) const MAX_LINES: usize = 2_000;

/// Files tracked by git (and new files not yet ignored), relative to `root`. The list is
/// NUL-separated (`-z`), so a name with a quote or a non-ASCII byte comes back as itself
/// rather than git's quoted form, and no file escapes the checks that read this list.
pub(crate) fn tracked(root: &Path) -> Result<Vec<String>, Vec<String>> {
    let out = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| vec![format!("git ls-files: {e}")])?;
    if !out.status.success() {
        return Err(vec![format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )]);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty() && root.join(p).is_file())
        .map(str::to_owned)
        .collect())
}

/// `cargo xtask file-size`: the baseline starts empty, so every file is under the cap.
pub(crate) fn file_size(root: &Path) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for path in tracked(root)? {
        if !is_capped(&path) {
            continue;
        }
        let text = std::fs::read_to_string(root.join(&path)).unwrap_or_default();
        let lines = text.lines().count();
        if lines > MAX_LINES {
            errors.push(format!(
                "{path}: {lines} lines, over the {MAX_LINES}-line cap; split it"
            ));
        }
    }
    if errors.is_empty() {
        println!("file-size: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

fn is_capped(path: &str) -> bool {
    let rs = Path::new(path).extension().is_some_and(|e| e == "rs");
    rs && (path.starts_with("xtask/src/")
        || (path.starts_with("crates/") && path.contains("/src/")))
}

/// This checkout's root for a test, from the test process's `CARGO_MANIFEST_DIR` (cargo and nextest set it at run
/// time). Never `env!("CARGO_MANIFEST_DIR")`: in a shared target folder the test binary can be another checkout's
/// build of the same sources, and its baked path is that other checkout.
#[cfg(test)]
pub(crate) fn test_root() -> std::path::PathBuf {
    let manifest = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .unwrap_or_else(|| unreachable!("cargo sets CARGO_MANIFEST_DIR for tests")),
    );
    manifest
        .parent()
        .map_or_else(|| manifest.clone(), std::path::Path::to_path_buf)
}

/// A fresh, empty folder for one test, under the repository's own `target/` rather than the shared temporary
/// folder, where a predictable name could be taken first by another user (semgrep `temp-dir`).
#[cfg(test)]
pub(crate) fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let dir = test_root()
        .join("target/xtask-tests")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| unreachable!("scratch dir {}: {e}", dir.display()));
    dir
}

#[cfg(test)]
mod tests {
    use super::{is_capped, tracked};

    #[test]
    fn caps_only_rust_sources() {
        assert!(is_capped("crates/platformd/src/main.rs"));
        assert!(is_capped("xtask/src/files.rs"));
        assert!(!is_capped("crates/platformd/tests/it.rs"));
        assert!(!is_capped("crates/platformd/src/schema.sql"));
    }

    #[test]
    fn tracked_lists_unusual_names_as_they_are() {
        let dir = super::scratch_dir("files");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap_or_else(|e| unreachable!("git: {e}"))
        };
        assert!(git(&["init", "-q"]).status.success());
        for name in ["plain.rs", "a \"quoted\" name.rs", "\u{e9}t\u{e9}.rs"] {
            std::fs::write(dir.join(name), "x\n").unwrap_or_else(|e| unreachable!("{e}"));
        }
        let mut found = tracked(&dir).unwrap_or_else(|e| unreachable!("{e:?}"));
        found.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            found,
            ["a \"quoted\" name.rs", "plain.rs", "\u{e9}t\u{e9}.rs"]
        );
    }
}
