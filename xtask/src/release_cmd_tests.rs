// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tests of `release_cmd.rs` that need a git repository: the upgrade-notes half of the changelog rule.

#![expect(
    clippy::unwrap_used,
    reason = "tests: a failed unwrap is the test failing"
)]

use super::*;

/// A throwaway repository: tag `v0.1.0` on a first commit, then whatever the test adds.
struct Repo(PathBuf);

impl Repo {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Under the checkout's own `target/` (ignored by git), never the shared temp dir, where another user could
        // plant the name first (semgrep rust.lang.security.temp-dir). `CARGO_TARGET_TMPDIR` exists only for
        // integration tests, and `current_exe` is its own semgrep finding. `create_dir` refuses a name that is
        // already there.
        let base = crate::files::test_root().join("target/xtask-release-test-repos");
        std::fs::create_dir_all(&base).unwrap();
        let dir = base.join(format!("{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("changelog.d")).unwrap();
        let repo = Self(dir);
        repo.git(&["init", "-q"]);
        repo.write("CHANGELOG.md", "# Changelog\n");
        repo.write(
            "crates/store/migrations/0001_init.sql",
            "create table a ();\n",
        );
        repo.write("crates/store/src/lib.rs", "\n");
        repo.commit();
        repo.git(&["tag", "v0.1.0"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let ok = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(&self.0)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "c"]);
    }

    fn rule(&self) -> Result<String, String> {
        changelog_rule(&self.0, "0.2.0", Some("0.1.0"))
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_changed_migration_needs_upgrade_notes() {
    let repo = Repo::new("migration");
    repo.write("changelog.d/1-a.md", "- Added: a\n");
    repo.write("crates/store/migrations/0002_b.sql", "create table b ();\n");
    repo.commit();
    assert!(repo.rule().unwrap_err().contains("upgrade notes"));

    repo.write("changelog.d/2-b.md", "- Upgrade: run the migration\n");
    repo.commit();
    assert!(repo.rule().unwrap().contains("upgrade notes present"));
}

#[test]
fn no_changed_migration_needs_no_notes() {
    let repo = Repo::new("code");
    repo.write("changelog.d/1-a.md", "- Added: a\n");
    repo.write("crates/store/src/lib.rs", "// changed\n");
    repo.commit();
    assert!(!repo.rule().unwrap().contains("upgrade notes"));
}

#[test]
fn only_this_releases_section_counts() {
    let repo = Repo::new("section");
    repo.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [0.2.0] - 2027-02-01\n\n### Added\n\n- a\n\n## [0.1.0] - 2027-01-01\n\n### Upgrade notes\n\n- old\n",
    );
    repo.write("crates/store/migrations/0002_b.sql", "create table b ();\n");
    repo.commit();
    assert!(repo.rule().unwrap_err().contains("upgrade notes"));

    repo.write(
        "CHANGELOG.md",
        "# Changelog\n\n## [0.2.0] - 2027-02-01\n\n### Upgrade notes\n\n- new\n\n## [0.1.0] - 2027-01-01\n",
    );
    repo.commit();
    assert!(repo.rule().is_ok());
}

/// CodeRabbit on 1e944d8: a changelog with the release's section and no fragment passes the rule and folds to
/// itself; with fragments left as well, both refuse.
#[test]
fn a_written_section_and_the_fold_agree() {
    let repo = Repo::new("written");
    let log = "# Changelog\n\n## [0.2.0] - 2027-02-01\n\n### Added\n\n- a\n";
    repo.write("CHANGELOG.md", log);
    repo.commit();
    assert!(repo.rule().unwrap().contains("CHANGELOG.md has [0.2.0]"));
    let out = repo.0.join("out.md");
    let args = |v: &str| -> Vec<String> {
        [
            "--version",
            v,
            "--date",
            "2027-02-01",
            "--out",
            out.to_str().unwrap(),
        ]
        .map(str::to_owned)
        .to_vec()
    };
    assert!(changelog_fold(&repo.0, &args("0.2.0")).is_ok());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), log);

    repo.write("changelog.d/1-a.md", "- Added: b\n");
    assert!(repo.rule().unwrap_err().contains("one source"));
    assert!(changelog_fold(&repo.0, &args("0.2.0")).unwrap_err()[0].contains("1 fragments"));
}

/// CodeRabbit on 1e944d8: `compat` takes no argument or `--check`; anything else is refused before writing.
#[test]
fn compat_refuses_unknown_arguments() {
    let repo = Repo::new("compat");
    let e = compat(&repo.0, &["--frobnicate".to_owned()]).unwrap_err();
    assert!(e[0].contains("unknown arguments"), "{e:?}");
    assert!(!repo.0.join(COMPAT_PATH).exists());
    assert!(compat(&repo.0, &["--check".to_owned(), "x".to_owned()]).is_err());
}

/// CodeRabbit on 1e944d8: a target tag on a tree still takes the name; the predecessor must be a commit.
#[test]
fn a_tag_on_a_tree_takes_the_name() {
    let repo = Repo::new("tags");
    repo.git(&["tag", "v0.2.0", "HEAD^{tree}"]);
    assert!(tag_exists(&repo.0, "v0.2.0").unwrap());
    assert!(!tag_commit_exists(&repo.0, "v0.2.0").unwrap());
    assert!(tag_commit_exists(&repo.0, "v0.1.0").unwrap());
    assert!(!tag_exists(&repo.0, "v0.3.0").unwrap());
}

/// CodeRabbit on 4e03512: a `v*` tag on a tree is no release, so it is no predecessor candidate; and a tag lookup
/// git cannot answer is an error, not a free tag.
#[test]
fn only_commit_tags_are_releases_and_a_failed_lookup_is_an_error() {
    let repo = Repo::new("released");
    repo.git(&["tag", "v0.2.0", "HEAD^{tree}"]);
    repo.git(&["tag", "v0.1.3"]);
    let mut released = released_versions(&repo.0).unwrap();
    released.sort();
    assert_eq!(released, ["0.1.0", "0.1.3"]);

    let not_a_repo = repo.0.join("changelog.d");
    std::fs::write(not_a_repo.join(".git"), "gitdir: /nonexistent\n").unwrap();
    let e = tag_exists(&not_a_repo, "v9.9.9").unwrap_err();
    assert!(e.contains("failed"), "{e}");
    assert!(tag_commit_exists(&not_a_repo, "v9.9.9").is_err());
}

/// CodeRabbit on 4e03512: `changelog-fold` reads its arguments as pairs, so `--out --out` and a repeated or unknown
/// flag are refused before any write; a path that only looks like a flag after `./` is a path.
#[test]
fn changelog_fold_reads_its_arguments_as_pairs() {
    let repo = Repo::new("fold-args");
    let v = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
    let base = ["--version", "0.2.0", "--date", "2027-02-01"];
    let refused = [
        (
            v(&[&base[..], &["--out", "--out"]].concat()),
            "--out <value> is required",
        ),
        (
            v(&[&base[..], &["--out"]].concat()),
            "--out <value> is required",
        ),
        (
            v(&[&base[..], &["--out", "a", "--out", "b"]].concat()),
            "given twice",
        ),
        (
            v(&[&base[..], &["--outt", "a"]].concat()),
            "unknown argument `--outt`",
        ),
        (v(&base), "--out <value> is required"),
    ];
    for (args, want) in refused {
        let e = changelog_fold(&repo.0, &args).unwrap_err();
        assert!(e[0].contains(want), "{args:?}: {e:?}");
    }
    assert!(!repo.0.join("--out").exists() && !repo.0.join("a").exists());

    let out = repo.0.join("--out");
    let dashed = format!("{}/./--out", repo.0.display());
    changelog_fold(&repo.0, &v(&[&base[..], &["--out", &dashed]].concat())).unwrap();
    assert!(out.exists());
}
