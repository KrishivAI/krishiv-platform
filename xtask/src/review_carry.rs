// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Review carry-over for `cargo xtask security-review` (the rule the engine's merge flow calls `mf_review_carried`).
//! A passed review (Fable or Opus) of commit R also covers a later head H when H is only clean merges of the base branch
//! away from R:
//!
//! 1. R is H, or R is reached from H through first parents, and the oldest of those commits has R as its first parent;
//! 2. every commit on that walk is a two-parent merge whose second parent is on the base branch;
//! 3. git resolved each merge alone: `git show --remerge-diff` of it is empty (no conflict fixed by hand, no edit
//!    folded into the merge);
//! 4. R and H carry the same patch: the patch id of each one's diff from where it meets the base, without context
//!    lines, is equal (the PR's own added and removed lines are the same; main's lines beside them do not count).
//!
//! Anything git cannot answer (a commit missing from the clone, an old git without `--remerge-diff`) is "not
//! carried": the check fails closed.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// `git -C <repo>` without the user's or the system's git config, so the runner user's settings (`diff.*`,
/// `merge.*`) cannot change a verdict.
fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(repo);
    cmd
}

/// Runs `git <args>` in `repo`; its stdout, or the reason it failed.
fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_cmd(repo)
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// `git merge-base --is-ancestor a b`: exit 0 is yes, 1 is no, anything else an error.
fn is_ancestor(repo: &Path, a: &str, b: &str) -> Result<bool, String> {
    let status = git_cmd(repo)
        .args(["merge-base", "--is-ancestor", a, b])
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("git merge-base --is-ancestor: {e}"))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("git merge-base --is-ancestor {a} {b} failed")),
    }
}

/// The full id of commit `rev`.
fn commit(repo: &Path, rev: &str) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    Ok(git(repo, &["rev-parse", "-q", "--verify", &spec])?
        .trim()
        .to_owned())
}

/// The stable patch id of `rev`'s own changes: its diff from where it meets `base`. Empty for an empty diff.
fn patch_id(repo: &Path, base: &str, rev: &str) -> Result<String, String> {
    let meet = git(repo, &["merge-base", base, rev])?;
    // No context lines: a line main added next to the PR's own lines changes a diff's context, not its changes.
    let diff = git(
        repo,
        &[
            "diff",
            "-U0",
            "--no-ext-diff",
            "--no-textconv",
            meet.trim(),
            rev,
        ],
    )?;
    let mut child = git_cmd(repo)
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("git patch-id: {e}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "git patch-id: no stdin".to_owned())?
        .write_all(diff.as_bytes())
        .map_err(|e| format!("git patch-id: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git patch-id: {e}"))?;
    if !out.status.success() {
        return Err("git patch-id failed".to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned())
}

/// The commits `head` is clean merges of `base` away from `reviewed` (the module's rules 1 to 4), newest first, the
/// head included and `reviewed` not (empty when they are the same commit); `None` when it is not. `Err` when git
/// cannot tell; callers treat that as not carried. The caller still checks the records of each listed commit: a
/// re-check of a merge on the way that requested changes stops the carry.
pub(crate) fn merge_walk(
    repo: &Path,
    base: &str,
    reviewed: &str,
    head: &str,
) -> Result<Option<Vec<String>>, String> {
    let r = commit(repo, reviewed)?;
    let h = commit(repo, head)?;
    if r == h {
        return Ok(Some(Vec::new()));
    }
    if !is_ancestor(repo, &r, &h)? {
        return Ok(None);
    }
    let range = format!("{r}..{h}");
    let walk = git(repo, &["rev-list", "--first-parent", &range])?;
    let commits: Vec<String> = walk.split_whitespace().map(str::to_owned).collect();
    let Some(oldest) = commits.last() else {
        return Ok(None);
    };
    for c in &commits {
        let line = git(repo, &["rev-list", "--parents", "-n1", c])?;
        let parents: Vec<&str> = line.split_whitespace().skip(1).collect();
        let [first, second] = parents.as_slice() else {
            return Ok(None);
        };
        if c == oldest && *first != r {
            return Ok(None);
        }
        if !is_ancestor(repo, second, base)? {
            return Ok(None);
        }
        let remerge = git(repo, &["show", "--remerge-diff", "--format=", c])?;
        if !remerge.trim().is_empty() {
            return Ok(None);
        }
    }
    if patch_id(repo, base, &r)? == patch_id(repo, base, &h)? {
        Ok(Some(commits))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A scratch repository with a fixed identity, removed on drop.
    struct Repo(PathBuf);

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Repo {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            // Under the checkout's own `target/` (ignored by git), never the shared temp dir, where another user
            // could plant the name first (semgrep rust.lang.security.temp-dir); as in `release_cmd_tests.rs`.
            // `create_dir` refuses a name that is already there.
            let base = crate::files::test_root().join("target/xtask-review-carry-test-repos");
            std::fs::create_dir_all(&base).unwrap_or_else(|e| unreachable!("{e}"));
            let dir = base.join(format!("{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir(&dir).unwrap_or_else(|e| unreachable!("{e}"));
            let repo = Self(dir);
            repo.run(&["init", "-q", "-b", "main"]);
            repo.run(&["config", "user.name", "t"]);
            repo.run(&["config", "user.email", "t@example.invalid"]);
            repo.run(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn run(&self, args: &[&str]) -> String {
            git(&self.0, args).unwrap_or_else(|e| unreachable!("{e}"))
        }

        /// Writes `file` and commits it; the new commit's id.
        fn commit(&self, file: &str, text: &str) -> String {
            std::fs::write(self.0.join(file), text).unwrap_or_else(|e| unreachable!("{e}"));
            self.run(&["add", file]);
            self.run(&["commit", "-q", "-m", file]);
            self.run(&["rev-parse", "HEAD"]).trim().to_owned()
        }

        fn merge_main(&self) -> String {
            self.run(&["merge", "-q", "--no-edit", "--no-ff", "main"]);
            self.run(&["rev-parse", "HEAD"]).trim().to_owned()
        }

        fn carried(&self, r: &str, h: &str) -> bool {
            merge_walk(&self.0, "main", r, h)
                .unwrap_or_else(|e| unreachable!("{e}"))
                .is_some()
        }
    }

    /// main: a.txt; the PR branch `pr` adds b.txt (the reviewed commit). Returns the reviewed commit.
    fn reviewed(repo: &Repo) -> String {
        repo.commit("a.txt", "a\n");
        repo.run(&["checkout", "-q", "-b", "pr"]);
        repo.commit("b.txt", "b\n")
    }

    #[test]
    fn a_clean_main_merge_carries_the_review() {
        let repo = Repo::new("clean");
        let r = reviewed(&repo);
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("c.txt", "c\n");
        repo.run(&["checkout", "-q", "pr"]);
        let h1 = repo.merge_main();
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("d.txt", "d\n");
        repo.run(&["checkout", "-q", "pr"]);
        let h2 = repo.merge_main();
        assert!(repo.carried(&r, &r));
        assert!(repo.carried(&r, &h1));
        assert!(
            repo.carried(&r, &h2),
            "two main merges in a row still carry"
        );
    }

    #[test]
    fn a_main_line_next_to_the_pr_s_line_still_carries() {
        let repo = Repo::new("context");
        repo.commit("list.txt", "one\ntwo\nthree\n");
        repo.run(&["checkout", "-q", "-b", "pr"]);
        let r = repo.commit("list.txt", "one\ntwo\nthree\nfour (pr)\n");
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("list.txt", "zero (main)\none\ntwo\nthree\n");
        repo.run(&["checkout", "-q", "pr"]);
        let h = repo.merge_main();
        assert!(repo.carried(&r, &h));
    }

    #[test]
    fn a_new_commit_after_the_review_does_not_carry() {
        let repo = Repo::new("commit");
        let r = reviewed(&repo);
        let h = repo.commit("b.txt", "b changed\n");
        assert!(!repo.carried(&r, &h));
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("c.txt", "c\n");
        repo.run(&["checkout", "-q", "pr"]);
        let h2 = repo.merge_main();
        assert!(
            !repo.carried(&r, &h2),
            "a later main merge does not hide the new commit"
        );
    }

    #[test]
    fn a_merge_with_a_hand_resolved_conflict_does_not_carry() {
        let repo = Repo::new("conflict");
        repo.commit("a.txt", "a\n");
        repo.run(&["checkout", "-q", "-b", "pr"]);
        let r = repo.commit("a.txt", "a from the pr\n");
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("a.txt", "a from main\n");
        repo.run(&["checkout", "-q", "pr"]);
        assert!(git(&repo.0, &["merge", "-q", "--no-edit", "main"]).is_err());
        std::fs::write(repo.0.join("a.txt"), "a resolved by hand\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        repo.run(&["add", "a.txt"]);
        repo.run(&["commit", "-q", "--no-edit"]);
        let h = repo.run(&["rev-parse", "HEAD"]).trim().to_owned();
        assert!(!repo.carried(&r, &h));
    }

    #[test]
    fn an_edit_folded_into_a_clean_merge_does_not_carry() {
        let repo = Repo::new("evil-merge");
        let r = reviewed(&repo);
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("c.txt", "c\n");
        repo.run(&["checkout", "-q", "pr"]);
        repo.run(&["merge", "-q", "--no-commit", "--no-ff", "main"]);
        std::fs::write(repo.0.join("b.txt"), "b slipped in\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        repo.run(&["add", "b.txt"]);
        repo.run(&["commit", "-q", "--no-edit"]);
        let h = repo.run(&["rev-parse", "HEAD"]).trim().to_owned();
        assert!(!repo.carried(&r, &h));
    }

    #[test]
    fn a_merge_of_another_branch_does_not_carry() {
        let repo = Repo::new("other-branch");
        let r = reviewed(&repo);
        repo.run(&["checkout", "-q", "-b", "side", "main"]);
        repo.commit("s.txt", "s\n");
        repo.run(&["checkout", "-q", "pr"]);
        repo.run(&["merge", "-q", "--no-edit", "--no-ff", "side"]);
        let h = repo.run(&["rev-parse", "HEAD"]).trim().to_owned();
        assert!(!repo.carried(&r, &h));
    }

    #[test]
    fn a_review_off_the_head_s_first_parent_line_does_not_carry() {
        let repo = Repo::new("off-line");
        repo.commit("a.txt", "a\n");
        // The reviewed commit sits on main itself, so the head reaches it only through a merge's second parent.
        let r = repo.commit("b.txt", "b\n");
        repo.run(&["checkout", "-q", "-b", "pr", "HEAD~1"]);
        repo.commit("x.txt", "x\n");
        let h = repo.merge_main();
        assert!(!repo.carried(&r, &h));
    }

    #[test]
    fn a_commit_git_does_not_know_is_an_error_not_a_pass() {
        let repo = Repo::new("unknown");
        let r = reviewed(&repo);
        assert!(
            merge_walk(
                &repo.0,
                "main",
                "0123456789abcdef0123456789abcdef01234567",
                &r
            )
            .is_err()
        );
        assert!(
            !repo.carried(&r, "main"),
            "an older head than the review does not carry"
        );
    }

    fn record(body: String, at: &str) -> crate::security_review::Record {
        crate::security_review::Record {
            body: Some(body),
            user: "reviewer".to_owned(),
            permission: "write".to_owned(),
            at: at.to_owned(),
        }
    }

    #[test]
    fn a_changes_requested_merge_then_a_made_up_clean_merge_does_not_carry() {
        // Fable review 0770bd4c6, finding 1: R passed, M1 (a clean main merge) was re-checked with changes
        // requested, and M2 is a clean "merge" made by hand from M1's tree and an older main commit.
        let repo = Repo::new("revoked-merge");
        let r = reviewed(&repo);
        repo.run(&["checkout", "-q", "main"]);
        repo.commit("c.txt", "c\n");
        repo.run(&["checkout", "-q", "pr"]);
        let m1 = repo.merge_main();
        let tree = format!("{m1}^{{tree}}");
        let m2 = repo
            .run(&["commit-tree", "-p", &m1, "-p", "main~1", "-m", "m2", &tree])
            .trim()
            .to_owned();
        let walk = |reviewed: &str| merge_walk(&repo.0, "main", reviewed, &m2);
        assert_eq!(
            walk(&r).unwrap_or_else(|e| unreachable!("{e}")),
            Some(vec![m2.clone(), m1.clone()]),
            "by git's rules alone M2 is clean merges away from R"
        );
        let records = [
            record(
                format!("Reviewed-by: Fable\nDiff review passed at {r}"),
                "2026-12-05T08:00:00Z",
            ),
            record(
                format!("Reviewed-by: Fable (changes requested)\nat {m1}"),
                "2026-12-05T09:00:00Z",
            ),
        ];
        let (from, _) = crate::security_review::carry(&records, &m2, walk);
        assert_eq!(from, None, "the re-check of M1 still stands at M2");
        let records = [record(
            format!("Reviewed-by: Fable\nDiff review passed at {r}"),
            "2026-12-05T08:00:00Z",
        )];
        let (from, _) = crate::security_review::carry(&records, &m2, walk);
        assert_eq!(from.as_deref(), Some(r.as_str()));
    }
}
