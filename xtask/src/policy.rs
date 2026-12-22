// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! PR policy checks: the PR size report, the path filter, the changelog fragment, our own workflow rules and the CLA
//! verdict. Pure (strings in, verdicts out) so each rule is tested without a checkout; `main.rs` does the I/O.
//! The size report and the path filter follow krishiv-engine's `xtask/src/ci.rs`. The size is reported, never a limit:
//! every review requirement stays, a large PR is only reviewed in more than one sitting.

use std::collections::BTreeSet;

/// Test code counts at half weight, as the engine.
const TEST_LINE_DIVISOR: u64 = 2;

/// Machine-written files that never count in the size report. Widening this list is itself a reviewed change.
const EXCLUDED_NAMES: &[&str] = &[
    "Cargo.lock",
    "pnpm-lock.yaml",
    "openapi.json",
    "LICENSE",
    "LICENSE-APACHE",
];
const EXCLUDED_PREFIXES: &[&str] = &[
    ".sqlx/",
    "ui/apps/console/src/lib/api/schema.gen.ts",
    "ui/apps/console/src/lib/i18n/gen/",
    "ui/apps/console/tests/screenshots/",
];
const EXCLUDED_SUFFIXES: &[&str] = &[".lock", ".snap", ".gen.ts"];

/// Whether `path` is excluded from the size report.
fn excluded(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    EXCLUDED_NAMES.contains(&name)
        || EXCLUDED_PREFIXES.iter().any(|p| path.starts_with(p))
        || EXCLUDED_SUFFIXES.iter().any(|s| path.ends_with(s))
}

/// Whether `path` is test code (half weight).
fn is_test(path: &str) -> bool {
    path.contains("/tests/")
        || path.starts_with("tests/")
        || path.ends_with("_tests.rs")
        || path.ends_with("/tests.rs")
        || path.ends_with(".test.ts")
        || path.ends_with(".spec.ts")
}

/// The counted size of a PR.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SizeReport {
    /// Counted lines: other lines in full, test lines halved (rounded up).
    pub(crate) counted: u64,
    /// Lines in test files, before halving.
    pub(crate) test_lines: u64,
    /// Lines in excluded files (not counted).
    pub(crate) excluded_lines: u64,
    /// Binary files changed (`-` in numstat); each must be reviewed by name.
    pub(crate) binaries: Vec<String>,
}

/// Counts `git diff --numstat` output. A rename (`a => b`, or `{a => b}/c`) counts under its new path.
pub(crate) fn pr_size(numstat: &str) -> SizeReport {
    let mut report = SizeReport::default();
    for line in numstat.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = new_path(path);
        if add == "-" || del == "-" {
            if !excluded(&path) {
                report.binaries.push(path);
            }
            continue;
        }
        let lines = add.parse::<u64>().unwrap_or(0) + del.parse::<u64>().unwrap_or(0);
        if excluded(&path) {
            report.excluded_lines += lines;
        } else if is_test(&path) {
            report.test_lines += lines;
        } else {
            report.counted += lines;
        }
    }
    report.counted += report.test_lines.div_ceil(TEST_LINE_DIVISOR);
    report
}

/// The new path of a numstat rename: `old => new` or `pre/{old => new}/post`.
fn new_path(path: &str) -> String {
    match (path.find('{'), path.find(" => "), path.find('}')) {
        (Some(open), Some(arrow), Some(close)) if open < arrow && arrow < close => {
            let joined = format!(
                "{}{}{}",
                &path[..open],
                &path[arrow + 4..close],
                &path[close + 1..]
            );
            joined.replace("//", "/")
        }
        (_, Some(arrow), _) => path[arrow + 4..].to_owned(),
        _ => path.to_owned(),
    }
}

/// Which parts of the gate a PR's changed paths need.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// The Rust jobs: anything but docs and the console alone.
    pub(crate) rust: bool,
    /// The `ui` gate: `ui/`, the API document, its workflow or the npm licence list.
    pub(crate) ui: bool,
    /// `workflow-lint`: a workflow, a composite action or a script under `.github/`, or the lint's rules in `xtask/`.
    pub(crate) workflows: bool,
    /// `text-lint` (typos, taplo, shellcheck, markdownlint, the onboarding and compose Python checks): a text path
    /// ([`is_text`]). Path-scoped on a pull request (essential PR checks); the queue runs it always.
    pub(crate) text: bool,
}

/// Whether `text-lint` reads a path: documentation, TOML, YAML, shell, Python, plain text, the deploy folder (the
/// onboarding page, compose, the install script), the git hooks and the lint configurations. Rust source, the lock
/// file, JSON and the console are left to their own jobs (typos still reads them in the queue and on main).
pub(crate) fn is_text(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let name = path.rsplit('/').next().unwrap_or(path);
    is_docs(path)
        || (matches!(
            ext.as_deref(),
            Some("md" | "toml" | "yml" | "yaml" | "sh" | "py" | "txt")
        ) && !path.starts_with("ui/"))
        || path.starts_with("deploy/")
        || path.starts_with(".githooks/")
        || name.starts_with(".markdownlint")
}

/// Whether a path is documentation only (no Rust job needed).
pub(crate) fn is_docs(path: &str) -> bool {
    (std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        && !path.starts_with("crates/")
        && !path.starts_with(".github/"))
        || path.starts_with("docs/")
        || path.starts_with("changelog.d/")
}

/// Classifies changed paths. An empty list (no pull request to compare with) runs everything.
pub(crate) fn changes(paths: &[&str]) -> Changes {
    if paths.is_empty() {
        return Changes {
            rust: true,
            ui: true,
            workflows: true,
            text: true,
        };
    }
    let ui = paths.iter().any(|p| {
        p.starts_with("ui/")
            || *p == "openapi.json"
            || *p == ".github/workflows/ui.yml"
            || *p == "licensing.toml"
    });
    let rust = paths.iter().any(|p| !p.starts_with("ui/") && !is_docs(p));
    let workflows = paths
        .iter()
        .any(|p| p.starts_with(".github/") || p.starts_with("xtask/"));
    let text = paths.iter().any(|p| is_text(p));
    Changes {
        rust,
        ui,
        workflows,
        text,
    }
}

/// The changelog fragments among `paths`: `changelog.d/<topic>.md`, the README and subfolders left out. The
/// `changelog` gate parses each one the PR adds or changes, so a fragment `release-check` cannot fold fails on the PR
/// and not on the release day.
pub(crate) fn fragments<'a>(paths: &[&'a str]) -> Vec<&'a str> {
    paths
        .iter()
        .copied()
        .filter(|p| {
            p.strip_prefix("changelog.d/")
                .is_some_and(|f| f.ends_with(".md") && !f.contains('/') && f != "README.md")
        })
        .collect()
}

/// The changelog rule: a change under `crates/` or `ui/` needs a fragment `changelog.d/*.md`. `paths` are the
/// PR's added, copied, modified or renamed paths. Returns the reason when the rule fails.
pub(crate) fn changelog_fragment(paths: &[&str]) -> Result<(), String> {
    let needs = paths
        .iter()
        .any(|p| p.starts_with("crates/") || p.starts_with("ui/"));
    if needs && fragments(paths).is_empty() {
        Err("a change under crates/ or ui/ needs a fragment changelog.d/<topic>.md (changelog.d/README.md)".to_owned())
    } else {
        Ok(())
    }
}

/// The store's migrations, which sqlx applies in order.
const MIGRATIONS: &str = "crates/krishiv-platform-store/migrations/";

/// The migration rule: a migration that is on the base branch never changes, not even in a comment. sqlx keeps a
/// checksum of the whole file, so a database that applied it refuses to migrate afterwards. Tests do not notice:
/// they migrate empty databases. `paths` are the PR's paths other than added ones (a rename counts as deleted).
pub(crate) fn frozen_migrations(paths: &[&str]) -> Result<(), Vec<String>> {
    let errors: Vec<String> = paths
        .iter()
        .filter(|p| p.starts_with(MIGRATIONS))
        .map(|p| {
            format!(
                "{p}: a migration on the base branch is frozen (sqlx checksum): restore it and add a new migration"
            )
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// The migration rules for the migrations a PR adds (`base`: the file names of the migrations on the base branch;
/// `added`: the PR's new files with their text). A new migration has a name of the form sqlx reads, `<14-digit
/// version>_<words>.sql`, a version later than the newest on the base, a version no other migration has, and a
/// finite `lock_timeout` as its first statement (Postgres waits for ever by default). "Later", because sqlx applies
/// what is missing in version order, an older version too: a fresh database would run it before the newer ones and
/// an upgraded database after them. A `-- no-transaction` file (sqlx's marker, which must be its first line:
/// `CREATE INDEX CONCURRENTLY`) holds one statement that cannot set a lock wait, and `migrate` sets the session's
/// before it runs.
pub(crate) fn new_migrations(base: &[&str], added: &[(&str, &str)]) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let name_of = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let on_base: Vec<u64> = base
        .iter()
        .filter_map(|n| migration_version(&name_of(n)))
        .collect();
    let newest = on_base.iter().max().copied();
    let mut seen: BTreeSet<u64> = on_base.into_iter().collect();
    for (path, text) in added {
        let name = name_of(path);
        let Some(version) = migration_version(&name) else {
            errors.push(format!(
                "{path}: a migration is named <14-digit version>_<lower case words>.sql"
            ));
            continue;
        };
        if newest.is_some_and(|newest| version <= newest) {
            errors.push(format!(
                "{path}: its version is not later than the newest migration on the base branch ({}): merge the base \
                 branch in and give it a later version",
                newest.unwrap_or_default()
            ));
        }
        if !seen.insert(version) {
            errors.push(format!(
                "{path}: another migration has the version {version}: every version is used once"
            ));
        }
        if let Err(why) = lock_timeout_first(text) {
            errors.push(format!("{path}: {why}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// The version of a migration file name (`<14 digits>_<lower case words>.sql`).
fn migration_version(name: &str) -> Option<u64> {
    let (version, rest) = name.split_once('_')?;
    let words = rest.strip_suffix(".sql")?;
    let plain = !words.is_empty()
        && words
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if version.len() == 14 && version.bytes().all(|b| b.is_ascii_digit()) && plain {
        version.parse().ok()
    } else {
        None
    }
}

/// What follows the block comment `text` starts with. PostgreSQL's block comments nest; an unclosed one runs to the end.
fn after_block_comment(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix("/*") {
            depth += 1;
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("*/") {
            depth = depth.saturating_sub(1);
            rest = tail;
            if depth == 0 {
                break;
            }
        } else {
            let mut chars = rest.chars();
            chars.next();
            rest = chars.as_str();
        }
    }
    rest
}

/// Whether the first statement of a migration is `SET lock_timeout = '<n>ms|s|min'` with `n` above 0, or the file is
/// a `-- no-transaction` one.
fn lock_timeout_first(text: &str) -> Result<(), String> {
    if text
        .lines()
        .next()
        .is_some_and(|l| l.trim_end() == "-- no-transaction")
    {
        return Ok(());
    }
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail);
        } else if rest.starts_with("/*") {
            rest = after_block_comment(rest);
        } else {
            break;
        }
    }
    let statement = rest.split(';').next().unwrap_or_default();
    let words: Vec<String> = statement
        .split(|c: char| c.is_whitespace() || c == '=')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let [set, name, value] = &words[..] else {
        return Err(
            "its first statement is not `SET lock_timeout = '5s';` (the finite lock wait of a migration)"
                .to_owned(),
        );
    };
    let quoted = value.trim_matches('\'');
    let digits = quoted.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &quoted[digits.len()..];
    let positive = digits.parse::<u64>().is_ok_and(|n| n > 0);
    if set == "set" && name == "lock_timeout" && positive && ["ms", "s", "min"].contains(&unit) {
        Ok(())
    } else {
        Err(
            "its first statement is not `SET lock_timeout = '5s';` (the finite lock wait of a migration)"
                .to_owned(),
        )
    }
}

/// Triggers a fork or anyone with an account can start: never on `vps2`.
const STRANGER_TRIGGERS: &[&str] = &[
    "pull_request_target",
    "issue_comment",
    "issues",
    "discussion",
    "discussion_comment",
    "pull_request_review",
    "pull_request_review_comment",
    "workflow_run",
    "fork",
    "watch",
];

/// The whole `runs-on` value a vps2 job of a `pull_request` workflow must have, so that a pull request from a fork
/// runs on a GitHub-hosted runner (go-public, vps2 only for trusted branches). Compared whole, so an expression that
/// only contains the comparison (and inverts it) is refused. It is a guard against our own mistakes: a fork's pull
/// request runs the fork's workflow file, so the boundary against a hostile fork is the approval GitHub asks for
/// outside contributors and the runner's job-started hook (`.github/runner/job-started.sh`). The merge queue runs on
/// GitHub-hosted runners too: vps2 does one job at a time, and the queue drops an entry after two hours.
pub(crate) const SAME_REPO_GUARD: &str = "${{ github.event_name != 'pull_request' && github.event_name != 'merge_group' && fromJSON('[\"self-hosted\",\"vps2\"]') || 'ubuntu-latest' }}";

/// The whole `runs-on` value of a light job of `ci.yml` on Celesto CI (a trial on a prepaid credit): a
/// fork's pull request runs on a GitHub-hosted runner, as with [`SAME_REPO_GUARD`]; a trusted run (a pull request from
/// a branch of this repository, a push, the merge queue) on a Celesto microVM of the `celesto-memory` size (2 vCPU,
/// 8 GB; one job per microVM, deleted after it); every other event (the nightly's `schedule`, `workflow_dispatch`) on
/// vps2. The repository variable `KRISHIV_CELESTO` set to `off` sends every job back to exactly what
/// [`SAME_REPO_GUARD`] gives: the credit has no fallback, and with none left a Celesto job stays queued. A stranger's
/// job never runs on, or is billed to, a runner we pay for. Compared whole, like [`SAME_REPO_GUARD`].
pub(crate) const CELESTO_GUARD: &str = "${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || vars.KRISHIV_CELESTO != 'off' && contains(fromJSON('[\"pull_request\",\"push\",\"merge_group\"]'), github.event_name) && 'celesto-memory' || github.event_name != 'pull_request' && github.event_name != 'merge_group' && fromJSON('[\"self-hosted\",\"vps2\"]') || 'ubuntu-latest' }}";

/// The part every Celesto runner label has (`celesto-memory` and the other sizes). Only [`CELESTO_GUARD`] may name one.
const CELESTO_LABEL: &str = "celesto";

/// The whole `runs-on` value `cla.yml` must have to use vps2 on its stranger-startable triggers (GitHub-hosted jobs
/// stopped by org billing): while the repository is private, a `workflow_run` of this repository's own PR or a
/// comment by a member goes to vps2, a fork's PR or a stranger's comment to a GitHub-hosted runner. Once the
/// repository is public (GitHub-hosted minutes are free), every run is GitHub-hosted: the job mints the krishiv-cla
/// app token, and on vps2 it shares the runner's OS user (its `~/.cargo/bin`, the runner's own `externals/`) with
/// pull-request builds that run third-party build scripts (platform 0.1 security review, C-2). cla.yml checks out
/// and runs the default branch only, never PR code. Compared whole, like [`SAME_REPO_GUARD`].
pub(crate) const CLA_GUARD: &str = "${{ github.event.repository.private && ((github.event_name == 'workflow_run' && github.event.workflow_run.head_repository.full_name == github.repository) || (github.event_name == 'issue_comment' && contains(fromJSON('[\"OWNER\",\"MEMBER\",\"COLLABORATOR\"]'), github.event.comment.author_association))) && fromJSON('[\"self-hosted\",\"vps2\"]') || 'ubuntu-latest' }}";

/// The runner label of the release jobs (decision B): one vps2 runner carries it, and only the release
/// workflows, started by a tag push or by hand, may name it.
pub(crate) const RELEASE_RUNNER: &str = "vps2-release";

/// The workflows that may run on [`RELEASE_RUNNER`].
const RELEASE_WORKFLOWS: &[&str] = &["release.yml", "release-bundle.yml"];

/// The one workflow that may use [`CLA_GUARD`]: it checks out and runs the default branch only.
const CLA_WORKFLOW: &str = "cla.yml";

/// The `ref:` every checkout of a [`CLA_GUARD`] workflow must have.
const DEFAULT_BRANCH_REF: &str = "ref: ${{ github.event.repository.default_branch }}";

/// The 1-based lines of the `actions/checkout` steps that may check out other code than the default branch: no
/// [`DEFAULT_BRANCH_REF`] line directly under the step's `with:`, a `repository:` there (a fork's default branch is
/// the fork's code), or a flow-style step (`- { uses: actions/checkout@... }`), which this line reader cannot
/// judge. A step runs from its `- ` line to the next line indented no deeper than that dash (comments already cut
/// from `lines`).
fn checkouts_off_default_branch(lines: &[&str]) -> Vec<usize> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut found = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("- {") || trimmed.starts_with('{') {
            if trimmed.contains("actions/checkout@") {
                found.push(n + 1);
            }
            continue;
        }
        let Some(uses) = trimmed
            .strip_prefix("uses:")
            .or_else(|| trimmed.strip_prefix("- uses:"))
        else {
            continue;
        };
        if !uses
            .trim()
            .trim_matches(['"', '\''])
            .starts_with("actions/checkout@")
        {
            continue;
        }
        // The step's own `- ` line: this one, or the nearest line above it that starts a list item less indented.
        let start = (0..=n)
            .rev()
            .find(|&i| {
                let t = lines[i].trim_start();
                t.starts_with("- ") && (i == n || indent(lines[i]) < indent(line))
            })
            .unwrap_or(n);
        let dash = indent(lines[start]);
        let end = (start + 1..lines.len())
            .find(|&i| !lines[i].trim().is_empty() && indent(lines[i]) <= dash)
            .unwrap_or(lines.len());
        // The step's `with:` block: the lines after its `with:` key that are indented deeper than that key.
        let mut with_lines = Vec::new();
        if let Some(w) = (start..end)
            .find(|&i| lines[i].trim_start().trim_start_matches("- ").trim_end() == "with:")
        {
            let key = indent(lines[w]) + usize::from(lines[w].trim_start().starts_with("- ")) * 2;
            with_lines.extend(
                lines[w + 1..end]
                    .iter()
                    .take_while(|l| l.trim().is_empty() || indent(l) > key)
                    .map(|l| l.trim()),
            );
        }
        let has_ref = with_lines.contains(&DEFAULT_BRANCH_REF);
        let other_repo = with_lines.iter().any(|l| l.starts_with("repository:"));
        if !has_ref || other_repo {
            found.push(n + 1);
        }
    }
    found
}

/// A `name:` value written as a plain (unquoted) YAML scalar that holds `": "`: YAML reads that colon as a second
/// mapping key, so the whole file fails to load and GitHub starts no run of it (release.yml and release-bundle.yml
/// once had `- name: build the console`, and no tag could start a release). Quote the value or drop the colon.
fn plain_scalar_colon(trimmed: &str) -> Option<String> {
    let value = trimmed
        .strip_prefix("- name:")
        .or_else(|| trimmed.strip_prefix("name:"))?
        .trim();
    // A ` #` comment ends a plain scalar: `name: a # see: b` is valid YAML.
    let value = value.split(" #").next().unwrap_or(value).trim_end();
    let quoted = value.starts_with(['"', '\'', '|', '>', '{', '[']);
    (!quoted && value.contains(": ")).then(|| {
        format!("`name: {value}` is not valid YAML (\": \" in a plain scalar); quote it or drop the colon")
    })
}

/// `file` is `name` itself or a path ending in `/name`.
fn is_workflow(file: &str, name: &str) -> bool {
    file == name || file.ends_with(&format!("/{name}"))
}

/// The lines `release.yml`'s draft notes must hold, so the published verify commands accept only this workflow at
/// the release's own tag (`$REPO` and `$TAG` are the job's environment).
pub(crate) const RELEASE_IDENTITY: [&str; 2] = [
    "--certificate-identity https://github.com/$REPO/.github/workflows/release.yml@refs/tags/$TAG --certificate-oidc-issuer https://token.actions.githubusercontent.com",
    "gh attestation verify <file> -R $REPO --signer-workflow $REPO/.github/workflows/release.yml --source-ref refs/tags/$TAG",
];

/// `release.yml` names the exact signer identity in its verify commands (never a pattern).
pub(crate) fn release_identity(file: &str, text: &str) -> Vec<String> {
    let mut errors: Vec<String> = RELEASE_IDENTITY
        .iter()
        .filter(|line| !text.contains(*line))
        .map(|line| format!("{file}: the release notes must name the exact signer: `{line}`"))
        .collect();
    if text.contains("--certificate-identity-regexp") {
        errors.push(format!(
            "{file}: --certificate-identity-regexp accepts any workflow of the repository; name the exact identity"
        ));
    }
    errors
}

/// Our own workflow rules, beside `zizmor`: no `pull_request_target`; every action pinned to a full commit (or
/// local); a self-hosted runner only as `vps2`, never on a workflow a stranger can start (but as exactly
/// [`CLA_GUARD`] in `cla.yml`), on a `pull_request` workflow only as exactly [`SAME_REPO_GUARD`] or
/// [`CELESTO_GUARD`]; a Celesto runner only as exactly [`CELESTO_GUARD`], never on a workflow a stranger can start;
/// and [`RELEASE_RUNNER`] only in the release workflows. Line-based over our own workflow style; `zizmor` reads the
/// YAML properly.
pub(crate) fn workflow_lint(file: &str, text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let mut stranger = None;
    let mut self_hosted = None;
    let mut pull_request = false;
    let mut unguarded = Vec::new();
    let mut cla_guard = None;
    let mut in_on = false;
    let is_action = file.ends_with("action.yml") || file.ends_with("action.yaml");
    let lines: Vec<&str> = text
        .lines()
        .map(|raw| raw.split(" #").next().unwrap_or(raw))
        .collect();
    for (n, line) in lines.iter().copied().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let at = format!("{file}:{}", n + 1);
        // Any mention outside the release workflows, a runner from an expression (`- runner: vps2-release` in a
        // matrix, a default input) included: the `runs-on:` arm below sees only literal labels.
        if trimmed.contains(RELEASE_RUNNER)
            && !RELEASE_WORKFLOWS.iter().any(|w| is_workflow(file, w))
        {
            errors.push(format!(
                "{at}: the release runner `{RELEASE_RUNNER}` outside {}",
                RELEASE_WORKFLOWS.join(", ")
            ));
        }
        // Any mention, as with the release runner: a literal label in any form, a matrix value, an expression of
        // another shape. Labels are compared without case, as GitHub does.
        // A composite action picks no runner (no `runs-on`); the setup action matches Celesto's runner names.
        if !is_action
            && trimmed.to_ascii_lowercase().contains(CELESTO_LABEL)
            && trimmed.strip_prefix("runs-on:").map(str::trim) != Some(CELESTO_GUARD)
        {
            errors.push(format!(
                "{at}: a Celesto runner other than as `runs-on: {CELESTO_GUARD}`"
            ));
        }
        if !line.starts_with(' ') && !line.trim().is_empty() {
            in_on = line.starts_with("on:") || line.starts_with("\"on\":");
        }
        if line.contains("pull_request_target") {
            errors.push(format!("{at}: pull_request_target is refused"));
        }
        if let Some(e) = plain_scalar_colon(trimmed) {
            errors.push(format!("{at}: {e}"));
        }
        if in_on
            && stranger.is_none()
            && STRANGER_TRIGGERS.iter().any(|t| trigger_named(trimmed, t))
        {
            stranger = Some(at.clone());
        }
        if in_on && trigger_named(trimmed, "pull_request") {
            pull_request = true;
        }
        if let Some(uses) = trimmed
            .strip_prefix("uses:")
            .or_else(|| trimmed.strip_prefix("- uses:"))
        {
            let uses = uses.trim().trim_matches(['"', '\'']);
            if !uses.starts_with("./") && !own_action(uses) && !pinned(uses) {
                errors.push(format!(
                    "{at}: `{uses}` is not pinned to a full commit (or a docker digest)"
                ));
            }
        }
        // Literal labels are read in the one-line, flow or block form. A runner from an expression cannot be resolved
        // here, so it is taken as possibly vps2: refused on a stranger's trigger and, unless it is exactly
        // `SAME_REPO_GUARD` (which holds the literal labels and takes the arm above), on a `pull_request` workflow.
        if let Some(value) = trimmed.strip_prefix("runs-on:") {
            let runner = runs_on(value, &lines[n + 1..], line.len() - trimmed.len());
            // A runner group or a self-hosted label is no GitHub-hosted runner; only vps2 is allowed.
            if runner == CELESTO_GUARD {
                // It sends a fork's pull request to a GitHub-hosted runner, so it needs no other guard there (its
                // `merge_group` is an event name, not a runner group); every other event gets a runner of ours, so a
                // stranger's trigger is refused below.
                self_hosted.get_or_insert(at);
            } else if runner.contains("self-hosted")
                || runner.contains("vps2")
                || runner.contains("group")
            {
                // The guard's `merge_group` is an event name, not a runner group.
                if runner != SAME_REPO_GUARD
                    && (!runner.contains("vps2") || runner.contains("group"))
                {
                    errors.push(format!(
                        "{at}: a self-hosted runner other than vps2 (`{}`)",
                        runner.trim()
                    ));
                }
                if runner != SAME_REPO_GUARD {
                    unguarded.push(at.clone());
                }
                if runner == CLA_GUARD && is_workflow(file, CLA_WORKFLOW) {
                    cla_guard.get_or_insert(at);
                } else {
                    self_hosted.get_or_insert(at);
                }
            } else if runner.contains("${{") {
                // An expression (`${{ matrix.runner }}`, `${{ vars.RUNNER }}`, an input) may name vps2; for the
                // stranger rule and the pull-request guard rule it counts as vps2. The "only vps2" rule cannot judge
                // it and leaves it.
                let at = format!("{at} (a runner from an expression)");
                unguarded.push(at.clone());
                self_hosted.get_or_insert(at);
            }
        }
    }
    if pull_request {
        for at in unguarded {
            errors.push(format!(
                "{at}: vps2 on a pull_request workflow without `{SAME_REPO_GUARD}`; a fork's pull request must run on a GitHub-hosted runner"
            ));
        }
    }
    // The guard's exemption rests on cla.yml running the default branch only: every checkout in the file
    // names it.
    if let Some(at) = cla_guard {
        for checkout in checkouts_off_default_branch(&lines) {
            errors.push(format!(
                "{at}: `CLA_GUARD` needs every checkout to have `{DEFAULT_BRANCH_REF}`; {file}:{checkout} has not"
            ));
        }
    }
    if let (Some(trigger), Some(runner)) = (stranger, self_hosted) {
        errors.push(format!(
            "{runner}: a runner of ours (vps2 or Celesto) on a workflow a stranger can start ({trigger}); use a GitHub-hosted runner"
        ));
    }
    errors
}

/// A `GITHUB_TOKEN` permission level, lowest first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Level {
    None,
    Read,
    Write,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::None => "none",
            Level::Read => "read",
            Level::Write => "write",
        }
    }
}

fn level(value: &str) -> Level {
    match value.trim().trim_matches(['"', '\'']) {
        "write" => Level::Write,
        "read" => Level::Read,
        _ => Level::None,
    }
}

/// One job of a workflow: its name, the permissions it declares (scope, level; `None` when it has no
/// `permissions:` of its own) and the local workflow it calls.
struct Job {
    name: String,
    line: usize,
    permissions: Option<Vec<(String, Level)>>,
    uses: Option<String>,
}

/// A workflow as the permission check reads it: the workflow-level `permissions:` (the default of every job that
/// has none), its jobs, and the permission forms it could not read.
struct Workflow {
    default: Option<Vec<(String, Level)>>,
    jobs: Vec<Job>,
    errors: Vec<String>,
}

impl Workflow {
    /// What a job is given: its own block, else the workflow's, else nothing.
    fn effective<'a>(&'a self, job: &'a Job) -> &'a [(String, Level)] {
        job.permissions
            .as_deref()
            .or(self.default.as_deref())
            .unwrap_or(&[])
    }
}

/// The start of a `permissions:` value: `Ok(None)` opens a block of scopes on the next lines, `Ok(Some(_))` is a
/// one-line value (`{}`, `write-all`, `read-all`); anything else (a flow map) is refused, so that a scope is never
/// read as missing.
fn permissions_value(value: &str) -> Result<Option<Vec<(String, Level)>>, ()> {
    match value.trim().trim_matches(['"', '\'']) {
        "" => Ok(None),
        "{}" => Ok(Some(Vec::new())),
        "write-all" => Ok(Some(vec![("*".to_string(), Level::Write)])),
        "read-all" => Ok(Some(vec![("*".to_string(), Level::Read)])),
        _ => Err(()),
    }
}

/// The jobs of a workflow in our style: jobs at two spaces, their keys at four, permission scopes at six; the
/// workflow-level `permissions:` at column 0 with its scopes at two.
fn workflow(file: &str, text: &str) -> Workflow {
    let mut wf = Workflow {
        default: None,
        jobs: Vec::new(),
        errors: Vec::new(),
    };
    let mut in_jobs = false;
    // The indent of the scopes of an open `permissions:` block (2 at workflow level, 6 in a job).
    let mut block: Option<usize> = None;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split(" #").next().unwrap_or(raw).trim_end();
        if line.trim_start().starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let body = line.trim_start();
        if block == Some(indent)
            && let Some((scope, value)) = body.split_once(':')
        {
            let scope = (scope.trim().to_string(), level(value));
            let target = if indent == 2 {
                wf.default.get_or_insert_with(Vec::new)
            } else if let Some(job) = wf.jobs.last_mut() {
                job.permissions.get_or_insert_with(Vec::new)
            } else {
                continue;
            };
            target.push(scope);
            continue;
        }
        block = None;
        let unreadable = || {
            format!(
                "{file}:{}: write `permissions` as a block (one scope per line), `{{}}`, `write-all` or `read-all`; workflow-lint cannot read this form",
                n + 1
            )
        };
        if indent == 0 {
            in_jobs = line == "jobs:";
            if let Some(value) = body.strip_prefix("permissions:") {
                match permissions_value(value) {
                    Ok(None) => {
                        block = Some(2);
                        wf.default = Some(Vec::new());
                    }
                    Ok(Some(p)) => wf.default = Some(p),
                    Err(()) => wf.errors.push(unreadable()),
                }
            }
            continue;
        }
        if !in_jobs {
            continue;
        }
        if indent == 2 {
            wf.jobs.push(Job {
                name: body.trim_end_matches(':').to_string(),
                line: n + 1,
                permissions: None,
                uses: None,
            });
            continue;
        }
        let Some(job) = wf.jobs.last_mut() else {
            continue;
        };
        if indent == 4 {
            if let Some(value) = body.strip_prefix("permissions:") {
                match permissions_value(value) {
                    Ok(None) => {
                        block = Some(6);
                        job.permissions = Some(Vec::new());
                    }
                    Ok(Some(p)) => job.permissions = Some(p),
                    Err(()) => wf.errors.push(unreadable()),
                }
            } else if let Some(uses) = body.strip_prefix("uses:") {
                job.uses = Some(uses.trim().trim_matches(['"', '\'']).to_string());
            }
        }
    }
    wf
}

fn granted(permissions: &[(String, Level)], scope: &str) -> Level {
    permissions
        .iter()
        .filter(|(s, _)| s == scope || s == "*")
        .map(|(_, l)| *l)
        .max()
        .unwrap_or(Level::None)
}

/// A job that calls a local reusable workflow must grant every permission the called file's jobs ask for: GitHub
/// checks that ceiling when it loads the workflow, whatever a job's `if:` says, and refuses the whole run otherwise
/// (P1). A job without `permissions:` of its own has the workflow-level block, in the caller and in the called
/// file. `called` reads a workflow by its `uses:` path (`./.github/workflows/x.yml`).
pub(crate) fn reusable_permissions(
    file: &str,
    text: &str,
    called: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let caller = workflow(file, text);
    let mut errors = caller.errors.clone();
    for job in &caller.jobs {
        let Some(path) = job.uses.as_deref().filter(|u| u.starts_with("./")) else {
            continue;
        };
        let Some(text) = called(path) else {
            errors.push(format!(
                "{file}:{}: job `{}` calls {path}, which does not exist",
                job.line, job.name
            ));
            continue;
        };
        let callee = workflow(path, &text);
        errors.extend(callee.errors.iter().cloned());
        let grant = caller.effective(job);
        for inner in &callee.jobs {
            for (scope, wanted) in callee.effective(inner) {
                if *wanted > granted(grant, scope) {
                    errors.push(format!(
                        "{file}:{}: job `{}` calls {path}, whose job `{}` asks for `{scope}: {}`, more than the call grants; GitHub refuses the run",
                        job.line, job.name, inner.name, wanted.name()
                    ));
                }
            }
        }
    }
    errors
}

/// The whole value of a `runs-on:` key: the rest of its line, and when that is empty (the block forms: a list of
/// labels, or `group:` / `labels:`) every following line indented deeper than the key, joined by spaces.
fn runs_on(value: &str, rest: &[&str], indent: usize) -> String {
    let mut out = value.trim().to_owned();
    if out.is_empty() {
        for line in rest {
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if line.len() - trimmed.len() <= indent {
                break;
            }
            out.push(' ');
            out.push_str(trimmed.trim_start_matches("- "));
        }
    }
    out
}

/// Whether a line names trigger `t` as a key (`t:`) or in a list (`on: [a, t]`).
fn trigger_named(line: &str, t: &str) -> bool {
    let bare = line.trim_start_matches("- ");
    bare.starts_with(&format!("{t}:"))
        || bare == t
        || (line.starts_with("on:")
            && line
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|w| w == t))
}

/// `$/.github/actions/<name>`: an action of this repository at the workflow's own commit, as zizmor asks for it. Only
/// composite actions: the checks of a called workflow (`reusable_permissions`) follow `./` paths and would miss a `$/`.
fn own_action(uses: &str) -> bool {
    uses.strip_prefix("$/.github/actions/").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// `owner/repo@<40 hex>` or `docker://image@sha256:<64 hex>`.
fn pinned(uses: &str) -> bool {
    if let Some(image) = uses.strip_prefix("docker://") {
        return image
            .rsplit_once("@sha256:")
            .is_some_and(|(_, d)| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    uses.rsplit_once('@')
        .is_some_and(|(_, r)| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A GitHub account. The check matches the id: GitHub frees a login after a rename, so a login can pass to someone
/// else, an id never does. The login, in lower case, is for messages only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    /// The account's numeric id.
    pub(crate) id: u64,
    /// The account's login, in lower case.
    pub(crate) login: String,
}

impl Account {
    /// An account with its login in lower case.
    pub(crate) fn new(id: u64, login: &str) -> Self {
        Self {
            id,
            login: login.to_ascii_lowercase(),
        }
    }
}

/// One commit of a PR, as the API's `pulls/{n}/commits` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Commit {
    /// The commit's id.
    pub(crate) sha: String,
    /// The author's account; `None` when the author email is linked to no account.
    pub(crate) author: Option<Account>,
    /// The committer's account; `None` when the committer email is linked to no account.
    pub(crate) committer: Option<Account>,
    /// One entry per `Co-authored-by` trailer: the account of an `<id>+<login>@users.noreply.github.com` address,
    /// `None` for any other address (it cannot be matched to a signature).
    pub(crate) co_authors: Vec<Option<Account>>,
}

/// GitHub's committer of web merges and squashes (`users/web-flow`): it authors nothing.
const WEB_FLOW_ID: u64 = 19_864_447;

/// GitHub caps `pulls/{n}/commits` at 250 commits; past that the check cannot see every commit.
pub(crate) const MAX_PR_COMMITS: usize = 250;

/// What the CLA check reads about a PR.
#[derive(Debug)]
pub(crate) struct ClaInput<'a> {
    /// The PR opener (`pulls/{n}.user`): the one account GitHub authenticates; the person pushing cannot choose it,
    /// unlike the commit identities, which follow the commit emails.
    pub(crate) opener: &'a Account,
    /// The PR's commits.
    pub(crate) commits: &'a [Commit],
    /// The PR's commit count (`pulls/{n}.commits`); the commit list must have exactly that many.
    pub(crate) expected: usize,
}

/// The CLA verdict of a PR.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ClaVerdict {
    /// Logins that are not covered: neither signed nor (with an allow-listed opener) on the allow list.
    pub(crate) unsigned: BTreeSet<String>,
    /// Commits with an author, committer or co-author that is no GitHub account: never matched to a signature.
    pub(crate) unlinked: Vec<String>,
    /// Why the commit list cannot be judged (empty, cut at 250, or short of the PR's count); `None` when complete.
    pub(crate) incomplete: Option<String>,
}

impl ClaVerdict {
    /// Whether every identity is covered.
    pub(crate) fn passes(&self) -> bool {
        self.unsigned.is_empty() && self.unlinked.is_empty() && self.incomplete.is_none()
    }

    /// The status description (GitHub caps it at 140 characters).
    pub(crate) fn description(&self) -> String {
        let text = if let Some(why) = &self.incomplete {
            why.clone()
        } else if self.passes() {
            "the PR opener and every commit author, committer and co-author have signed the CLA or are allowed"
                .to_owned()
        } else if self.unlinked.is_empty() {
            let who: Vec<&str> = self.unsigned.iter().map(String::as_str).collect();
            format!(
                "not signed: {} (comment the sentence in CONTRIBUTING.md)",
                who.join(", ")
            )
        } else {
            format!(
                "{} commit(s) with an author, committer or co-author that is no GitHub account",
                self.unlinked.len()
            )
        };
        text.chars().take(140).collect()
    }
}

/// The account ids of the allow list: one line `<login> <id> <YYYY-MM-DD> <reason>` per account, `#` starts a
/// comment. A line without the id, the date or the reason is an error, so the record is kept.
pub(crate) fn parse_allow_list(text: &str) -> Result<BTreeSet<u64>, String> {
    let mut out = BTreeSet::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let id = words.get(1).and_then(|w| w.parse::<u64>().ok());
        match (id, words.get(2)) {
            (Some(id), Some(date)) if is_date(date) && words.len() > 3 => {
                out.insert(id);
            }
            _ => {
                return Err(format!(
                    "line {}: `<login> <id> <YYYY-MM-DD> <reason>` expected",
                    n + 1
                ));
            }
        }
    }
    Ok(out)
}

/// The verdict over a PR. Every identity must be covered: the opener, each commit's author
/// and committer (GitHub's `web-flow` committer aside) and each `Co-authored-by`. An account is covered when its id
/// has signed (individually or under a corporate CLA). The allow list covers an account only when the opener is on
/// it too: commit identities follow the commit emails, which anyone can set to an allowed person's noreply address,
/// but the opener is authenticated, so an allowed opener vouches for the commits of their own PR.
pub(crate) fn cla_verdict(
    input: &ClaInput<'_>,
    signed: &BTreeSet<u64>,
    allow: &BTreeSet<u64>,
) -> ClaVerdict {
    let incomplete = if input.commits.is_empty() {
        Some("the PR has no commits to check".to_owned())
    } else if input.expected > MAX_PR_COMMITS {
        Some(format!(
            "{} commits: the CLA check reads at most {MAX_PR_COMMITS}; squash or split the PR",
            input.expected
        ))
    } else if input.commits.len() != input.expected {
        Some(format!(
            "read {} of the PR's {} commits; comment `recheck cla`",
            input.commits.len(),
            input.expected
        ))
    } else {
        None
    };
    let allowed_opener = allow.contains(&input.opener.id);
    let covered = |a: &Account| signed.contains(&a.id) || (allowed_opener && allow.contains(&a.id));
    let mut unsigned = BTreeSet::new();
    let mut unlinked = Vec::new();
    if !covered(input.opener) {
        unsigned.insert(input.opener.login.clone());
    }
    for c in input.commits {
        let mut who = vec![c.author.as_ref()];
        if c.committer.as_ref().is_none_or(|a| a.id != WEB_FLOW_ID) {
            who.push(c.committer.as_ref());
        }
        who.extend(c.co_authors.iter().map(Option::as_ref));
        let mut linked = true;
        for account in who {
            match account {
                None => linked = false,
                Some(a) if !covered(a) => {
                    unsigned.insert(a.login.clone());
                }
                Some(_) => {}
            }
        }
        if !linked {
            unlinked.push(c.sha.clone());
        }
    }
    ClaVerdict {
        unsigned,
        unlinked,
        incomplete,
    }
}

/// The co-authors of a commit message: one entry per `Co-authored-by: Name <email>` trailer, the account when the
/// email is a GitHub noreply address with an id (`<id>+<login>@users.noreply.github.com`), else `None`. The older
/// `<login>@users.noreply.github.com` form carries no id, so it cannot be matched either.
pub(crate) fn co_authors(message: &str) -> Vec<Option<Account>> {
    message
        .lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once(':')?;
            if !key.trim().eq_ignore_ascii_case("co-authored-by") {
                return None;
            }
            let email = value
                .rsplit_once('<')
                .and_then(|(_, e)| e.split_once('>'))
                .map_or("", |(e, _)| e.trim());
            let account = email
                .to_ascii_lowercase()
                .strip_suffix("@users.noreply.github.com")
                .and_then(|local| {
                    let (id, login) = local.split_once('+')?;
                    let id = id.parse::<u64>().ok()?;
                    (!login.is_empty()).then(|| Account::new(id, login))
                });
            Some(account)
        })
        .collect()
}

/// Reads the API's `pulls/{n}/commits` JSON (one page or `--paginate --slurp` pages).
pub(crate) fn parse_commits(json: &str) -> Result<Vec<Commit>, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("commits JSON: {e}"))?;
    let mut items = Vec::new();
    flatten(&value, &mut items);
    items
        .into_iter()
        .map(|c| {
            let sha = c
                .get("sha")
                .and_then(serde_json::Value::as_str)
                .ok_or("a commit without `sha`")?;
            let message = c
                .pointer("/commit/message")
                .and_then(serde_json::Value::as_str)
                .ok_or("a commit without `commit.message`")?;
            Ok(Commit {
                sha: sha.to_owned(),
                author: c.get("author").and_then(account),
                committer: c.get("committer").and_then(account),
                co_authors: co_authors(message),
            })
        })
        .collect()
}

/// The account of an API user object (`{"login": .., "id": ..}`); `None` for `null` or an object without both.
pub(crate) fn account(user: &serde_json::Value) -> Option<Account> {
    let id = user.get("id")?.as_u64()?;
    let login = user.get("login")?.as_str()?;
    Some(Account::new(id, login))
}

fn flatten<'a>(v: &'a serde_json::Value, out: &mut Vec<&'a serde_json::Value>) {
    match v {
        serde_json::Value::Array(items) => items.iter().for_each(|i| flatten(i, out)),
        other => out.push(other),
    }
}

/// The signed account ids of the `cla-signatures` branch's `signed.json`: `{"individual": [{"login", "id"}..],
/// "corporate": {company: [{"login", "id"}..]}}`. An entry without a numeric id is an error: a login alone could
/// have passed to another person.
pub(crate) fn parse_signed(json: &str) -> Result<BTreeSet<u64>, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("signed.json: {e}"))?;
    let mut out = BTreeSet::new();
    let mut add = |list: &serde_json::Value| -> Result<(), String> {
        for entry in list
            .as_array()
            .ok_or("signed.json: a list of accounts expected")?
        {
            let a = account(entry)
                .ok_or("signed.json: an account must be {\"login\": string, \"id\": number}")?;
            out.insert(a.id);
        }
        Ok(())
    };
    if let Some(list) = value.get("individual") {
        add(list)?;
    }
    if let Some(companies) = value
        .get("corporate")
        .and_then(serde_json::Value::as_object)
    {
        for list in companies.values() {
            add(list)?;
        }
    }
    Ok(out)
}

/// The advisory ignores of `deny.toml`: each is a table `{ id = "...", reason = "... look again
/// YYYY-MM-DD" }`; a bare id, a reason without the date or a date before `today` (YYYY-MM-DD) fails.
pub(crate) fn deny_ignores(text: &str, today: &str) -> Vec<String> {
    let value: toml::Table = match text.parse() {
        Ok(v) => v,
        Err(e) => return vec![format!("deny.toml: {e}")],
    };
    let ignores = value
        .get("advisories")
        .and_then(|a| a.get("ignore"))
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut errors = Vec::new();
    for entry in &ignores {
        let id = entry.get("id").and_then(toml::Value::as_str);
        let reason = entry
            .get("reason")
            .and_then(toml::Value::as_str)
            .unwrap_or_default();
        let Some(id) = id else {
            errors.push(format!(
                "deny.toml: ignore `{}` needs `{{ id, reason }}` with a look-again date",
                entry.as_str().unwrap_or("?")
            ));
            continue;
        };
        match reason
            .split("look again ")
            .nth(1)
            .map(|r| r.get(..10).unwrap_or(r))
        {
            Some(date) if is_date(date) && date >= today => {}
            Some(date) if is_date(date) => {
                errors.push(format!(
                    "deny.toml: ignore {id}: its look-again date {date} has passed"
                ));
            }
            _ => errors.push(format!(
                "deny.toml: ignore {id}: the reason needs `look again YYYY-MM-DD`"
            )),
        }
    }
    errors
}

fn is_date(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// Today's UTC date as YYYY-MM-DD (days to civil date, H. Hinnant's algorithm).
pub(crate) fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let z = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
