// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask <command>`: repository checks for krishiv-platform (W0.7).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod doctor;
mod files;
mod generated;
mod idempotency;
mod install_bundle;
mod layering;
mod licensing;
mod lints;
mod logging;
mod metrics_reference;
mod openapi_compat;
mod outbound_calls;
mod policy;
mod policy_cmd;
mod release;
mod release_cmd;
mod release_digests;
mod release_uat;
mod release_workflow;
mod review_carry;
#[cfg(test)]
mod scan_exceptions_tests;
mod sdks;
mod security_review;
mod source_hash;
mod test_scope;

const USAGE: &str = "usage: cargo xtask <layering | workspace-lints | file-size | licence-headers | closed-guard | \
                     log-calls | outbound-calls | metrics-reference [--check] | sdks [--check] | \
                     idempotency [--check] | precheck | doctor | generated | compat [--check] | \
                     release-check [VERSION] | \
                     changelog-fold --version V --date YYYY-MM-DD --out FILE | workflow-lint | deny-ignores | \
                     pr-size --base REF | changes --base REF | changelog --base REF | \
                     frozen-migrations --base REF | migrations --base REF | \
                     cla --pr FILE --commits FILE --signed FILE --allow FILE | \
                     security-review --paths FILE --changed FILE --head SHA --evidence FILE [--repo DIR --base REV] | \
                     install-bundle --release FILE --out DIR | \
                     openapi-compat [--released DIR] [--today YYYY-MM-DD]>";

fn main() -> ExitCode {
    // The command line names a subcommand and its files; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args.args
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default();
    let root = repo_root();
    if let Some(code) = own_build(&root, &args) {
        return code;
    }
    let result = match cmd.as_str() {
        "doctor" => doctor::command(&root, rest),
        "generated" => generated::generated(&root, rest),
        "compat" => release_cmd::compat(&root, rest),
        "release-check" => release_cmd::release_check(&root, rest),
        "changelog-fold" => release_cmd::changelog_fold(&root, rest),
        "workflow-lint" => policy_cmd::workflow_lint(&root),
        "pr-size" => policy_cmd::pr_size(&root, rest),
        "changes" => metadata(&root).and_then(|md| policy_cmd::changes(&root, rest, &md)),
        "changelog" => policy_cmd::changelog(&root, rest),
        "frozen-migrations" => policy_cmd::frozen_migrations(&root, rest),
        "migrations" => policy_cmd::migrations(&root, rest),
        "cla" => policy_cmd::cla(rest),
        "security-review" => policy_cmd::security_review(rest),
        "deny-ignores" => policy_cmd::deny_ignores(&root),
        "install-bundle" => install_bundle::command(&root, rest),
        "layering" => metadata(&root).and_then(|md| run_layering(&root, &md)),
        "workspace-lints" => metadata(&root).and_then(|md| lints::check(&root, &md)),
        "file-size" => files::file_size(&root),
        "licence-headers" => licensing::Licensing::load(&root).and_then(|l| l.check_headers(&root)),
        "closed-guard" => licensing::Licensing::load(&root).and_then(|l| l.closed_guard(&root)),
        "log-calls" => logging::log_calls(&root),
        "outbound-calls" => outbound_calls::outbound_calls(&root),
        "metrics-reference" => metrics_reference::command(&root, rest),
        "sdks" => sdks::command(&root, rest),
        "idempotency" => idempotency::command(&root, rest),
        "precheck" => metadata(&root)
            .and_then(|md| run_layering(&root, &md).and_then(|()| lints::check(&root, &md)))
            .and_then(|()| policy_cmd::deny_ignores(&root))
            .and_then(|()| files::file_size(&root))
            .and_then(|()| logging::log_calls(&root))
            .and_then(|()| outbound_calls::outbound_calls(&root))
            .and_then(|()| licensing::Licensing::load(&root))
            .and_then(|l| l.check_headers(&root).and_then(|()| l.closed_guard(&root)))
            .and_then(|()| generated::generated(&root, &[])),
        "openapi-compat" => run_openapi_compat(&root, rest.to_vec()),
        _ => Err(vec![USAGE.to_owned()]),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(errors) => {
            for e in &errors {
                eprintln!("error: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

/// The workspace root: the nearest ancestor of the current directory that holds `xtask/Cargo.toml`, else the parent of
/// the manifest directory this binary was built from. The run-time answer comes first because checkouts can share one
/// `CARGO_TARGET_DIR` (CI runners did until each got its own; locally they still may): when cargo finds xtask fresh it
/// runs the binary already in `target/debug`, which another checkout may have built, and a compile-time root then sends
/// every `git diff` to that other checkout (`no merge base` on `pr-policy` and `changes`, 12-09).
fn repo_root() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let built = here
        .parent()
        .map_or_else(|| here.to_path_buf(), Path::to_path_buf);
    std::env::current_dir()
        .ok()
        .and_then(|dir| root_above(&dir))
        .unwrap_or(built)
}

/// Set on the one re-run [`own_build`] makes, so a second mismatch refuses instead of looping.
const REBUILT: &str = "KRISHIV_XTASK_REBUILT";

/// What to do when this binary's sources are not `root`'s (see [`own_build`]).
#[derive(Debug, PartialEq, Eq)]
enum Build {
    /// The binary was built from `root`'s `xtask/`: run.
    Own,
    /// Built from other sources: mark `root`'s xtask stale and run it again through cargo, once.
    Rebuild,
    /// Still other sources after the re-run (another checkout rebuilt the shared binary in between), or `root`'s
    /// sources cannot be read: refuse.
    Refuse(String),
}

/// Compares the sources baked into this binary with `root`'s `xtask/`.
fn build_state(root: &Path, built: &str, rebuilt: bool) -> Build {
    match source_hash::source_hash(&root.join("xtask")) {
        Ok(h) if format!("{h:016x}") == built => Build::Own,
        Ok(_) if !rebuilt => Build::Rebuild,
        Ok(_) => Build::Refuse(format!(
            "this xtask binary was built from other sources than {}/xtask even after one rebuild: another checkout \
             sharing this CARGO_TARGET_DIR rebuilt it in between (or a file under xtask/src changed during the run); \
             run the command again (CONTRIBUTING.md, \"xtask in a shared target folder\")",
            root.display()
        )),
        Err(e) => Build::Refuse(format!("{}/xtask: {e}", root.display())),
    }
}
///  Checkouts can share one `CARGO_TARGET_DIR` (CI runners did until each got its own), and cargo judges a workspace
/// crate fresh by modification times, so the binary cargo starts can be another checkout's build of xtask: a PR would
/// be judged by another branch's rules. `None` when this binary is `root`'s own; otherwise the exit code of the one
/// re-run
/// (after touching `xtask/src/main.rs`, so cargo rebuilds from this checkout) or of the refusal.
fn own_build(root: &Path, args: &[String]) -> Option<ExitCode> {
    let rebuilt = std::env::var_os(REBUILT).is_some();
    match build_state(root, env!("XTASK_SOURCE_HASH"), rebuilt) {
        Build::Own => None,
        Build::Rebuild => {
            eprintln!(
                "xtask: built from another checkout's sources; rebuilding from {}",
                root.display()
            );
            let main = root.join("xtask/src/main.rs");
            if let Err(e) = std::fs::File::options()
                .append(true)
                .open(&main)
                .and_then(|f| f.set_modified(std::time::SystemTime::now()))
            {
                eprintln!("error: {}: {e}", main.display());
                return Some(ExitCode::FAILURE);
            }
            let status =
                Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
                    .args(["run", "--quiet", "--package", "xtask", "--"])
                    .args(args)
                    .current_dir(root)
                    .env(REBUILT, "1")
                    .status();
            Some(match status {
                Ok(s) if s.success() => ExitCode::SUCCESS,
                Ok(_) => ExitCode::FAILURE,
                Err(e) => {
                    eprintln!("error: cargo run: {e}");
                    ExitCode::FAILURE
                }
            })
        }
        Build::Refuse(why) => {
            eprintln!("error: {why}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// The nearest of `start` and its ancestors that holds both `Cargo.toml` and `xtask/Cargo.toml`.
fn root_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("xtask/Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

/// `cargo metadata` JSON of the workspace, with the resolve graph (the walls need it).
fn metadata(root: &Path) -> Result<String, Vec<String>> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--locked",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| vec![format!("cargo metadata: {e}")])?;
    if !out.status.success() {
        return Err(vec![format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )]);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_layering(root: &Path, metadata: &str) -> Result<(), Vec<String>> {
    let text = std::fs::read_to_string(root.join("xtask/layers.toml"))
        .map_err(|e| vec![format!("xtask/layers.toml: {e}")])?;
    let map = layering::parse_map(&text).map_err(|e| vec![e])?;
    let islands = licensing::Licensing::load(root)?.island_paths();
    let errors = layering::check(metadata, &map, &islands).map_err(|e| vec![e])?;
    if errors.is_empty() {
        println!("layering: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

/// `openapi-compat`: `openapi.json` against the released documents in `--released` (default
/// `target/released-openapi`, which CI fills from the release assets), with `openapi-exceptions.toml`.
fn run_openapi_compat(root: &Path, args: Vec<String>) -> Result<(), Vec<String>> {
    let mut released = root.join("target/released-openapi");
    let mut today = openapi_compat::today();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--released", Some(dir)) => released = PathBuf::from(dir),
            ("--today", Some(date)) => today = date,
            _ => return Err(vec![USAGE.to_owned()]),
        }
    }
    let history = openapi_compat::load_released(&released)?;
    let text = std::fs::read_to_string(root.join("openapi.json"))
        .map_err(|e| vec![format!("openapi.json: {e}")])?;
    let current: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| vec![format!("openapi.json: {e}")])?;
    let exceptions = openapi_compat::Exceptions::load(&root.join("openapi-exceptions.toml"))?;
    let findings = openapi_compat::check(&history, &current, &today, &exceptions);
    if findings.is_empty() {
        match history.last() {
            Some(r) => println!(
                "openapi-compat: ok against {}.{}.{}",
                r.version.0, r.version.1, r.version.2
            ),
            None => println!("openapi-compat: ok (no released document yet)"),
        }
        Ok(())
    } else {
        Err(findings)
    }
}

#[cfg(test)]
mod tests {
    use super::{Build, build_state, root_above, source_hash};

    /// A scratch checkout with an `xtask/` of its own: `Cargo.toml`, `build.rs` and one source file.
    fn checkout(tag: &str, main_rs: &str) -> std::path::PathBuf {
        let top = crate::files::scratch_dir(tag);
        std::fs::create_dir_all(top.join("xtask/src")).unwrap_or_else(|e| unreachable!("{e}"));
        for (path, text) in [
            ("xtask/Cargo.toml", "[package]\n"),
            ("xtask/build.rs", "fn main() {}\n"),
            ("xtask/src/main.rs", main_rs),
        ] {
            std::fs::write(top.join(path), text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        top
    }

    #[test]
    fn a_binary_from_another_checkout_rebuilds_once_then_refuses() {
        let a = checkout("build-a", "fn main() { /* rule A */ }\n");
        let b = checkout("build-b", "fn main() { /* rule B */ }\n");
        let hash = |root: &std::path::Path| {
            format!(
                "{:016x}",
                source_hash::source_hash(&root.join("xtask"))
                    .unwrap_or_else(|e| unreachable!("{e}"))
            )
        };
        let built_from_a = hash(&a);
        assert_ne!(
            built_from_a,
            hash(&b),
            "different sources give different hashes"
        );
        assert_eq!(build_state(&a, &built_from_a, false), Build::Own);
        // B runs A's binary (a shared target folder): rebuild from B once; a second mismatch refuses.
        assert_eq!(build_state(&b, &built_from_a, false), Build::Rebuild);
        assert!(matches!(
            build_state(&b, &built_from_a, true),
            Build::Refuse(_)
        ));
        // Same sources in another folder are the same build: the path is not part of the hash.
        let a2 = checkout("build-a2", "fn main() { /* rule A */ }\n");
        assert_eq!(build_state(&a2, &built_from_a, false), Build::Own);
        // An editor's swap file under src/ is not a source: still the same build.
        std::fs::write(a2.join("xtask/src/.main.rs.swp"), "swap")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(build_state(&a2, &built_from_a, false), Build::Own);
        // A checkout whose xtask cannot be read refuses.
        let empty = crate::files::scratch_dir("build-empty");
        assert!(matches!(
            build_state(&empty, &built_from_a, false),
            Build::Refuse(_)
        ));
    }

    #[test]
    fn this_binary_is_built_from_this_checkout() {
        let root = crate::files::test_root();
        assert_eq!(
            build_state(&root, env!("XTASK_SOURCE_HASH"), false),
            Build::Own
        );
    }

    #[test]
    fn the_root_is_found_from_the_current_checkout() {
        let top = crate::files::scratch_dir("root-above");
        let nested = top.join("crates/some/src");
        std::fs::create_dir_all(&nested).unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::create_dir_all(top.join("xtask")).unwrap_or_else(|e| unreachable!("{e}"));
        // The scratch folder sits under this checkout's `target/`: until it holds its own markers the answer is
        // this checkout, then the nearer one wins.
        let outer = crate::files::test_root();
        assert_eq!(
            root_above(&nested).as_deref(),
            Some(outer.as_path()),
            "the enclosing checkout"
        );
        std::fs::write(top.join("Cargo.toml"), "[workspace]\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            root_above(&nested).as_deref(),
            Some(outer.as_path()),
            "a Cargo.toml without xtask is not a root"
        );
        std::fs::write(top.join("xtask/Cargo.toml"), "[package]\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(root_above(&nested).as_deref(), Some(top.as_path()));
        assert_eq!(root_above(&top).as_deref(), Some(top.as_path()));
    }
}
