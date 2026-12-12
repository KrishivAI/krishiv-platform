// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `console` feature compiles the console's built files into the binary: this script writes
//! `$OUT_DIR/console_files.rs`, a table of `(path, include_bytes!(..))` over the build directory
//! (`KRISHIV_CONSOLE_BUILD`, default `ui/apps/console/build`). Without the feature, or with the feature and no
//! build directory, the table is empty and `serve` answers with a one-line page naming the build command; the
//! release workflow sets `KRISHIV_CONSOLE_REQUIRE=1`, which turns a missing build into an error.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=KRISHIV_CONSOLE_BUILD");
    println!("cargo:rerun-if-env-changed=KRISHIV_CONSOLE_REQUIRE");
    let out = PathBuf::from(env::var("OUT_DIR").map_err(|e| format!("OUT_DIR: {e}"))?);
    let mut files = Vec::new();
    if env::var_os("CARGO_FEATURE_CONSOLE").is_some() {
        let manifest = PathBuf::from(
            env::var("CARGO_MANIFEST_DIR").map_err(|e| format!("CARGO_MANIFEST_DIR: {e}"))?,
        );
        let dir = env::var_os("KRISHIV_CONSOLE_BUILD").map_or_else(
            || manifest.join("../../ui/apps/console/build"),
            PathBuf::from,
        );
        // Watching a directory that does not exist reruns the script on every build: watch its parent then. For the
        // default path that is `ui/apps/console`, so cargo checks the mtimes under it (`node_modules` included) and a
        // source edit there reruns this script; harmless, and a later `build` is picked up without `cargo clean`. A
        // `KRISHIV_CONSOLE_BUILD` whose parent does not exist either reruns the script on every build.
        let watched = if dir.exists() {
            dir.as_path()
        } else {
            dir.parent().unwrap_or(&dir)
        };
        println!("cargo:rerun-if-changed={}", watched.display());
        let require = env::var_os("KRISHIV_CONSOLE_REQUIRE").is_some_and(|v| v == "1");
        if require {
            whole_build(&dir)?;
        }
        if dir.join("fallback.html").is_file() {
            let root = dir
                .canonicalize()
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            walk(&root, &root, &mut files).map_err(|e| format!("{}: {e}", root.display()))?;
            files.sort();
        } else {
            println!(
                "cargo:warning=the console feature found no build in {}: the binary serves a one-line page",
                dir.display()
            );
        }
    }
    let mut table = String::from("&[\n");
    for (relative, absolute) in &files {
        let _ = writeln!(table, "    ({relative:?}, include_bytes!({absolute:?})),");
    }
    table.push(']');
    fs::write(out.join("console_files.rs"), table).map_err(|e| format!("console_files.rs: {e}"))
}

/// With `KRISHIV_CONSOLE_REQUIRE=1`: the build has its fallback page and a hash list `Console::compiled` accepts
/// (the same shape check, so a release binary never refuses to start on its own build).
fn whole_build(dir: &Path) -> Result<(), String> {
    let missing = |what: &str| {
        format!(
            "KRISHIV_CONSOLE_REQUIRE=1 and {} has no {what}: run `pnpm --dir ui/apps/console build`",
            dir.display()
        )
    };
    if !dir.join("fallback.html").is_file() {
        return Err(missing("fallback.html"));
    }
    let hashes = fs::read_to_string(dir.join("csp-script-hashes.json"))
        .map_err(|_| missing("csp-script-hashes.json"))?;
    // `{"script-src": ["'sha256-<base64>'", ...]}`, at least one hash; `script-src` is the object's first key, the
    // one key `csp-hash.js` writes.
    let list = hashes
        .trim_start()
        .strip_prefix('{')
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix("\"script-src\""))
        .and_then(|rest| rest.split_once('['))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list);
    let well_formed = list.is_some_and(|list| {
        let items: Vec<&str> = list.split(',').map(str::trim).collect();
        !items.is_empty()
            && items.iter().all(|item| {
                item.strip_prefix("\"'sha256-")
                    .and_then(|rest| rest.strip_suffix("'\""))
                    .is_some_and(|b64| {
                        !b64.is_empty()
                            && b64.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')
                            })
                    })
            })
    });
    if well_formed {
        Ok(())
    } else {
        Err(missing("well-formed csp-script-hashes.json"))
    }
}

/// Every file under `dir`, as (path relative to `root` with `/` separators, absolute path). A symbolic link is
/// refused: the compiled table would carry whatever it points at, which directory mode refuses outside the root.
/// A file whose name `Console::compiled` would refuse is refused here, so the binary never refuses to start on
/// its own build.
fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_symlink() {
            return Err(io::Error::other(format!(
                "{} is a symbolic link; the console build holds files only",
                path.display()
            )));
        }
        if path.is_dir() {
            walk(root, &path, files)?;
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if !servable(&relative) {
                return Err(io::Error::other(format!(
                    "{} has a name the server cannot serve (only A-Z a-z 0-9 / . _ @ ~ + -)",
                    path.display()
                )));
            }
            files.push((relative, path.to_string_lossy().into_owned()));
        }
    }
    Ok(())
}

/// The bytes `is_file_path` in `krishiv-platform-api/src/console.rs` accepts in a served path; keep the two sets
/// the same (`Console::compiled` checks every compiled path with it again at start).
fn servable(relative: &str) -> bool {
    !relative.is_empty()
        && relative.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b'@' | b'~' | b'+')
        })
        && relative
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}
