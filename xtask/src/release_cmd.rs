// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The I/O half of the release commands: `compat`, `release-check` and `changelog-fold`, around the pure rules
//! of `release.rs`. None of them publishes, tags or writes outside the paths it is given.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{release, release_uat, release_workflow};

type Outcome = Result<(), Vec<String>>;

/// The generated compatibility file, at the root (listed in `generated.toml`).
const COMPAT_PATH: &str = "compat.json";

/// Files a release depends on; a missing one is a failed check.
const REQUIRED_FILES: &[&str] = &[
    "RELEASING.md",
    "CHANGELOG.md",
    "changelog.d/README.md",
    "generated.toml",
    "release/support.toml",
    release_uat::UAT_PATH,
    COMPAT_PATH,
    ".github/workflows/release-bundle.yml",
    BUNDLE_SCRIPT,
];

/// The script the release workflow runs to assemble the bundle.
const BUNDLE_SCRIPT: &str = ".github/scripts/release-bundle.sh";

fn read(root: &Path, rel: &str) -> Result<String, String> {
    std::fs::read_to_string(root.join(rel)).map_err(|e| format!("{rel}: {e}"))
}

/// The workflow files under `.github/workflows`, sorted by name.
fn workflow_texts(root: &Path) -> Result<Vec<(String, String)>, String> {
    let dir = root.join(".github/workflows");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|p| {
            let name = p.strip_prefix(root).unwrap_or(p).display().to_string();
            std::fs::read_to_string(p)
                .map(|t| (name, t))
                .map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect()
}

/// The workspace version: `[workspace.package] version` of the root manifest.
fn workspace_version(root: &Path) -> Result<String, String> {
    let doc: toml::Table =
        toml::from_str(&read(root, "Cargo.toml")?).map_err(|e| format!("Cargo.toml: {e}"))?;
    doc.get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Cargo.toml: no [workspace.package] version".to_owned())
}

/// `compat.json` as the code says it should read.
fn expected_compat(root: &Path) -> Result<String, String> {
    let version = workspace_version(root)?;
    let support = release::parse_support(&read(root, "release/support.toml")?)?;
    let workflows = workflow_texts(root)?;
    let refs: Vec<(&str, &str)> = workflows
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let engine = if root.join("engine-version.toml").exists() {
        Some(release::engine_version(&read(
            root,
            "engine-version.toml",
        )?)?)
    } else {
        None
    };
    release::render_compat(&release::compat(&version, &support, &refs, engine)?)
}

/// `compat [--check]`: writes `compat.json` from the code, or with `--check` fails when it differs.
pub(crate) fn compat(root: &Path, args: &[String]) -> Outcome {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => {
            return Err(vec![format!(
                "compat: unknown arguments {args:?} (usage: cargo xtask compat [--check])"
            )]);
        }
    };
    let want = expected_compat(root).map_err(|e| vec![e])?;
    if check {
        let have = read(root, COMPAT_PATH).map_err(|e| vec![e])?;
        if have == want {
            println!("compat: ok");
            Ok(())
        } else {
            Err(vec![
                "compat.json differs from what the code generates: run `cargo xtask compat` and commit it".to_owned(),
            ])
        }
    } else {
        std::fs::write(root.join(COMPAT_PATH), want)
            .map_err(|e| vec![format!("{COMPAT_PATH}: {e}")])?;
        println!("compat: wrote {COMPAT_PATH}");
        Ok(())
    }
}

/// The fragments of `changelog.d/` (every `*.md` but the README), sorted by file name, parsed.
fn fragments(root: &Path) -> Result<Vec<(String, Vec<release::Entry>)>, Vec<String>> {
    let dir = root.join("changelog.d");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| vec![format!("changelog.d: {e}")])?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".md") && n != "README.md")
        .collect();
    names.sort();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for name in names {
        match read(&dir, &name).and_then(|t| release::parse_fragment(&name, &t)) {
            Ok(entries) => out.push((name, entries)),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// `git <args>` in `root`; `Ok(None)` when git ran and failed (a missing ref), `Err` when it did not run.
fn git(root: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// Whether `git rev-parse -q --verify <spec>` in `root` resolves. Only its quiet "no such object" answer (exit 1,
/// nothing on stderr) is `false`; any other failure, such as a repository git cannot read, is an error, never a
/// free tag (CodeRabbit 4e03512).
fn verifies(root: &Path, spec: &str) -> Result<bool, String> {
    let out = Command::new("git")
        .args(["rev-parse", "-q", "--verify", spec])
        .current_dir(root)
        .output()
        .map_err(|e| format!("git rev-parse {spec}: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) if out.stderr.is_empty() => Ok(false),
        _ => Err(format!(
            "git rev-parse {spec} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Whether `refs/tags/<tag>` exists, whatever object it names (a tag on a tree still takes the name).
fn tag_exists(root: &Path, tag: &str) -> Result<bool, String> {
    verifies(root, &format!("refs/tags/{tag}"))
}

/// Whether `refs/tags/<tag>` names a commit (the predecessor the migrations are compared with must).
fn tag_commit_exists(root: &Path, tag: &str) -> Result<bool, String> {
    if !tag_exists(root, tag)? {
        return Ok(false);
    }
    // Peeled to `^{commit}`, a tag on a tree is a loud git error, so read the peeled object's type instead.
    let kind = git(root, &["cat-file", "-t", &format!("refs/tags/{tag}^{{}}")])?
        .ok_or_else(|| format!("git cat-file -t refs/tags/{tag}^{{}} failed"))?;
    Ok(kind.trim() == "commit")
}

/// The versions of the local `v*` tags that name a commit: only those are releases, as for `previous_minor`
/// itself, so a `v*` tag on a tree neither is the predecessor nor hides one (CodeRabbit 4e03512).
fn released_versions(root: &Path) -> Result<Vec<String>, String> {
    let tags =
        git(root, &["tag", "--list", "v*"])?.ok_or_else(|| "git tag --list failed".to_owned())?;
    let mut out = Vec::new();
    for t in tags.lines() {
        if let Some(v) = t.strip_prefix('v')
            && tag_commit_exists(root, t)?
        {
            out.push(v.to_owned());
        }
    }
    Ok(out)
}

/// The gates rule on HEAD: reads its check runs with `gh` (in the workflow, `GH_TOKEN` is the read-only job
/// token with `checks: read`).
fn gates(root: &Path) -> Result<String, String> {
    let sha =
        git(root, &["rev-parse", "HEAD"])?.ok_or_else(|| "git rev-parse HEAD failed".to_owned())?;
    release::gates_rule(&mut |path| gh_api(root, path), sha.trim())
}

/// `gh api PATH`'s output.
fn gh_api(root: &Path, path: &str) -> Result<String, String> {
    let out = Command::new("gh")
        .args(["api", path])
        .current_dir(root)
        .output()
        .map_err(|e| format!("gh api (needed to read the commit's checks): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "gh api {path}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// One line of the `release-check` report.
fn report(errors: &mut Vec<String>, name: &str, result: Result<String, String>) {
    match result {
        Ok(detail) => println!("ok    {name}: {detail}"),
        Err(e) => {
            println!("FAIL  {name}: {e}");
            errors.push(format!("{name}: {e}"));
        }
    }
}

/// `release-check [VERSION]`: the read-only preflight of a release (`RELEASING.md`). Every line is `ok` or
/// `FAIL`; any `FAIL` exits non-zero. It writes nothing.
pub(crate) fn release_check(root: &Path, args: &[String]) -> Outcome {
    let mut errors = Vec::new();
    let workspace = workspace_version(root).map_err(|e| vec![e])?;
    let version = args.first().cloned().unwrap_or_else(|| workspace.clone());

    report(
        &mut errors,
        "version",
        if !release::is_version(&version) {
            Err(format!("`{version}` is not X.Y.Z[-pre]"))
        } else if version != workspace {
            Err(format!(
                "asked for {version}, the workspace version is {workspace} (Cargo.toml)"
            ))
        } else {
            Ok(version.clone())
        },
    );

    let missing: Vec<&str> = REQUIRED_FILES
        .iter()
        .copied()
        .filter(|f| !root.join(f).is_file())
        .collect();
    report(
        &mut errors,
        "files",
        if missing.is_empty() {
            Ok(format!("{} present", REQUIRED_FILES.len()))
        } else {
            Err(format!("missing {}", missing.join(", ")))
        },
    );

    report(&mut errors, "inherit", inherits(root));

    report(
        &mut errors,
        "compat",
        expected_compat(root).and_then(|want| {
            let have = read(root, COMPAT_PATH)?;
            if have == want {
                Ok("compat.json matches the code".to_owned())
            } else {
                Err(
                    "compat.json differs from what the code generates (`cargo xtask compat`)"
                        .to_owned(),
                )
            }
        }),
    );

    let support = read(root, "release/support.toml").and_then(|t| release::parse_support(&t));
    let previous = support.as_ref().ok().and_then(|s| s.previous_minor.clone());
    report(
        &mut errors,
        "previous-minor",
        support.clone().and_then(|_| {
            release::previous_minor_rule(&version, previous.as_deref())?;
            match &previous {
                None => Ok("none: the first release".to_owned()),
                Some(p) if tag_commit_exists(root, &format!("v{p}"))? => {
                    let released = released_versions(root)?;
                    let released: Vec<&str> = released.iter().map(String::as_str).collect();
                    release::previous_minor_newest(&version, p, &released)?;
                    Ok(format!("upgrades from {p} (tag v{p})"))
                }
                Some(p) => Err(format!("previous_minor {p} has no tag v{p} on a commit")),
            }
        }),
    );

    report(
        &mut errors,
        "changelog",
        changelog_rule(root, &version, previous.as_deref()),
    );

    report(
        &mut errors,
        "workflow",
        read(root, ".github/workflows/release-bundle.yml").and_then(|workflow| {
            let script = read(root, BUNDLE_SCRIPT)?;
            let mut e = release_workflow::release_workflow_inert(&workflow);
            e.extend(release_workflow::bundle_script_inert(&script));
            if e.is_empty() {
                Ok("release-bundle.yml and the bundle script are inert (manual, release runner, read-only, publish nothing)".to_owned())
            } else {
                Err(e.join("; "))
            }
        }),
    );

    report(
        &mut errors,
        "uat",
        read(root, release_uat::JOURNEYS_PATH)
            .and_then(|page| release_uat::required_journeys(&page))
            .and_then(|names| release_uat::parse_uat(&read(root, release_uat::UAT_PATH)?, &names))
            .and_then(|uat| release_uat::uat_rule(&version, &uat)),
    );

    report(&mut errors, "gates", gates(root));

    let tag = format!("v{version}");
    report(
        &mut errors,
        "tag",
        tag_exists(root, &tag).and_then(|taken| {
            if taken {
                Err(format!("{tag} already exists"))
            } else {
                Ok(format!("{tag} is free"))
            }
        }),
    );

    if errors.is_empty() {
        println!("release-check {version}: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

/// Every workspace member takes its version from the workspace.
fn inherits(root: &Path) -> Result<String, String> {
    let mut manifests = vec![PathBuf::from("xtask/Cargo.toml")];
    let crates = root.join("crates");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&crates)
        .map_err(|e| format!("crates: {e}"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    dirs.sort();
    for d in dirs {
        manifests.push(d.strip_prefix(root).unwrap_or(&d).join("Cargo.toml"));
    }
    let mut bad = Vec::new();
    for m in &manifests {
        let rel = m.display().to_string();
        let doc: toml::Table =
            toml::from_str(&read(root, &rel)?).map_err(|e| format!("{rel}: {e}"))?;
        let inherited = doc
            .get("package")
            .and_then(|p| p.get("version"))
            .and_then(|v| v.get("workspace"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        if !inherited {
            bad.push(rel);
        }
    }
    if bad.is_empty() {
        Ok(format!(
            "{} manifests use version.workspace",
            manifests.len()
        ))
    } else {
        Err(format!("not version.workspace = true: {}", bad.join(", ")))
    }
}

/// The changelog rule: `CHANGELOG.md` has the release's section, or there are fragments to fold into one, and
/// every fragment parses. A release whose migrations changed since `previous_minor` needs upgrade notes.
fn changelog_rule(root: &Path, version: &str, previous: Option<&str>) -> Result<String, String> {
    let changelog = read(root, "CHANGELOG.md")?;
    let frags = fragments(root).map_err(|e| e.join("; "))?;
    let has_section = release::has_section(&changelog, version);
    if !has_section && frags.is_empty() {
        return Err(format!(
            "CHANGELOG.md has no [{version}] section and changelog.d/ has no fragment"
        ));
    }
    if has_section && !frags.is_empty() {
        return Err(format!(
            "CHANGELOG.md already has a [{version}] section and changelog.d/ has {} fragments: fold them into it \
             by hand or remove the section, so `changelog-fold` has one source",
            frags.len()
        ));
    }
    let entries: usize = frags.iter().map(|(_, e)| e.len()).sum();
    let mut detail = if has_section {
        format!("CHANGELOG.md has [{version}]")
    } else {
        format!("{} fragments, {entries} entries to fold", frags.len())
    };
    if let Some(p) = previous {
        let changed = git(
            root,
            &[
                "diff",
                "--name-only",
                &format!("v{p}"),
                "HEAD",
                "--",
                "crates/*/migrations/*",
            ],
        )?
        .ok_or_else(|| format!("git diff v{p} HEAD failed"))?;
        if !changed.trim().is_empty() {
            let notes = frags
                .iter()
                .any(|(_, es)| es.iter().any(|e| e.kind == "Upgrade"))
                || release::section(&changelog, version).is_some_and(release::has_upgrade_notes);
            if !notes {
                return Err(format!(
                    "migrations changed since v{p}, so the release needs upgrade notes (a `- Upgrade: ` entry)"
                ));
            }
            detail.push_str("; upgrade notes present");
        }
    }
    Ok(detail)
}

/// Parses `args` as `NAME VALUE` pairs, each of `names` exactly once, before anything is written. An unknown or
/// repeated name, a missing value and a value that looks like an option (`--out --out`) are refusals; a path such as
/// `./--out` is a value (CodeRabbit 4e03512). The values in the order of `names`.
fn flags<'a>(args: &'a [String], names: &[&str]) -> Result<Vec<&'a str>, Vec<String>> {
    let mut values: Vec<Option<&str>> = vec![None; names.len()];
    let mut it = args.iter();
    while let Some(name) = it.next() {
        let Some(i) = names.iter().position(|n| n == name) else {
            return Err(vec![format!("unknown argument `{name}`")]);
        };
        if values[i].is_some() {
            return Err(vec![format!("{name} is given twice")]);
        }
        match it.next() {
            Some(v) if !v.starts_with("--") => values[i] = Some(v),
            _ => return Err(vec![format!("{name} <value> is required")]),
        }
    }
    names
        .iter()
        .zip(values)
        .map(|(n, v)| v.ok_or_else(|| vec![format!("{n} <value> is required")]))
        .collect()
}

/// `changelog-fold --version V --date YYYY-MM-DD --out FILE`: writes `CHANGELOG.md` with the release section
/// folded from the fragments to FILE. The checkout is left as it is (the dry run keeps FILE in the bundle).
pub(crate) fn changelog_fold(root: &Path, args: &[String]) -> Outcome {
    let [version, date, out] = flags(args, &["--version", "--date", "--out"])?[..] else {
        return Err(vec!["changelog-fold: three values expected".to_owned()]);
    };
    if !release::is_version(version) {
        return Err(vec![format!("--version `{version}` is not X.Y.Z[-pre]")]);
    }
    if !release_uat::is_date(date) {
        return Err(vec![format!("--date `{date}` is not YYYY-MM-DD")]);
    }
    let changelog = read(root, "CHANGELOG.md").map_err(|e| vec![e])?;
    let frags = fragments(root)?;
    if release::has_section(&changelog, version) {
        // The same rule as `release-check`: a section written by hand is the release's, with no fragment left.
        if !frags.is_empty() {
            return Err(vec![format!(
                "CHANGELOG.md already has a [{version}] section and changelog.d/ has {} fragments",
                frags.len()
            )]);
        }
        std::fs::write(out, &changelog).map_err(|e| vec![format!("{out}: {e}")])?;
        println!("changelog-fold: CHANGELOG.md already has [{version}]; copied to {out}");
        return Ok(());
    }
    let entries: Vec<release::Entry> = frags.into_iter().flat_map(|(_, e)| e).collect();
    let text = release::insert_section(
        &changelog,
        &release::release_section(version, date, &entries),
    );
    std::fs::write(out, text).map_err(|e| vec![format!("{out}: {e}")])?;
    println!("changelog-fold: wrote {out} ({} entries)", entries.len());
    Ok(())
}

#[cfg(test)]
#[path = "release_cmd_tests.rs"]
mod tests;
