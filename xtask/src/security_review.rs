// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask security-review`: a PR that changes a security-sensitive path (`.github/security-paths`) needs a
//! Fable or Opus diff review of its current head before `gates-ready` passes. The rules here are pure; the workflow
//! hands in the paths file of the base branch, the changed paths and the PR's comments and reviews.

/// Repository permissions whose record counts (`repos/{repo}/collaborators/{user}/permission`): people who can
/// write, never a read or triage collaborator, never a stranger on a public repository (6). The legacy `.permission`
/// field the workflow reads never says `maintain` (a maintainer reads as `write`, a triager as `read`); `maintain`
/// stays listed so that reading `.role_name` instead would need no change here.
const TRUSTED: [&str; 3] = ["admin", "maintain", "write"];

/// The lines that name the reviewer, one of them alone on its line in a passing record. Each starts a record of
/// either reviewer; the newest record that names the head decides, whichever reviewer wrote it.
pub(crate) const REVIEWER_LINES: [&str; 2] = ["Reviewed-by: Fable", "Reviewed-by: Opus"];

/// The verdict words; the full head commit follows them on the same line.
pub(crate) const VERDICT: &str = "diff review passed";

/// The patterns of a paths file: one glob a line, `#` comments and blank lines skipped.
pub(crate) fn parse_patterns(text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('!') || line.starts_with('/') || line.contains('\\') {
            return Err(format!(
                "security-paths line {}: `{line}`: no negation, leading `/` or backslash",
                n + 1
            ));
        }
        out.push(line.trim_end_matches('/').to_owned());
    }
    if out.is_empty() {
        return Err(
            "security-paths: no pattern (an empty list would let every PR through)".to_owned(),
        );
    }
    Ok(out)
}

/// Whether `path` (repository-relative, `/`-separated) is covered by `pattern`: the pattern matches the path or one
/// of its parent folders. `**` is any number of segments, `*` any run of characters inside one segment, `?` one;
/// ASCII case is ignored (`AuthGuard.svelte` is covered by `*auth*`).
pub(crate) fn covers(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let segs: Vec<&str> = path.split('/').collect();
    (1..=segs.len()).any(|end| match_segments(&pat, segs.get(..end).unwrap_or_default()))
}

fn match_segments(pat: &[&str], segs: &[&str]) -> bool {
    match pat.split_first() {
        None => segs.is_empty(),
        Some((&"**", rest)) => {
            (0..=segs.len()).any(|i| match_segments(rest, segs.get(i..).unwrap_or_default()))
        }
        Some((p, rest)) => segs.split_first().is_some_and(|(s, srest)| {
            match_one(p.as_bytes(), s.as_bytes()) && match_segments(rest, srest)
        }),
    }
}

fn match_one(p: &[u8], s: &[u8]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => {
            (0..=s.len()).any(|i| match_one(rest, s.get(i..).unwrap_or_default()))
        }
        Some((b'?', rest)) => s
            .split_first()
            .is_some_and(|(_, srest)| match_one(rest, srest)),
        Some((c, rest)) => s
            .split_first()
            .is_some_and(|(sc, srest)| sc.eq_ignore_ascii_case(c) && match_one(rest, srest)),
    }
}

/// The changed paths that a pattern covers, each once, in the order given.
pub(crate) fn sensitive<'a>(patterns: &[String], changed: &[&'a str]) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for p in changed {
        if !out.contains(p) && patterns.iter().any(|g| covers(g, p)) {
            out.push(p);
        }
    }
    out
}

/// One PR comment or review, as the workflow writes it (one JSON object a line).
#[derive(Debug, serde::Deserialize)]
pub(crate) struct Record {
    /// The text.
    #[serde(default)]
    pub(crate) body: Option<String>,
    /// The author's login, for the log line.
    #[serde(default)]
    pub(crate) user: String,
    /// The author's permission on the repository, as the API answered it (empty when the call failed).
    #[serde(default)]
    pub(crate) permission: String,
    /// When it was posted (`created_at` of a comment, `submitted_at` of a review), RFC 3339 in UTC.
    #[serde(default)]
    pub(crate) at: String,
}

/// The records of a JSON-lines file.
pub(crate) fn parse_records(text: &str) -> Result<Vec<Record>, String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(n, l)| serde_json::from_str(l).map_err(|e| format!("evidence line {}: {e}", n + 1)))
        .collect()
}

/// Whether `token` is the whole commit `head` (any case): never a prefix, which a vanity search could match on a
/// later, unreviewed commit.
fn is_head(token: &str, head: &str) -> bool {
    !head.is_empty() && token.eq_ignore_ascii_case(head)
}

/// Whether `body` is a review record about `head`, passed or not: a line starting with one of [`REVIEWER_LINES`]
/// and the full head commit somewhere in it.
pub(crate) fn names_head(body: &str, head: &str) -> bool {
    body.lines()
        .any(|l| REVIEWER_LINES.iter().any(|r| l.trim().starts_with(r)))
        && body
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| is_head(t, head))
}

/// The first line of `body` that is exactly one of [`REVIEWER_LINES`], trimmed.
pub(crate) fn reviewer_line(body: &str) -> Option<&str> {
    body.lines()
        .map(str::trim)
        .find(|l| REVIEWER_LINES.contains(l))
}

/// Whether `body` is a passed diff review of `head`: a line that is exactly one of [`REVIEWER_LINES`], and a line that
/// is, trimmed and in any case, `diff review passed at <head>` or `diff review passed (<head>)`, with an optional
/// final `.`.
pub(crate) fn passes(body: &str, head: &str) -> bool {
    let reviewer = reviewer_line(body).is_some();
    let verdict = body.lines().any(|l| {
        let line = l.trim().trim_end_matches('.').to_ascii_lowercase();
        line.strip_prefix(VERDICT).is_some_and(|rest| {
            let sha = match rest.strip_prefix(" at ") {
                Some(sha) => sha,
                None => rest
                    .strip_prefix(" (")
                    .and_then(|r| r.strip_suffix(')'))
                    .unwrap_or_default(),
            };
            is_head(sha, head)
        })
    });
    reviewer && verdict
}

/// The record that decides `head`: the newest trusted record that names it (a later changes-requested on the same
/// head revokes an earlier pass), returned only when it passes. Ties in time go to the later record in the file
/// (the workflow writes them oldest first).
pub(crate) fn approval<'a>(records: &'a [Record], head: &str) -> Option<&'a Record> {
    records
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            TRUSTED.contains(&r.permission.as_str())
                && r.body.as_deref().is_some_and(|b| names_head(b, head))
        })
        .max_by(|(i, a), (j, b)| a.at.cmp(&b.at).then(i.cmp(j)))
        .map(|(_, r)| r)
        .filter(|r| r.body.as_deref().is_some_and(|b| passes(b, head)))
}

/// Whether a trusted record names `head` at all, passed or not. When one does, it decides alone: a review carried
/// over from an earlier commit never overrides a record of the head itself (a re-check that requested changes).
pub(crate) fn head_has_record(records: &[Record], head: &str) -> bool {
    records.iter().any(|r| {
        TRUSTED.contains(&r.permission.as_str())
            && r.body.as_deref().is_some_and(|b| names_head(b, head))
    })
}

/// The commits a trusted record passed, each one whose own newest record is still a pass ([`approval`]), newest
/// record first, each once: the reviews a head may carry over (`review_carry`).
pub(crate) fn passed_commits(records: &[Record]) -> Vec<String> {
    let mut trusted: Vec<(usize, &Record)> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| TRUSTED.contains(&r.permission.as_str()))
        .collect();
    trusted.sort_by(|(i, a), (j, b)| b.at.cmp(&a.at).then(j.cmp(i)));
    let mut out: Vec<String> = Vec::new();
    for (_, r) in trusted {
        let Some(body) = r.body.as_deref() else {
            continue;
        };
        for token in body.split(|c: char| !c.is_ascii_alphanumeric()) {
            let sha = token.to_ascii_lowercase();
            if sha.len() == 40
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
                && !out.contains(&sha)
                && approval(records, &sha).is_some()
            {
                out.push(sha);
            }
        }
    }
    out
}

/// The carry-over decision (`review_carry`): the reviewed commit whose pass covers `head`, and the lines to print.
/// `walk(reviewed)` answers which commits `head` is clean merges of the base away from `reviewed` (newest first, the
/// head included, `reviewed` not), `None` when it is not, `Err` when git cannot tell.
///
/// - A trusted record of the head itself decides alone: nothing is carried.
/// - Candidates are the live passes ([`passed_commits`]), newest record first; the first that carries wins.
/// - A commit on the walk with a trusted review record whose newest one is not a pass (a re-check of a merge that
///   requested changes) stops the carry from that candidate.
/// - A git error is a warning and that candidate is not carried; the next one is still tried.
pub(crate) fn carry<F>(records: &[Record], head: &str, mut walk: F) -> (Option<String>, Vec<String>)
where
    F: FnMut(&str) -> Result<Option<Vec<String>>, String>,
{
    let mut notes = Vec::new();
    if head_has_record(records, head) {
        notes.push(format!(
            "security-review: {head} has its own review record, and that decides: nothing is carried over"
        ));
        return (None, notes);
    }
    for reviewed in passed_commits(records) {
        match walk(&reviewed) {
            Ok(Some(commits)) => {
                let revoked = commits
                    .iter()
                    .find(|c| head_has_record(records, c) && approval(records, c).is_none());
                if let Some(c) = revoked {
                    notes.push(format!(
                        "security-review: the review of {reviewed} does not carry over to {head}: the merge {c} on \
                         the way has a review record that is not a pass"
                    ));
                    continue;
                }
                notes.push(format!(
                    "security-review: ok, the diff review of {reviewed} carries over to {head} (only clean \
                     merges of the base since)"
                ));
                return (Some(reviewed), notes);
            }
            Ok(None) => notes.push(format!(
                "security-review: the review of {reviewed} does not carry over to {head} (not only clean merges of \
                 the base since)"
            )),
            Err(e) => notes.push(format!(
                "::warning::security-review: the review of {reviewed} does not carry over to {head}: git cannot \
                 tell ({e})"
            )),
        }
    }
    (None, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "6fe4896a1b2c3d4e5f60718293a4b5c6d7e8f901";
    const PASS: &str =
        "Reviewed-by: Fable\nDiff review passed at 6fe4896a1b2c3d4e5f60718293a4b5c6d7e8f901";

    fn pats(text: &str) -> Vec<String> {
        parse_patterns(text).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn rec(body: &str, permission: &str, at: &str) -> Record {
        Record {
            body: Some(body.to_owned()),
            user: "someone".to_owned(),
            permission: permission.to_owned(),
            at: at.to_owned(),
        }
    }

    #[test]
    fn globs_cover_files_and_folders() {
        assert!(covers(".github/workflows", ".github/workflows/ci.yml"));
        assert!(covers(
            "**/migrations",
            "crates/store/migrations/0001_init.sql"
        ));
        assert!(covers(
            "crates/*/migrations",
            "crates/store/migrations/0001_init.sql"
        ));
        assert!(covers(
            "crates/**/*secret*",
            "crates/platformd/src/catalog/secrets/mod.rs"
        ));
        assert!(covers(
            "crates/**/*secret*",
            "crates/krishiv-platform-secrets/src/lib.rs"
        ));
        assert!(covers("deny.toml", "deny.toml"));
        assert!(covers("a/?.rs", "a/x.rs"));
        assert!(!covers("a/?.rs", "a/xy.rs"));
        assert!(!covers("deny.toml", "crates/x/deny.toml"));
        assert!(!covers(
            "crates/*/migrations",
            "crates/a/b/migrations/x.sql"
        ));
        assert!(!covers(
            "crates/**/*secret*",
            "crates/platformd/src/catalog/mod.rs"
        ));
        assert!(!covers(".github/workflows", ".github/CODEOWNERS"));
    }

    #[test]
    fn globs_ignore_ascii_case() {
        assert!(covers(
            "ui/**/*auth*",
            "ui/apps/console/src/lib/components/AuthGuard.svelte"
        ));
        assert!(covers(
            "crates/**/*KEY*",
            "crates/platformd/src/api_keys.rs"
        ));
        assert!(!covers("crates/**/*auth*", "crates/platformd/src/main.rs"));
    }

    #[test]
    fn patterns_refuse_negation_and_an_empty_list() {
        assert_eq!(
            pats("# c\n\n.github/workflows/\n deny.toml \n"),
            [".github/workflows", "deny.toml"]
        );
        assert!(parse_patterns("!crates/x").is_err());
        assert!(parse_patterns("/deny.toml").is_err());
        assert!(parse_patterns("# only comments\n\n").is_err());
    }

    #[test]
    fn sensitive_lists_each_covered_path_once() {
        let p = pats(".github/workflows\n**/migrations\n");
        let changed = [
            "crates/platformd/src/main.rs",
            ".github/workflows/ci.yml",
            "crates/store/migrations/0002.sql",
            ".github/workflows/ci.yml",
        ];
        assert_eq!(
            sensitive(&p, &changed),
            [
                ".github/workflows/ci.yml",
                "crates/store/migrations/0002.sql"
            ]
        );
        assert!(sensitive(&p, &["README.md"]).is_empty());
    }

    #[test]
    fn the_repository_list_covers_every_area_the_owner_named() {
        let text =
            std::fs::read_to_string(crate::files::test_root().join(".github/security-paths"))
                .unwrap_or_else(|e| unreachable!("{e}"));
        let p = pats(&text);
        for path in [
            // The check's own machinery.
            "xtask/src/main.rs",
            "xtask/src/security_review.rs",
            "xtask/Cargo.toml",
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "rust-toolchain.toml",
            "crates/platformd/build.rs",
            ".github/security-paths",
            ".github/CODEOWNERS",
            // CI and release.
            ".github/workflows/release.yml",
            ".github/actions/setup/action.yml",
            ".github/scripts/cla.sh",
            ".github/semgrep/rules.sha256",
            // Sign-in and identity, by any ordinary name (finding 2).
            "crates/platformd/src/identity/sign_in.rs",
            "crates/platformd/src/identity_provider.rs",
            "crates/platformd/src/authn/mod.rs",
            "crates/platformd/src/authentication.rs",
            "crates/platformd/src/auth_middleware.rs",
            "crates/platformd/src/auth/oidc.rs",
            "crates/platformd/src/login.rs",
            "crates/platformd/src/signin.rs",
            "crates/platformd/src/jwt.rs",
            "crates/platformd/src/credentials.rs",
            "crates/platformd/src/cookies.rs",
            "crates/platformd/src/csrf.rs",
            "crates/platformd/src/cors.rs",
            "crates/platformd/src/saml.rs",
            "crates/platformd/src/mfa/totp.rs",
            "crates/platformd/src/sessions.rs",
            "ui/apps/console/src/lib/components/AuthGuard.svelte",
            "ui/apps/console/src/routes/login/+page.svelte",
            "ui/apps/console/src/lib/api/session.ts",
            "ui/apps/console/src/hooks.server.ts",
            // Access.
            "crates/krishiv-platform-access/src/lib.rs",
            "crates/platformd/src/grants.rs",
            "crates/platformd/src/rbac.rs",
            "crates/platformd/src/roles.rs",
            "crates/platformd/src/policy.rs",
            "crates/platformd/src/acl.rs",
            "crates/platformd/src/iam.rs",
            // Tenancy.
            "crates/krishiv-platform-tenancy/src/lib.rs",
            "crates/krishiv-platform-store/src/tenancy.rs",
            // Secrets, keys and crypto.
            "crates/platformd/src/secrets/store.rs",
            "crates/platformd/src/keys/rotate.rs",
            "crates/platformd/src/api_keys.rs",
            "crates/platformd/src/key_store.rs",
            "crates/platformd/src/crypto.rs",
            "crates/platformd/src/signing.rs",
            // Fable review cc78ed6, finding 1: the names still missed, and the console's full set.
            "crates/platformd/src/sso.rs",
            "crates/platformd/src/server/ldap.rs",
            "crates/platformd/src/admin/impersonate.rs",
            "crates/platformd/src/org/members.rs",
            "crates/platformd/src/org/invite.rs",
            "crates/platformd/src/organizations.rs",
            "ui/apps/console/src/routes/settings/secrets/+page.svelte",
            "ui/apps/console/src/lib/components/api_keys.svelte",
            "ui/apps/console/src/routes/settings/sso/+page.svelte",
            "ui/apps/console/src/routes/org/members/+page.svelte",
            "ui/apps/console/src/routes/settings/roles/+page.svelte",
            "ui/apps/console/src/routes/+layout.server.ts",
            "ui/apps/console/src/routes/w/[ws]/+page.server.ts",
            "ui/apps/console/src/routes/api/upload/+server.ts",
            "ui/apps/console/src/lib/api/parse_error.ts",
            "ui/apps/console/package.json",
            "ui/package.json",
            "ui/pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "package.json",
            "ui/apps/console/svelte.config.js",
            "pnpm-workspace.yaml",
            "ui/pnpm-workspace.yaml",
            ".pnpmfile.cjs",
            "ui/.pnpmfile.cjs",
            "patches/esbuild@0.24.0.patch",
            "ui/patches/esbuild@0.24.0.patch",
            "renovate.json",
            ".claude/settings.json",
            // Migrations.
            "crates/krishiv-platform-store/migrations/0001_init.sql",
            // The store and its controls.
            "crates/krishiv-platform-store/src/store.rs",
            "crates/krishiv-platform-store/src/migrate.rs",
            "crates/krishiv-platform-store/src/install.rs",
            "crates/krishiv-platform-store/tests/catalog_check.rs",
            "crates/krishiv-platform-store/tests/call_sites.rs",
            "crates/krishiv-platform-store/tests/migration_files.rs",
            "crates/krishiv-platform-testkit/src/catalog.rs",
            ".sqlx/query-6ff55db6e24d6ebf2b8ec7ff8679aebabffc16e8541399e1ceac1f64d29e4d9d.json",
            // Sandboxes and egress.
            "crates/platformd/src/sandbox/task.rs",
            "crates/platformd/src/egress.rs",
            // Parsers of outside input.
            "crates/platformd/src/catalog/parser.rs",
            "crates/platformd/src/webhooks/stripe.rs",
        ] {
            assert!(!sensitive(&p, &[path]).is_empty(), "{path} is not covered");
        }
        for path in [
            "README.md",
            "crates/platformd/src/main.rs",
            "changelog.d/x.md",
            "docs/guide.md",
        ] {
            assert!(
                sensitive(&p, &[path]).is_empty(),
                "{path} should not be covered"
            );
        }
    }

    #[test]
    fn a_passed_review_names_fable_and_the_full_head() {
        assert!(passes(
            &format!("Fable diff review of #4.\n\n{PASS}.\n"),
            HEAD
        ));
        assert!(passes(
            &format!("Reviewed-by: Fable\n  DIFF REVIEW PASSED ({HEAD})  "),
            HEAD
        ));
        // A prefix, however long, is not the head (finding 3).
        assert!(!passes(
            "Reviewed-by: Fable\nDiff review passed at 6fe4896.",
            HEAD
        ));
        assert!(!passes(
            &format!("Reviewed-by: Fable\nDiff review passed at {}", &HEAD[..39]),
            HEAD
        ));
        assert!(!passes(
            &format!("Reviewed-by: Fable\nDiff review passed at {HEAD}0"),
            HEAD
        ));
        // Another commit, a missing reviewer line, a reviewer named inside a sentence.
        assert!(!passes(
            "Reviewed-by: Fable\nDiff review passed at 1234567a1b2c3d4e5f60718293a4b5c6d7e8f901",
            HEAD
        ));
        assert!(!passes(&format!("Diff review passed at {HEAD}"), HEAD));
        assert!(!passes(
            &format!("not Reviewed-by: Fable\nDiff review passed at {HEAD}"),
            HEAD
        ));
        // The verdict line is the whole line (nit): no question, no head on another line.
        assert!(!passes(
            &format!("Reviewed-by: Fable\nDiff review passed? No: changes requested at {HEAD}"),
            HEAD
        ));
        assert!(!passes(
            &format!("Reviewed-by: Fable\nDiff review passed.\nHead {HEAD}."),
            HEAD
        ));
        assert!(!passes(
            &format!("Reviewed-by: Fable (changes requested)\nhead {HEAD}"),
            HEAD
        ));
    }

    #[test]
    fn only_people_who_can_write_count() {
        for perm in ["read", "triage", "none", ""] {
            assert!(
                approval(&[rec(PASS, perm, "2026-11-28T10:00:00Z")], HEAD).is_none(),
                "{perm}"
            );
        }
        for perm in ["admin", "maintain", "write"] {
            assert!(
                approval(&[rec(PASS, perm, "2026-11-28T10:00:00Z")], HEAD).is_some(),
                "{perm}"
            );
        }
        let empty = Record {
            body: None,
            user: String::new(),
            permission: "admin".to_owned(),
            at: String::new(),
        };
        assert!(approval(&[empty], HEAD).is_none());
    }

    #[test]
    fn the_newest_review_record_of_the_head_decides() {
        let changes =
            format!("Reviewed-by: Fable (changes requested)\nRe-check of {HEAD}: P1 found.");
        // A pass, then changes requested on the same head: refused (finding 7).
        let records = [
            rec(PASS, "write", "2026-11-28T10:00:00Z"),
            rec(&changes, "write", "2026-11-28T11:00:00Z"),
        ];
        assert!(approval(&records, HEAD).is_none());
        // Changes requested, then a pass: passes. A later untrusted or unrelated comment changes nothing.
        let records = [
            rec(&changes, "write", "2026-11-28T10:00:00Z"),
            rec(PASS, "admin", "2026-11-28T11:00:00Z"),
            rec(&changes, "read", "2026-11-28T12:00:00Z"),
            rec("lgtm", "admin", "2026-11-28T13:00:00Z"),
        ];
        assert_eq!(
            approval(&records, HEAD).map(|r| r.permission.as_str()),
            Some("admin")
        );
        // The same time: the later record in the file decides.
        let records = [
            rec(PASS, "write", "2026-11-28T10:00:00Z"),
            rec(&changes, "write", "2026-11-28T10:00:00Z"),
        ];
        assert!(approval(&records, HEAD).is_none());
    }

    #[test]
    fn an_opus_record_counts_like_a_fable_one() {
        // An Opus diff review passes the gate too.
        let opus_pass = format!("Reviewed-by: Opus\nDiff review passed at {HEAD}");
        assert!(passes(&opus_pass, HEAD));
        assert!(names_head(&opus_pass, HEAD));
        assert!(passes(
            &format!("Reviewed-by: Opus\n  DIFF REVIEW PASSED ({HEAD}).  "),
            HEAD
        ));
        // Other names, or Opus inside a sentence or with words after it, are not a reviewer line.
        for body in [
            format!("Reviewed-by: Sonnet\nDiff review passed at {HEAD}"),
            format!("Reviewed-by: Opus (changes requested)\nDiff review passed at {HEAD}"),
            format!("not Reviewed-by: Opus\nDiff review passed at {HEAD}"),
        ] {
            assert!(!passes(&body, HEAD), "{body}");
        }
        assert!(!names_head(
            &format!("Reviewed-by: Sonnet\nDiff review passed at {HEAD}"),
            HEAD
        ));
        // The newest record decides across reviewers: Opus changes requested revokes a Fable pass, and an Opus
        // pass after Fable changes requested passes.
        let opus_changes =
            format!("Reviewed-by: Opus (changes requested)\nRe-check of {HEAD}: P1.");
        let records = [
            rec(PASS, "write", "2026-12-11T10:00:00Z"),
            rec(&opus_changes, "write", "2026-12-11T11:00:00Z"),
        ];
        assert!(approval(&records, HEAD).is_none());
        let fable_changes = format!("Reviewed-by: Fable (changes requested)\n{HEAD}");
        let records = [
            rec(&fable_changes, "write", "2026-12-11T10:00:00Z"),
            rec(&opus_pass, "admin", "2026-12-11T11:00:00Z"),
        ];
        assert_eq!(
            approval(&records, HEAD).map(|r| r.permission.as_str()),
            Some("admin")
        );
        // An untrusted Opus pass counts for nothing.
        assert!(approval(&[rec(&opus_pass, "read", "2026-12-11T12:00:00Z")], HEAD).is_none());
    }

    #[test]
    fn records_parse_from_json_lines() {
        let text = "{\"body\":\"x\",\"user\":\"a\",\"permission\":\"admin\",\"at\":\"2026-11-28T10:00:00Z\"}\n\n\
                    {\"body\":null,\"user\":\"b\",\"permission\":\"\",\"at\":null}\n";
        assert!(parse_records(text).is_err(), "a null time is not a string");
        let text = "{\"body\":\"x\",\"user\":\"a\",\"permission\":\"admin\",\"at\":\"2026-11-28T10:00:00Z\"}\n\n\
                    {\"body\":null,\"user\":\"b\"}\n";
        let r = parse_records(text).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(r.len(), 2);
        assert!(parse_records("{not json}").is_err());
    }

    #[test]
    fn passed_commits_lists_live_passes_newest_first() {
        const OTHER: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9016fe4896";
        let other_pass = format!("Reviewed-by: Fable\nDiff review passed at {OTHER}");
        let other_revoked = format!("Reviewed-by: Fable (changes requested)\nat {OTHER}");
        let records = [
            rec(PASS, "write", "2026-12-05T08:00:00Z"),
            rec(&other_pass, "write", "2026-12-05T09:00:00Z"),
            rec(PASS, "admin", "2026-12-05T07:00:00Z"),
            rec(
                &format!(
                    "Reviewed-by: Fable\nDiff review passed at {}",
                    "f".repeat(40)
                ),
                "read",
                "2026-12-05T10:00:00Z",
            ),
        ];
        assert_eq!(passed_commits(&records), [OTHER, HEAD]);
        let records = [
            rec(PASS, "write", "2026-12-05T08:00:00Z"),
            rec(&other_pass, "write", "2026-12-05T09:00:00Z"),
            rec(&other_revoked, "write", "2026-12-05T09:30:00Z"),
        ];
        assert_eq!(
            passed_commits(&records),
            [HEAD],
            "a revoked pass is not carried"
        );
    }

    #[test]
    fn head_has_record_counts_trusted_records_of_any_verdict() {
        let changes = format!("Reviewed-by: Fable (changes requested)\n{HEAD}");
        assert!(head_has_record(
            &[rec(&changes, "write", "2026-12-05T08:00:00Z")],
            HEAD
        ));
        assert!(head_has_record(
            &[rec(PASS, "admin", "2026-12-05T08:00:00Z")],
            HEAD
        ));
        assert!(!head_has_record(
            &[rec(PASS, "read", "2026-12-05T08:00:00Z")],
            HEAD
        ));
        assert!(!head_has_record(
            &[rec("Diff review passed", "write", "2026-12-05T08:00:00Z")],
            HEAD
        ));
    }

    const R1: &str = "1111111111111111111111111111111111111111";
    const M1: &str = "2222222222222222222222222222222222222222";
    const M2: &str = "3333333333333333333333333333333333333333";

    fn pass_of(sha: &str, at: &str) -> Record {
        rec(
            &format!("Reviewed-by: Fable\nDiff review passed at {sha}"),
            "write",
            at,
        )
    }

    fn changes_of(sha: &str, at: &str) -> Record {
        rec(
            &format!("Reviewed-by: Fable (changes requested)\nat {sha}"),
            "write",
            at,
        )
    }

    #[test]
    fn carry_never_overrides_a_record_of_the_head() {
        let records = [
            pass_of(R1, "2026-12-05T08:00:00Z"),
            changes_of(M2, "2026-12-05T09:00:00Z"),
        ];
        let mut asked = 0;
        let (from, _) = carry(&records, M2, |_| {
            asked += 1;
            Ok(Some(vec![M2.to_owned()]))
        });
        assert_eq!(from, None);
        assert_eq!(asked, 0, "the walk is not even asked");
    }

    #[test]
    fn an_opus_pass_carries_over_a_clean_merge_and_opus_changes_requested_stop_it() {
        let pass = rec(
            &format!("Reviewed-by: Opus\nDiff review passed at {R1}"),
            "write",
            "2026-12-05T08:00:00Z",
        );
        let walk = |_: &str| Ok(Some(vec![M2.to_owned(), M1.to_owned()]));
        let (from, _) = carry(std::slice::from_ref(&pass), M2, walk);
        assert_eq!(from.as_deref(), Some(R1));
        let changes = rec(
            &format!("Reviewed-by: Opus (changes requested)\nat {M1}"),
            "write",
            "2026-12-05T09:00:00Z",
        );
        let (from, _) = carry(&[pass, changes], M2, walk);
        assert_eq!(from, None);
    }

    #[test]
    fn a_changes_requested_merge_on_the_way_stops_the_carry() {
        // R1 passed, the clean merge M1 was re-checked with changes requested, M2 is one more clean merge.
        let records = [
            pass_of(R1, "2026-12-05T08:00:00Z"),
            changes_of(M1, "2026-12-05T09:00:00Z"),
        ];
        let (from, notes) = carry(&records, M2, |r| {
            assert_eq!(r, R1);
            Ok(Some(vec![M2.to_owned(), M1.to_owned()]))
        });
        assert_eq!(from, None);
        assert!(notes.iter().any(|n| n.contains(M1)), "{notes:?}");
        // R1 revoked, M1 passed later: M2 carries from M1.
        let records = [
            pass_of(R1, "2026-12-05T08:00:00Z"),
            changes_of(R1, "2026-12-05T08:30:00Z"),
            pass_of(M1, "2026-12-05T09:00:00Z"),
        ];
        let (from, _) = carry(&records, M2, |r| {
            assert_eq!(r, M1, "a revoked pass is no candidate");
            Ok(Some(vec![M2.to_owned()]))
        });
        assert_eq!(from.as_deref(), Some(M1));
    }

    #[test]
    fn a_git_error_is_refused_and_the_next_candidate_is_tried() {
        let records = [
            pass_of(R1, "2026-12-05T08:00:00Z"),
            pass_of(M1, "2026-12-05T09:00:00Z"),
        ];
        let (from, notes) = carry(&records, M2, |r| {
            if r == M1 {
                Err("no such commit".to_owned())
            } else {
                Ok(Some(vec![M2.to_owned(), M1.to_owned()]))
            }
        });
        assert_eq!(from.as_deref(), Some(R1));
        assert!(
            notes.iter().any(|n| n.starts_with("::warning::")),
            "{notes:?}"
        );
        let (from, _) = carry(&records, M2, |_| Err("git failed".to_owned()));
        assert_eq!(from, None, "errors only: nothing carried");
        let (from, _) = carry(&records, M2, |_| Ok(None));
        assert_eq!(from, None);
    }

    #[test]
    fn the_newest_pass_that_carries_wins() {
        let records = [
            pass_of(R1, "2026-12-05T08:00:00Z"),
            pass_of(M1, "2026-12-05T09:00:00Z"),
        ];
        let (from, _) = carry(&records, M2, |_| Ok(Some(vec![M2.to_owned()])));
        assert_eq!(from.as_deref(), Some(M1));
    }
}
