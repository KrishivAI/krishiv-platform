// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The I/O half of the policy commands: git, files and arguments around the pure rules of `policy.rs`.

use std::path::Path;
use std::process::Command;

use crate::policy;
use crate::release;
use crate::test_scope;

type Outcome = Result<(), Vec<String>>;

/// The value after `--name` in `args`.
fn flag<'a>(args: &'a [String], name: &str) -> Result<&'a str, Vec<String>> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .ok_or_else(|| vec![format!("{name} <value> is required")])
}

/// `git diff <args> <base>...HEAD` in `root`.
fn diff(root: &Path, base: &str, args: &[&str]) -> Result<String, Vec<String>> {
    let range = format!("{base}...HEAD");
    let out = Command::new("git")
        .arg("diff")
        .args(args)
        .arg(&range)
        .current_dir(root)
        .output()
        .map_err(|e| vec![format!("git diff: {e}")])?;
    if !out.status.success() {
        return Err(vec![format!(
            "git diff {range}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )]);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The paths of a `-z` listing. Without `-z` git quotes a path with unusual bytes, and a prefix filter drops it.
fn nul_paths(listing: &str) -> Vec<&str> {
    listing.split_terminator('\0').collect()
}

fn read(path: &str) -> Result<String, Vec<String>> {
    std::fs::read_to_string(path).map_err(|e| vec![format!("{path}: {e}")])
}

/// `workflow-lint`: our own rules over every workflow and every composite action under `.github/actions/` (their
/// `uses:` must be pinned too); zizmor runs beside it in CI.
pub(crate) fn workflow_lint(root: &Path) -> Outcome {
    let dir = root.join(".github/workflows");
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| vec![format!("{}: {e}", dir.display())])?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
        .collect();
    let actions = root.join(".github/actions");
    if actions.is_dir() {
        composite_actions(&actions, &mut entries)?;
    }
    entries.sort();
    let mut errors = Vec::new();
    for path in &entries {
        let text =
            std::fs::read_to_string(path).map_err(|e| vec![format!("{}: {e}", path.display())])?;
        let name = path
            .strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string();
        errors.extend(policy::workflow_lint(&name, &text));
        let read_called =
            |uses: &str| std::fs::read_to_string(root.join(uses.trim_start_matches("./"))).ok();
        errors.extend(policy::reusable_permissions(&name, &text, &read_called));
        if path.file_name().is_some_and(|f| f == "release.yml") {
            errors.extend(policy::release_identity(&name, &text));
            errors.extend(crate::release_digests::release_digests(&name, &text));
        }
        if path.file_name().is_some_and(|f| f == "security-scans.yml") {
            errors.extend(crate::release_digests::scans_runners(&name, &text));
        }
    }
    if errors.is_empty() {
        println!(
            "workflow-lint: ok ({} workflow and action files)",
            entries.len()
        );
        Ok(())
    } else {
        Err(errors)
    }
}

/// `pr-size --base REF`: prints the counted lines of the diff. Nothing fails on size.
pub(crate) fn pr_size(root: &Path, args: &[String]) -> Outcome {
    let base = flag(args, "--base")?;
    let report = policy::pr_size(&diff(root, base, &["--numstat", "-M"])?);
    println!(
        "pr-size: {} counted lines; {} test lines at half weight, {} excluded",
        report.counted, report.test_lines, report.excluded_lines
    );
    for b in &report.binaries {
        println!("pr-size: binary file {b} (review it by name)");
    }
    Ok(())
}

/// `changes --base REF`: `rust=`, `ui=`, `workflows=`, `text=` and `packages=` lines for `$GITHUB_OUTPUT`. `packages=` names the crates a
/// pull request tests, space-separated (`test_scope`); empty is the whole workspace.
pub(crate) fn changes(root: &Path, args: &[String], metadata: &str) -> Outcome {
    let base = flag(args, "--base")?;
    let names = diff(root, base, &["--name-only", "--no-renames"])?;
    let paths: Vec<&str> = names.lines().filter(|l| !l.is_empty()).collect();
    let c = policy::changes(&paths);
    let packages = test_scope::scope(metadata, &paths)
        .map_err(|e| vec![e])?
        .map(|s| s.into_iter().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    println!(
        "rust={}\nui={}\nworkflows={}\ntext={}\npackages={packages}",
        c.rust, c.ui, c.workflows, c.text
    );
    Ok(())
}

/// Every `action.yml` / `action.yaml` below `dir`.
fn composite_actions(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), Vec<String>> {
    for entry in std::fs::read_dir(dir).map_err(|e| vec![format!("{}: {e}", dir.display())])? {
        let path = entry
            .map_err(|e| vec![format!("{}: {e}", dir.display())])?
            .path();
        if path.is_dir() {
            composite_actions(&path, out)?;
        } else if path
            .file_name()
            .is_some_and(|n| n == "action.yml" || n == "action.yaml")
        {
            out.push(path);
        }
    }
    Ok(())
}

/// `changelog --base REF`: a change under `crates/` or `ui/` brings a `changelog.d/` fragment, and every fragment
/// the PR adds or changes reads as `release-check` reads it (known kinds, continuation lines).
pub(crate) fn changelog(root: &Path, args: &[String]) -> Outcome {
    let base = flag(args, "--base")?;
    let names = diff(root, base, &["--name-only", "--diff-filter=ACMR"])?;
    let paths: Vec<&str> = names.lines().filter(|l| !l.is_empty()).collect();
    policy::changelog_fragment(&paths).map_err(|e| vec![e])?;
    let errors: Vec<String> = policy::fragments(&paths)
        .into_iter()
        .filter_map(|p| {
            let name = p.trim_start_matches("changelog.d/");
            std::fs::read_to_string(root.join(p))
                .map_err(|e| format!("{p}: {e}"))
                .and_then(|t| release::parse_fragment(name, &t))
                .err()
        })
        .collect();
    if !errors.is_empty() {
        return Err(errors);
    }
    println!("changelog: ok");
    Ok(())
}

/// `frozen-migrations --base REF`: the PR only adds migrations; it changes, renames or deletes none of the base's.
pub(crate) fn frozen_migrations(root: &Path, args: &[String]) -> Outcome {
    let base = flag(args, "--base")?;
    let names = diff(
        root,
        base,
        &["--name-only", "-z", "--no-renames", "--diff-filter=a"],
    )?;
    let paths = nul_paths(&names);
    policy::frozen_migrations(&paths)?;
    println!("frozen-migrations: ok");
    Ok(())
}

/// `migrations --base REF`: the rules for the migrations the PR adds ([`policy::new_migrations`]), against those on
/// `REF`.
pub(crate) fn migrations(root: &Path, args: &[String]) -> Outcome {
    let base = flag(args, "--base")?;
    let dir = "crates/krishiv-platform-store/migrations/";
    let listed = Command::new("git")
        .args(["ls-tree", "-r", "-z", "--name-only", base, "--", dir])
        .current_dir(root)
        .output()
        .map_err(|e| vec![format!("git ls-tree: {e}")])?;
    if !listed.status.success() {
        return Err(vec![format!(
            "git ls-tree {base}: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        )]);
    }
    let on_base = String::from_utf8_lossy(&listed.stdout).into_owned();
    let names = diff(
        root,
        base,
        &["--name-only", "-z", "--no-renames", "--diff-filter=A"],
    )?;
    let mut texts = Vec::new();
    for path in nul_paths(&names)
        .into_iter()
        .filter(|p| p.starts_with(dir) && p.ends_with(".sql"))
    {
        texts.push((path.to_owned(), read(&root.join(path).to_string_lossy())?));
    }
    let base_names = nul_paths(&on_base);
    let added: Vec<(&str, &str)> = texts
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    policy::new_migrations(&base_names, &added)?;
    println!("migrations: ok ({} added)", added.len());
    Ok(())
}

/// `cla --pr FILE --commits FILE --signed FILE --allow FILE`: `--pr` is the API's `pulls/{n}` JSON (its opener and
/// commit count), `--commits` its `pulls/{n}/commits`. Prints the status description; fails when not covered.
pub(crate) fn cla(args: &[String]) -> Outcome {
    let pr: serde_json::Value = serde_json::from_str(&read(flag(args, "--pr")?)?)
        .map_err(|e| vec![format!("--pr: {e}")])?;
    let opener = pr
        .get("user")
        .and_then(policy::account)
        .ok_or_else(|| vec!["--pr: no `user` with a login and an id".to_owned()])?;
    let expected = pr
        .get("commits")
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| vec!["--pr: no `commits` count".to_owned()])?;
    let commits = policy::parse_commits(&read(flag(args, "--commits")?)?).map_err(|e| vec![e])?;
    let signed = policy::parse_signed(&read(flag(args, "--signed")?)?).map_err(|e| vec![e])?;
    let allow = policy::parse_allow_list(&read(flag(args, "--allow")?)?).map_err(|e| vec![e])?;
    let input = policy::ClaInput {
        opener: &opener,
        commits: &commits,
        expected,
    };
    let verdict = policy::cla_verdict(&input, &signed, &allow);
    println!("{}", verdict.description());
    if verdict.passes() {
        Ok(())
    } else {
        Err(vec![verdict.description()])
    }
}

/// `deny-ignores`: every ignored advisory has a reason and a look-again date not yet passed.
pub(crate) fn deny_ignores(root: &Path) -> Outcome {
    let text = read(&root.join("deny.toml").display().to_string())?;
    let errors = policy::deny_ignores(&text, &policy::today_utc());
    if errors.is_empty() {
        println!("deny-ignores: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

/// `security-review --paths FILE --changed FILE --head SHA --evidence FILE`: a PR that changes a path of the paths
/// file needs a trusted comment or review that passes a Fable or Opus diff review of `--head` (CONTRIBUTING.md).
pub(crate) fn security_review(args: &[String]) -> Outcome {
    use crate::security_review as sr;
    let patterns = sr::parse_patterns(&read(flag(args, "--paths")?)?).map_err(|e| vec![e])?;
    let changed_text = read(flag(args, "--changed")?)?;
    let changed: Vec<&str> = changed_text.lines().filter(|l| !l.is_empty()).collect();
    let head = flag(args, "--head")?;
    let hits = sr::sensitive(&patterns, &changed);
    if hits.is_empty() {
        println!("security-review: no security-sensitive path changed");
        return Ok(());
    }
    for p in &hits {
        println!("security-review: sensitive path {p}");
    }
    let records = sr::parse_records(&read(flag(args, "--evidence")?)?).map_err(|e| vec![e])?;
    if let Some(r) = sr::approval(&records, head) {
        println!(
            "security-review: ok, diff review of {head} posted by {} ({}, {}; {})",
            r.user,
            r.permission,
            r.at,
            sr::reviewer_line(r.body.as_deref().unwrap_or_default()).unwrap_or_default()
        );
        return Ok(());
    }
    // Carry-over: with the clone and the base commit given, a pass of an earlier commit covers a head that is only
    // clean merges of the base away from it (`security_review::carry` has the rules).
    if let (Ok(repo), Ok(base)) = (flag(args, "--repo"), flag(args, "--base")) {
        let (from, notes) = sr::carry(&records, head, |reviewed| {
            crate::review_carry::merge_walk(Path::new(repo), base, reviewed, head)
        });
        for n in &notes {
            println!("{n}");
        }
        if from.is_some() {
            return Ok(());
        }
    }
    Err(vec![format!(
        "{} security-sensitive path(s) changed and the newest review record of {head} on the PR is not a pass (or \
         there is none): a comment or review by someone with write permission with the line `{}` and the line \
         `Diff review passed at <full 40-character head sha>` (CONTRIBUTING.md \"Security-sensitive \
         paths\"), then rerun the failed jobs; a pass of an earlier commit counts only when the head is clean \
         merges of the base away from it",
        hits.len(),
        sr::REVIEWER_LINES.join("` or `")
    )])
}
