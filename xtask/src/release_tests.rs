// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of `release.rs`: the compatibility file, the version rules, the fragments, the sections and the gates.

#![expect(
    clippy::unwrap_used,
    reason = "tests: a failed unwrap is the test failing"
)]

use super::*;

const CI: &str = "\
jobs:
  test:
    services:
      pg:
        image: postgres:16@sha256:ce81150802644ddfac1db4da9e63be6f2a3818aa6ee98a7a28838aeea65dc37a
        env:
          DATABASE_URL: postgres://k:k@postgres:5432/k
    container: 'docker.io/library/postgres:17.2-alpine' # was postgres:15
    steps:
      - run: kind create cluster --image kindest/node:v1.33.4@sha256:abc
      - run: |
          kind create cluster --image=kindest/node:v1.35.0
          docker run postgres:12
      # image: postgres:11
      - uses: docker://notpostgres:9
      - run: echo postgres:latest
";

#[test]
fn images_give_tested_versions_sorted_without_repeats() {
    // An `image` outside a container or a service (an `env` entry, an action input) starts nothing.
    let other = "env:\n  image: postgres:19\n  container: postgres:18\nwith:\n  container:\n    image: postgres:20\njobs:\n  x:\n    container:\n      image: postgres:16\n    steps:\n      - uses: a/b@c\n        with:\n          image: kindest/node:v1.40.0\n      - run: kind create cluster --image kindest/node:v1.33.1\n";
    let c = compat(
        "0.1.0-dev",
        &Support::default(),
        &[("ci.yml", CI), ("other.yml", other)],
        None,
    )
    .unwrap();
    assert_eq!(c.postgres_tested, ["16", "17"]);
    assert_eq!(c.kubernetes_tested, ["1.33", "1.35"]);
    assert_eq!(c.engine_versions, Vec::<String>::new());
    assert_eq!(c.crds_version, None);
    assert_eq!(c.format, COMPAT_FORMAT);
}

#[test]
fn versions_sort_numerically() {
    let w = "jobs:\n  a:\n    container:\n      image: postgres:10\n    services:\n      pg:\n        image: postgres:9\n    steps:\n      - run: kind create cluster --image kindest/node:v1.10.0\n      - run: kind create cluster --image kindest/node:v1.9.0\n";
    let c = compat("0.1.0", &Support::default(), &[("w.yml", w)], None).unwrap();
    assert_eq!(c.postgres_tested, ["9", "10"]);
    assert_eq!(c.kubernetes_tested, ["1.9", "1.10"]);
}

#[test]
fn compat_renders_every_field_in_order() {
    let support = parse_support("previous_minor = \"0.1.0\"\nkubernetes_min = \"1.33\"\n").unwrap();
    let c = compat(
        "0.2.0",
        &support,
        &[("ci.yml", CI)],
        Some("0.4.0".to_owned()),
    )
    .unwrap();
    let text = render_compat(&c).unwrap();
    assert_eq!(
        text,
        "{\n  \"format\": 1,\n  \"platform_version\": \"0.2.0\",\n  \"previous_minor\": \"0.1.0\",\n  \
         \"engine_versions\": [\n    \"0.4.0\"\n  ],\n  \"kubernetes_min\": \"1.33\",\n  \"kubernetes_tested\": [\n    \
         \"1.33\",\n    \"1.35\"\n  ],\n  \"postgres_tested\": [\n    \"16\",\n    \"17\"\n  ],\n  \
         \"crds_version\": null\n}\n"
    );
}

#[test]
fn support_refuses_unknown_keys_and_bad_values() {
    assert_eq!(parse_support("").unwrap(), Support::default());
    assert!(
        parse_support("kubernetes_max = \"0.1.0\"")
            .unwrap_err()
            .contains("unknown key")
    );
    assert!(
        parse_support("previous_minor = \"0.1\"")
            .unwrap_err()
            .contains("not X.Y.Z")
    );
    assert!(
        parse_support("kubernetes_min = \"1.33.0\"")
            .unwrap_err()
            .contains("not X.Y")
    );
    assert!(
        parse_support("kubernetes_min = 1")
            .unwrap_err()
            .contains("must be a string")
    );
    assert!(parse_support("not toml =").is_err());
}

#[test]
fn engine_version_reads_the_pin() {
    assert_eq!(
        engine_version("version = \"0.3.1\"\nsha256 = \"ab\"\n").unwrap(),
        "0.3.1"
    );
    assert!(engine_version("sha256 = \"ab\"").is_err());
    assert!(engine_version("version = \"latest\"").is_err());
}

#[test]
fn version_shapes() {
    for ok in ["0.1.0", "0.1.0-dev", "1.20.3-rc.1", "10.0.0"] {
        assert!(is_version(ok), "{ok}");
    }
    for bad in [
        "0.1",
        "0.1.0.0",
        "v0.1.0",
        "0.01.0",
        "0.1.0-",
        "0.1.0-rc..1",
        "0.1.0-rc_1",
        "a.b.c",
        "",
    ] {
        assert!(!is_version(bad), "{bad}");
    }
    assert_eq!(numbers("0.2.3-rc.1"), Some((0, 2, 3)));
    assert_eq!(numbers("0.2"), None);
}

#[test]
fn previous_minor_rules() {
    assert!(previous_minor_rule("0.1.0-dev", None).is_ok());
    assert!(previous_minor_rule("0.1.4", None).is_ok());
    assert!(
        previous_minor_rule("0.1.0", Some("0.0.9"))
            .unwrap_err()
            .contains("first release")
    );
    assert!(
        previous_minor_rule("0.2.0", None)
            .unwrap_err()
            .contains("needs previous_minor")
    );
    assert!(previous_minor_rule("0.2.0", Some("0.1.3")).is_ok());
    assert!(previous_minor_rule("1.0.0", Some("0.9.0")).is_ok());
    assert!(
        previous_minor_rule("0.2.0", Some("0.2.0"))
            .unwrap_err()
            .contains("not a lower minor")
    );
    assert!(
        previous_minor_rule("0.2.0", Some("0.3.0"))
            .unwrap_err()
            .contains("not a lower minor")
    );
    assert!(
        previous_minor_rule("0.3.0", Some("0.2.0-rc.1"))
            .unwrap_err()
            .contains("pre-release")
    );
    assert!(previous_minor_rule("x", None).is_err());
}

#[test]
fn fragments_parse_entries_and_continuations() {
    let text = "- Added: `platformd init --print-link` prints the link.\n\n- Upgrade: run `platformd migrate`\n  \
                before the new replicas.\n- Internal: tests.\n";
    let e = parse_fragment("12-x.md", text).unwrap();
    assert_eq!(e.len(), 3);
    assert_eq!(e[1].kind, "Upgrade");
    assert_eq!(
        e[1].text,
        "run `platformd migrate`\n  before the new replicas."
    );
}

#[test]
fn fragments_refuse_what_they_cannot_read() {
    let cases = [
        ("", "no entry"),
        ("Added: no dash\n", "starts with"),
        ("- Added no colon\n", "no `Kind: `"),
        ("- Improved: x\n", "unknown kind"),
        ("- Added: \n", "no text"),
        ("  orphan\n", "continuation"),
    ];
    for (text, want) in cases {
        let err = parse_fragment("f.md", text).unwrap_err();
        assert!(err.contains(want), "{text:?}: {err}");
        assert!(err.starts_with("changelog.d/f.md"), "{err}");
    }
}

#[test]
fn release_section_groups_by_kind_and_drops_internal() {
    let entries = parse_fragment(
        "a.md",
        "- Fixed: b\n- Internal: hidden\n- Added: a\n- Deprecated: `--old`\n- Upgrade: migrate first\n- Added: c\n",
    )
    .unwrap();
    let s = release_section("0.1.0", "2026-12-04", &entries);
    assert_eq!(
        s,
        "## [0.1.0] - 2026-12-04\n\n### Upgrade notes\n\n- migrate first\n\n### Deprecated\n\n- `--old`\n\n\
         ### Added\n\n- a\n- c\n\n### Fixed\n\n- b\n"
    );
    assert!(!s.contains("hidden"));
    let only_internal = parse_fragment("b.md", "- Internal: x\n").unwrap();
    assert!(
        release_section("0.1.0", "2026-12-04", &only_internal)
            .ends_with("No user-visible changes.\n")
    );
}

#[test]
fn sections_go_before_the_newest_release() {
    let head = "# Changelog\n\nIntro.\n";
    assert_eq!(
        insert_section(head, "## [0.1.0] - d\n"),
        "# Changelog\n\nIntro.\n\n## [0.1.0] - d\n"
    );
    let with = "# Changelog\n\n## [0.1.0] - d\n\nold\n";
    let out = insert_section(with, "## [0.2.0] - e\n\nnew\n");
    assert_eq!(
        out,
        "# Changelog\n\n## [0.2.0] - e\n\nnew\n\n## [0.1.0] - d\n\nold\n"
    );
    assert!(has_section(&out, "0.1.0"));
    assert!(!has_section(&out, "0.1"));
    assert!(!has_section(&out, "0.3.0"));
}

#[test]
fn image_versions_read_image_positions_only() {
    // A URL, a comment, a trailing comment and a bare `docker run` argument give nothing.
    let c = compat("0.1.0-dev", &Support::default(), &[("ci.yml", CI)], None).unwrap();
    assert_eq!(c.postgres_tested, ["16", "17"]);
    let url = "env:\n  DATABASE_URL: postgres://k:k@postgres:5432/k\n";
    assert_eq!(
        compat("0.1.0", &Support::default(), &[("url.yml", url)], None)
            .unwrap()
            .postgres_tested,
        Vec::<String>::new()
    );
}

const LOG: &str = "\
# Changelog

## [0.2.0] - 2027-02-01

### Added

- x

## [0.1.0] - 2027-01-01

### Upgrade notes

- y
";

#[test]
fn a_section_ends_at_the_next_release() {
    let s = section(LOG, "0.2.0").unwrap();
    assert!(
        s.starts_with("## [0.2.0]") && s.ends_with("- x\n\n"),
        "{s:?}"
    );
    assert!(!has_upgrade_notes(s));
    assert!(has_upgrade_notes(section(LOG, "0.1.0").unwrap()));
    assert_eq!(section(LOG, "0.3.0"), None);
    assert_eq!(section("x ## [0.2.0]\n", "0.2.0"), None);
}

fn runs(entries: &[(u64, &str, &str, &str, &str)]) -> String {
    let runs: Vec<serde_json::Value> = entries
        .iter()
        .map(|(id, name, sha, status, conclusion)| {
            serde_json::json!({
                "id": id, "name": name, "head_sha": sha, "status": status, "conclusion": conclusion,
                "app": {"slug": "github-actions"},
                "details_url": format!("https://github.com/o/r/actions/runs/{}/job/9", 700 + id),
            })
        })
        .collect();
    serde_json::json!({ "check_runs": runs }).to_string()
}

/// A fake `gh api`: each path's answers in order (the last one repeats), and a log of the paths read.
struct Api {
    answers: std::collections::HashMap<String, Vec<String>>,
    read: Vec<String>,
}

impl Api {
    /// An API that knows only the repository (default branch `main`), as GitHub answers it.
    fn new() -> Self {
        Self {
            answers: std::collections::HashMap::new(),
            read: Vec::new(),
        }
        .on(
            REPO_PATH,
            r#"{"full_name": "o/r", "default_branch": "main"}"#,
        )
        .on(RUNS, r#"{"total_count": 0, "workflow_runs": []}"#)
    }

    fn on(mut self, path: &str, json: &str) -> Self {
        self.answers
            .entry(path.to_owned())
            .or_default()
            .push(json.to_owned());
        self
    }

    /// Answers `path` with `json` alone, dropping what it answered before.
    fn only(mut self, path: &str, json: &str) -> Self {
        self.answers.insert(path.to_owned(), vec![json.to_owned()]);
        self
    }

    fn get(&mut self, path: &str) -> Result<String, String> {
        self.read.push(path.to_owned());
        let list = self
            .answers
            .get_mut(path)
            .ok_or_else(|| format!("404 {path}"))?;
        Ok(if list.len() > 1 {
            list.remove(0)
        } else {
            list[0].clone()
        })
    }

    fn rule(&mut self) -> Result<String, String> {
        gates_rule(&mut |p| self.get(p), "abc")
    }
}

const LIST: &str =
    "repos/{owner}/{repo}/commits/abc/check-runs?check_name=gates-ready&per_page=100&page=1";

/// The commit's Actions runs, first page.
const RUNS: &str = "repos/{owner}/{repo}/actions/runs?head_sha=abc&per_page=100&page=1";

fn run_path(id: u64) -> String {
    format!("repos/{{owner}}/{{repo}}/actions/runs/{id}")
}

fn jobs_path(id: u64) -> String {
    format!("repos/{{owner}}/{{repo}}/actions/runs/{id}/jobs?filter=all&per_page=100&page=1")
}

fn run_json(path: &str) -> String {
    serde_json::json!({"path": path, "head_sha": "abc", "event": "merge_group",
        "head_branch": "gh-readonly-queue/main/pr-4-abc",
        "run_attempt": 1, "repository": {"full_name": "o/r"}})
    .to_string()
}

fn ok_runs() -> String {
    runs(&[(1, "gates-ready", "abc", "completed", "success")])
}

fn job_json(id: u64, conclusion: &str) -> String {
    serde_json::json!({"total_count": 1, "jobs": [{"id": id, "name": "gates-ready", "head_sha": "abc",
        "run_attempt": 1, "status": "completed", "conclusion": conclusion}]})
    .to_string()
}

/// An API where check run `id` is the passing `gates-ready` job of run `700 + id` of `path`.
fn with_run(api: Api, id: u64, path: &str) -> Api {
    api.on(&run_path(700 + id), &run_json(path))
        .on(&jobs_path(700 + id), &job_json(id, "success"))
}

#[test]
fn gates_need_the_newest_gates_ready_run_passed_on_the_commit() {
    let ok = runs(&[(1, "gates-ready", "abc", "completed", "success")]);
    let mut api = with_run(Api::new().on(LIST, &ok), 1, GATES_WORKFLOW);
    let detail = api.rule().unwrap();
    assert!(detail.contains("job 1 of run 701"), "{detail}");
    // The list is read again after the jobs: a rerun started meanwhile would show there.
    assert_eq!(api.read.iter().filter(|p| *p == LIST).count(), 2);

    let rerun_failed = runs(&[
        (1, "gates-ready", "abc", "completed", "success"),
        (2, "gates-ready", "abc", "completed", "failure"),
    ]);
    let mut api = with_run(
        with_run(Api::new().on(LIST, &rerun_failed), 1, GATES_WORKFLOW),
        2,
        GATES_WORKFLOW,
    );
    assert!(api.rule().unwrap_err().contains("completed/failure"));

    let running = runs(&[(3, "gates-ready", "abc", "in_progress", "")]);
    let mut api = with_run(Api::new().on(LIST, &running), 3, GATES_WORKFLOW);
    assert!(api.rule().unwrap_err().contains("in_progress/none"));

    let other = runs(&[
        (4, "rust", "abc", "completed", "success"),
        (5, "gates-ready", "def", "completed", "success"),
    ]);
    assert!(
        Api::new()
            .on(LIST, &other)
            .rule()
            .unwrap_err()
            .contains("has not run")
    );
    assert!(
        Api::new()
            .on(LIST, "{}")
            .rule()
            .unwrap_err()
            .contains("no `check_runs`")
    );
    assert!(Api::new().on(LIST, "not json").rule().is_err());
    assert!(Api::new().rule().unwrap_err().contains("404"));
}

/// CodeRabbit on 1e944d8: a rerun of `ci.yml` that starts while the jobs are read supersedes the passed attempt.
#[test]
fn gates_refuse_a_check_superseded_while_the_jobs_were_read() {
    let before = runs(&[(1, "gates-ready", "abc", "completed", "success")]);
    let after = runs(&[
        (1, "gates-ready", "abc", "completed", "success"),
        (2, "gates-ready", "abc", "queued", ""),
    ]);
    let api = Api::new().on(LIST, &before).on(LIST, &after);
    let mut api = with_run(with_run(api, 1, GATES_WORKFLOW), 2, GATES_WORKFLOW);
    let e = api.rule().unwrap_err();
    assert!(
        e.contains("check run 2, queued/none") && e.contains("again"),
        "{e}"
    );

    // A newer check of that name from another workflow does not supersede it.
    let api = Api::new().on(LIST, &before).on(LIST, &after);
    let mut api = with_run(
        with_run(api, 1, GATES_WORKFLOW),
        2,
        ".github/workflows/x.yml",
    );
    assert!(api.rule().is_ok());
}

/// A `ci.yml` run of `event` on `branch`, attempt `attempt`.
fn run_of(event: &str, branch: &str, attempt: u64) -> String {
    serde_json::json!({"path": GATES_WORKFLOW, "head_sha": "abc", "event": event, "head_branch": branch,
        "run_attempt": attempt})
    .to_string()
}

/// CodeRabbit on 4e03512: a newer `gates-ready` of a `pull_request` run of `ci.yml` is skipped, both when the
/// check is chosen and when it is read again; it neither fails the release nor hides the queue run's pass.
#[test]
fn gates_skip_a_newer_check_of_a_run_that_does_not_count() {
    let list = runs(&[
        (1, "gates-ready", "abc", "completed", "success"),
        (2, "gates-ready", "abc", "completed", "failure"),
    ]);
    let api = with_run(Api::new().on(LIST, &list), 1, GATES_WORKFLOW)
        .on(&run_path(702), &run_of("pull_request", "pf0/x", 1));
    let mut api = api;
    let detail = api.rule().unwrap();
    assert!(detail.contains("job 1 of run 701"), "{detail}");

    // Only such checks: none counts.
    let mut api = Api::new()
        .on(
            LIST,
            &runs(&[(2, "gates-ready", "abc", "completed", "success")]),
        )
        .on(&run_path(702), &run_of("pull_request", "pf0/x", 1));
    assert!(api.rule().unwrap_err().contains("has not run"));
}

/// CodeRabbit on 4e03512: the check-runs list is read a page at a time, so a pass on page 2 counts.
#[test]
fn gates_read_every_page_of_check_runs() {
    let full: Vec<(u64, &str, &str, &str, &str)> = (1..=100)
        .map(|i| (i, "gates-ready", "abc", "completed", "success"))
        .collect();
    let page1 = runs(&full).replace("github-actions", "other-app");
    let page2 = runs(&[(101, "gates-ready", "abc", "completed", "success")]);
    let page2_path = format!("{}&page=2", LIST.strip_suffix("&page=1").unwrap());
    let mut api = with_run(
        Api::new().on(LIST, &page1).on(&page2_path, &page2),
        101,
        GATES_WORKFLOW,
    );
    let detail = api.rule().unwrap();
    assert!(detail.contains("job 101 of run 801"), "{detail}");
    assert!(api.read.contains(&page2_path));
}

/// CodeRabbit on 4e03512: a rerun whose `gates-ready` has no check run yet still supersedes the pass, seen as a
/// newer attempt of the run or a newer counting run of `ci.yml` on the commit; an older attempt's job is refused.
#[test]
fn gates_refuse_a_newer_attempt_or_run_without_a_check_yet() {
    let api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW).on(
        &run_path(701),
        &run_of("merge_group", "gh-readonly-queue/main/pr-4-abc", 2),
    );
    let mut api = api;
    let e = api.rule().unwrap_err();
    assert!(
        e.contains("attempt 2 of run 701") && e.contains("again"),
        "{e}"
    );

    let mut run900: serde_json::Value = serde_json::from_str(&run_json(GATES_WORKFLOW)).unwrap();
    run900["id"] = serde_json::json!(900);
    let newer = serde_json::json!({"total_count": 1, "workflow_runs": [run900]}).to_string();
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW).only(RUNS, &newer);
    let e = api.rule().unwrap_err();
    assert!(e.contains("run 900 of") && e.contains("again"), "{e}");

    // A newer run that does not count (a pull_request run, the run itself) does not.
    let mut runs_json: serde_json::Value = serde_json::from_str(&newer).unwrap();
    runs_json["workflow_runs"][0]["event"] = serde_json::json!("pull_request");
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW)
        .only(RUNS, &runs_json.to_string());
    assert!(api.rule().is_ok());
    runs_json["workflow_runs"][0]["event"] = serde_json::json!("merge_group");
    runs_json["workflow_runs"][0]["id"] = serde_json::json!(701);
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW)
        .only(RUNS, &runs_json.to_string());
    assert!(api.rule().is_ok());

    // The chosen check is attempt 1's job while the run is at attempt 2 already.
    let mut api = Api::new()
        .on(LIST, &ok_runs())
        .on(
            &run_path(701),
            &run_of("merge_group", "gh-readonly-queue/main/pr-4-abc", 2),
        )
        .on(&jobs_path(701), &job_json(1, "success"));
    let e = api.rule().unwrap_err();
    assert!(
        e.contains("is of attempt 1") && e.contains("attempt 2"),
        "{e}"
    );
    // A run with no attempt is refused.
    let mut no_attempt: serde_json::Value =
        serde_json::from_str(&run_json(GATES_WORKFLOW)).unwrap();
    no_attempt.as_object_mut().unwrap().remove("run_attempt");
    let mut api = Api::new()
        .on(LIST, &ok_runs())
        .on(&run_path(701), &no_attempt.to_string())
        .on(&jobs_path(701), &job_json(1, "success"));
    assert!(api.rule().unwrap_err().contains("no `run_attempt`"));
}

#[test]
fn gates_count_only_github_actions_runs_of_ci_yml() {
    // A passing run by another app (one with `checks: write`) does not count, even when it is the newest.
    let foreign = serde_json::json!({ "check_runs": [
        {"id": 1, "name": "gates-ready", "head_sha": "abc", "status": "completed", "conclusion": "failure",
         "app": {"slug": "github-actions"}, "details_url": "https://github.com/o/r/actions/runs/701/job/1"},
        {"id": 2, "name": "gates-ready", "head_sha": "abc", "status": "completed", "conclusion": "success",
         "app": {"slug": "some-app"}, "details_url": "https://github.com/o/r/actions/runs/702/job/2"},
    ]})
    .to_string();
    let mut api = with_run(
        with_run(Api::new().on(LIST, &foreign), 1, GATES_WORKFLOW),
        2,
        GATES_WORKFLOW,
    );
    assert!(api.rule().unwrap_err().contains("completed/failure"));
    let only_foreign =
        runs(&[(1, "gates-ready", "abc", "completed", "success")]).replace("github-actions", "x");
    assert!(
        Api::new()
            .on(LIST, &only_foreign)
            .rule()
            .unwrap_err()
            .contains("by GitHub Actions")
    );
    // No Actions run in the details_url: it cannot be `ci.yml`'s job.
    let no_run =
        runs(&[(1, "gates-ready", "abc", "completed", "success")]).replace("/actions/runs/", "/x/");
    assert!(
        Api::new()
            .on(LIST, &no_run)
            .rule()
            .unwrap_err()
            .contains("has not run")
    );

    // CodeRabbit on 1e944d8: a newer job of that name in another workflow neither counts nor hides `ci.yml`'s.
    let two = runs(&[
        (1, "gates-ready", "abc", "completed", "success"),
        (2, "gates-ready", "abc", "completed", "success"),
    ]);
    let mut api = with_run(
        with_run(Api::new().on(LIST, &two), 1, GATES_WORKFLOW),
        2,
        ".github/workflows/x.yml",
    );
    assert!(api.rule().unwrap().contains("job 1 of run 701"));
    let mut api = with_run(Api::new().on(LIST, &two), 2, ".github/workflows/x.yml")
        .on(&run_path(701), &run_json(".github/workflows/ci.yml.bak"));
    assert!(api.rule().unwrap_err().contains("has not run"));
    // A newer failed `ci.yml` check still refuses.
    let failed_newer = runs(&[
        (1, "gates-ready", "abc", "completed", "success"),
        (2, "gates-ready", "abc", "completed", "failure"),
        (3, "gates-ready", "abc", "completed", "success"),
    ]);
    let api = Api::new().on(LIST, &failed_newer);
    let mut api = with_run(
        with_run(with_run(api, 1, GATES_WORKFLOW), 2, GATES_WORKFLOW),
        3,
        ".github/workflows/x.yml",
    );
    assert!(api.rule().unwrap_err().contains("completed/failure"));
    // The chosen check's job must be in the run.
    let ok = runs(&[(1, "gates-ready", "abc", "completed", "success")]);
    let mut api = Api::new()
        .on(LIST, &ok)
        .on(&run_path(701), &run_json(GATES_WORKFLOW))
        .on(
            &jobs_path(701),
            &serde_json::json!({"jobs": []}).to_string(),
        );
    assert!(api.rule().unwrap_err().contains("is not a job of run 701"));

    // Fable f4f42ff, finding 1: the default branch comes from the repository, never the run (whose `repository`
    // has none); a repository answer without one, or none at all, refuses.
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW);
    assert!(api.rule().is_ok());
    assert!(api.read.iter().any(|p| p == REPO_PATH));
    for repo in [
        r#"{"full_name": "o/r"}"#,
        r#"{"default_branch": ""}"#,
        "[]",
        "not json",
    ] {
        let mut api = Api::new();
        api.answers
            .insert(REPO_PATH.to_owned(), vec![repo.to_owned()]);
        let mut api = with_run(api.on(LIST, &ok_runs()), 1, GATES_WORKFLOW);
        assert!(api.rule().is_err(), "{repo}");
    }
    let mut api = Api::new();
    api.answers.remove(REPO_PATH);
    let mut api = with_run(api.on(LIST, &ok_runs()), 1, GATES_WORKFLOW);
    assert!(api.rule().unwrap_err().contains("404"));
    assert!(gates_workflow(&run_json(GATES_WORKFLOW), "abc", "trunk").is_err());

    let run = |path: &str, sha: &str| {
        serde_json::json!({"path": path, "head_sha": sha, "event": "merge_group",
        "head_branch": "gh-readonly-queue/main/pr-4-abc",
            "repository": {"default_branch": "main"}})
        .to_string()
    };
    // Fable 06d12cb, nit 5: only the default branch's merge queue counts.
    let run_of = |event: &str, branch: &str| {
        serde_json::json!({"path": ".github/workflows/ci.yml", "head_sha": "abc", "event": event,
            "head_branch": branch, "repository": {"full_name": "o/r"}})
        .to_string()
    };
    assert!(
        gates_workflow(
            &run_of("merge_group", "gh-readonly-queue/main/pr-4-abc"),
            "abc",
            "main"
        )
        .is_ok()
    );
    for (event, branch) in [
        ("pull_request", "main"),
        ("pull_request", "release-x"),
        // It runs the light checks only.
        ("push", "main"),
        ("push", "release-x"),
        ("merge_group", "gh-readonly-queue/other/pr-4-abc"),
        ("workflow_dispatch", "main"),
        ("", ""),
    ] {
        let e = gates_workflow(&run_of(event, branch), "abc", "main").unwrap_err();
        assert!(
            e.contains("only a run of the merge queue"),
            "{event} {branch}: {e}"
        );
    }
    assert!(gates_workflow(&run(".github/workflows/ci.yml", "abc"), "abc", "main").is_ok());
    assert!(
        gates_workflow(
            &run(".github/workflows/ci.yml@refs/heads/main", "abc"),
            "abc",
            "main"
        )
        .is_ok()
    );
    assert!(
        gates_workflow(&run(".github/workflows/x.yml", "abc"), "abc", "main")
            .unwrap_err()
            .contains("only")
    );
    assert!(gates_workflow(&run(".github/workflows/ci.yml.bak", "abc"), "abc", "main").is_err());
    assert!(gates_workflow(&run(".github/workflows/ci.yml", "def"), "abc", "main").is_err());
    assert!(gates_workflow("[]", "abc", "main").is_err());
    assert!(run_is_ci("not json").is_err());
}

/// Review of 9e9a847, finding 3: a check run posted through the API names the real `ci.yml` run in its
/// `details_url`; it counts only when it is that run's passing `gates-ready` job.
#[test]
fn gates_need_the_check_run_to_be_a_passing_gates_ready_job_of_the_run() {
    let check = GatesCheck {
        check_id: 9,
        run_id: 700,
        attempt: 1,
    };
    let jobs = |entries: &[(u64, &str, &str, &str)]| {
        let jobs: Vec<serde_json::Value> = entries
            .iter()
            .map(|(id, name, sha, conclusion)| {
                serde_json::json!({"id": id, "name": name, "head_sha": sha, "status": "completed",
                    "conclusion": conclusion, "run_attempt": 1})
            })
            .collect();
        serde_json::json!({ "total_count": jobs.len(), "jobs": jobs }).to_string()
    };
    assert!(matches!(
        gates_job(
            &jobs(&[
                (8, "rust", "abc", "failure"),
                (9, "gates-ready", "abc", "success")
            ]),
            &check,
            "abc"
        ),
        Ok(JobPage::Found(_))
    ));
    // Posted by another workflow: its id is no job of the run.
    assert_eq!(
        gates_job(
            &jobs(&[(8, "gates-ready", "abc", "failure")]),
            &check,
            "abc"
        ),
        Ok(JobPage::NotHere(1))
    );
    let refused = [
        (jobs(&[(9, "rust", "abc", "success")]), "not `gates-ready`"),
        (jobs(&[(9, "gates-ready", "def", "success")]), "not abc"),
        (
            jobs(&[(9, "gates-ready", "abc", "failure")]),
            "completed/failure",
        ),
        ("{}".to_owned(), "no `jobs`"),
        ("not json".to_owned(), "the jobs of run 700"),
    ];
    for (json, want) in refused {
        let e = gates_job(&json, &check, "abc").unwrap_err();
        assert!(e.contains(want), "want {want:?} in {e:?}");
    }
    // A check run without an id is refused, not counted as the oldest.
    let no_id = serde_json::json!({ "check_runs": [
        {"name": "gates-ready", "head_sha": "abc", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "details_url": "https://github.com/o/r/actions/runs/5/job/1"},
    ]})
    .to_string();
    assert!(
        gates_candidates(&no_id, "abc")
            .unwrap_err()
            .contains("no id")
    );
}

/// CodeRabbit on 1e944d8: `--image` counts only as an argument of `kind create cluster`; a registry with a port
/// does not split the tag.
#[test]
fn images_count_kind_arguments_and_registry_ports() {
    let w = "a:\n  - run: echo Example: --image kindest/node:v1.34.0\n  - run: echo kind create cluster --image kindest/node:v1.36.0\n  - run: test -x kind && kind create cluster --image=kindest/node:v1.35.1 ; echo --image kindest/node:v1.37.0\njobs:\n  b:\n    container:\n      image: registry.example.com:5000/library/postgres:16\n  d:\n    services:\n      pg:\n        image: localhost:5000/postgres:17.2@sha256:abc\n";
    assert_eq!(
        image_versions(&[("w.yml", w)], "kindest/node", 2).unwrap(),
        ["1.35"]
    );
    assert_eq!(
        image_versions(&[("w.yml", w)], "postgres", 1).unwrap(),
        ["16", "17"]
    );
    // CodeRabbit on 4e03512: an image CI runs whose tag gives no version is an error, not left out.
    for img in [
        "registry.example.com:5000/postgres@sha256:abc",
        "postgres",
        "postgres:latest",
        "kindest/node:latest",
    ] {
        let w = format!("jobs:\n  c:\n    container:\n      image: {img}\n");
        let tracked = if img.starts_with("kindest") {
            ("kindest/node", 2)
        } else {
            ("postgres", 1)
        };
        let e = image_versions(&[("w.yml", &w)], tracked.0, tracked.1).unwrap_err();
        assert!(e.contains("no numbered tag"), "{img}: {e}");
    }
    let e = image_versions(
        &[(
            "w.yml",
            "c:\n  run: kind create cluster --image kindest/node:latest\n",
        )],
        "kindest/node",
        2,
    )
    .unwrap_err();
    assert!(e.contains("no numbered tag"), "{e}");
}

/// Fable 06d12cb, finding 1: a `kind create cluster` command over several lines (backslash, folded `run: >`), with
/// a separator glued to a word or a prefix word, still gives its image; one that names no image it can read fails.
#[test]
fn kind_images_are_read_from_the_whole_command() {
    let w = "jobs:\n  k:\n    steps:\n      - run: |\n          kind create cluster \\\n            --image kindest/node:v1.33.1\n      - run: >\n          kind create cluster\n          --image=kindest/node:v1.34.2\n      - run: mkdir x;kind create cluster --image kindest/node:v1.30.0\n      - run: (kind create cluster --image kindest/node:v1.31.0)\n      - run: sudo -E KIND_EXPERIMENTAL_PROVIDER=podman kind create cluster --image kindest/node:v1.32.0\n      - run: time env -i kind create cluster --image 'kindest/node:v1.29.0' # --image kindest/node:v1.20.0\n      - run: echo kind create cluster; printf '%s' --image kindest/node:v1.21.0\n";
    assert_eq!(
        image_versions(&[("w.yml", w)], "kindest/node", 2).unwrap(),
        ["1.29", "1.30", "1.31", "1.32", "1.33", "1.34"]
    );
    for (bad, line) in [
        ("a:\n  - run: kind create cluster --name x\n", "line 2"),
        (
            "a:\n  - run: kind create cluster --image \"$NODE\"\n",
            "line 2",
        ),
        ("a:\n  - run: kind create cluster --image\n", "line 2"),
        (
            "a:\n  - run: |\n      echo start\n      kind create cluster \\\n        --wait 60s\n",
            "line 4",
        ),
    ] {
        let e = image_versions(&[("w.yml", bad)], "kindest/node", 2).unwrap_err();
        assert!(e.starts_with(&format!("w.yml: {line}: ")), "{e}");
        assert!(e.contains("kind create cluster"), "{e}");
    }
    // Fable f4f42ff, nits 1-3: only `run` text is shell; a path to kind, `sudo -u name` and `env -u NAME` are read;
    // a quoted separator splits nothing; `helm/kind-action` gives its `node_image`.
    let w = "jobs:\n  k:\n    steps:\n      - name: kind create cluster\n        run: ./bin/kind create cluster --image kindest/node:v1.28.0\n      - run: sudo -u ci env -u HOME kind create cluster --image kindest/node:v1.27.0\n      - run: echo \"x; kind create cluster\" 'y && kind create cluster'\n      - name: k\n        uses: helm/kind-action@0123456789abcdef0123456789abcdef01234567\n        with:\n          node_image: kindest/node:v1.26.3\n      - uses: helm/kind-action@0123456789abcdef0123456789abcdef01234567\n        with:\n          node_image: 'kindest/node:v1.25.0'\n";
    assert_eq!(
        image_versions(&[("w.yml", w)], "kindest/node", 2).unwrap(),
        ["1.25", "1.26", "1.27", "1.28"]
    );
    for (bad, line, what) in [
        (
            "a:\n  - run: |\n      \"$KIND\" create cluster --image kindest/node:v1.1.0\n",
            "line 3",
            "write the kind command out",
        ),
        (
            "a:\n  - run: |\n      `which kind` create cluster --image kindest/node:v1.1.0\n",
            "line 3",
            "write the kind command out",
        ),
        (
            "a:\n  - run: env -S 'kind create cluster' true\n",
            "line 2",
            "not read",
        ),
        (
            "a:\n  - uses: helm/kind-action@0123456789abcdef0123456789abcdef01234567\n  - with:\n      node_image: kindest/node:v1.2.0\n",
            "line 2",
            "node_image",
        ),
        (
            "a:\n  - uses: helm/kind-action@0123456789abcdef0123456789abcdef01234567\n    with:\n      node_image: ${{ matrix.node }}\n",
            "line 2",
            "node_image",
        ),
    ] {
        let e = image_versions(&[("w.yml", bad)], "kindest/node", 2).unwrap_err();
        assert!(
            e.starts_with(&format!("w.yml: {line}: ")) && e.contains(what),
            "{bad}: {e}"
        );
    }
    // Fable 66fcc91: a YAML-quoted `run` value is one command (1a); a substitution, a quote left open and an escaped
    // quote hide nothing (1b, 1c); `node_image` only under `with:` (C); `sudo -R`, glued `env -S`, a kind action in
    // any case or another kind action (B).
    let w = "jobs:\n  k:\n    steps:\n      - run: \"kind create cluster --image kindest/node:v1.24.0\"\n      - run: echo \\\" x \\\"; kind create cluster --image kindest/node:v1.23.0\n      - run: sudo -R /c kind create cluster --image kindest/node:v1.22.0\n      - uses: Helm/Kind-Action@0123456789abcdef0123456789abcdef01234567\n        with:\n          node_image: kindest/node:v1.20.0\n      - run: echo ok # it's fine\n";
    assert_eq!(
        image_versions(&[("w.yml", w)], "kindest/node", 2).unwrap(),
        ["1.20", "1.22", "1.23", "1.24"]
    );
    for (bad, line, what) in [
        (
            "a:\n  - run: out=\"$(kind create cluster --name t 2>&1)\"\n",
            "line 2",
            "substitution",
        ),
        (
            "a:\n  - run: echo \"$(kind create cluster)\"\n",
            "line 2",
            "substitution",
        ),
        (
            "a:\n  - run: |\n      x=\"`kind create cluster`\"\n",
            "line 3",
            "substitution",
        ),
        (
            "a:\n  - run: \"kind create cluster --name t\"\n",
            "line 2",
            "without `--image`",
        ),
        (
            "a:\n  - run: |\n      echo 'a\n      done'; kind create cluster\n",
            "line 4",
            "still open",
        ),
        (
            "a:\n  - run: echo \\\" ; kind create cluster\n",
            "line 2",
            "without `--image`",
        ),
        (
            "a:\n  - uses: r/retry@0123456789abcdef0123456789abcdef01234567\n    with:\n      command: kind create cluster --image kindest/node:v1.3.0\n",
            "line 4",
            "under `command`",
        ),
        (
            "a:\n  - with:\n      script: |\n        kind create cluster\n    uses: actions/github-script@0123456789abcdef0123456789abcdef01234567\n",
            "line 4",
            "under `script`",
        ),
        (
            "a:\n  - run: env -S'kind create cluster' true\n",
            "line 2",
            "not read",
        ),
        (
            "a:\n  - run: env --split-string='kind create cluster' true\n",
            "line 2",
            "not read",
        ),
        (
            "a:\n  - uses: helm/kind-action@0123456789abcdef0123456789abcdef01234567\n    env:\n      node_image: kindest/node:v1.4.0\n",
            "line 2",
            "node_image",
        ),
        (
            "a:\n  - uses: engineerd/setup-kind@0123456789abcdef0123456789abcdef01234567\n",
            "line 2",
            "other than `helm/kind-action`",
        ),
    ] {
        let e = image_versions(&[("w.yml", bad)], "kindest/node", 2).unwrap_err();
        assert!(
            e.starts_with(&format!("w.yml: {line}: ")) && e.contains(what),
            "{bad}: {e}"
        );
    }
    // Fable 54df124: a kind command behind a command that runs its arguments or inside a string a shell runs is
    // refused (1a, 1c); a double-quoted `run` value has its escapes decoded and its lines read (1b).
    let w = "jobs:\n  k:\n    steps:\n      - run: \"kind create cluster --image \\\"kindest/node:v1.19.0\\\"\"\n      - run: 'kind create cluster --image ''kindest/node:v1.18.0'''\n      - run: \"echo a\\nkind create cluster --image kindest/node:v1.17.0\"\n      - run: echo \"x; kind create cluster\"; printf 'timeout 9 kind create cluster'\n      - uses: someone/kindle-tools@0123456789abcdef0123456789abcdef01234567\n";
    assert_eq!(
        image_versions(&[("w.yml", w)], "kindest/node", 2).unwrap(),
        ["1.17", "1.18", "1.19"]
    );
    for (bad, line, what) in [
        (
            "a:\n  - run: timeout 600 kind create cluster --image kindest/node:v1.5.0\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: time -p kind create cluster\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: if ! retry 3 kind create cluster --image kindest/node:v1.6.0; then exit 1; fi\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: bash -c 'kind create cluster --name t'\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: sudo sh -c \"kind create cluster\"\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: eval \"kind create cluster --image kindest/node:v1.7.0\"\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: kind -v 1 create cluster --image kindest/node:v1.8.0\n",
            "line 2",
            "cannot read",
        ),
        (
            "a:\n  - run: |\n      echo 'start\n      end'; kind create cluster; echo 'again\n      done'\n",
            "line 4",
            "cannot read",
        ),
        (
            "a:\n  - run: \"echo a\\nkind create cluster --name t\"\n",
            "line 2",
            "without `--image`",
        ),
        (
            "a:\n  - run: \"kind create cluster --image kindest/node:v1.9.0\\e\"\n",
            "line 2",
            "YAML escape",
        ),
    ] {
        let e = image_versions(&[("w.yml", bad)], "kindest/node", 2).unwrap_err();
        assert!(
            e.starts_with(&format!("w.yml: {line}: ")) && e.contains(what),
            "{bad}: {e}"
        );
    }
    let e = compat(
        "0.1.0",
        &Support::default(),
        &[("w.yml", "a:\n  - run: kind create cluster\n")],
        None,
    )
    .unwrap_err();
    assert!(e.contains("without `--image`"), "{e}");
}

/// CodeRabbit on 1e944d8: the predecessor is a release of the newest minor released before this one.
#[test]
fn the_predecessor_skips_no_released_minor() {
    let tags = [
        "0.1.0",
        "0.1.3",
        "0.2.0",
        "0.2.1",
        "0.3.0-rc.1",
        "0.3.0",
        "x",
    ];
    assert!(previous_minor_newest("0.3.0", "0.2.1", &tags).is_ok());
    assert!(previous_minor_newest("0.3.0", "0.2.0", &tags).is_ok());
    let e = previous_minor_newest("0.3.0", "0.1.3", &tags).unwrap_err();
    assert!(e.contains("skips the released minor 0.2"), "{e}");
    // The target's own minor and pre-releases do not count; nothing released below is left to the tag check.
    assert!(previous_minor_newest("0.4.0", "0.3.0", &tags).is_ok());
    assert!(previous_minor_newest("0.4.0", "0.2.1", &tags).is_err());
    assert!(previous_minor_newest("0.2.0", "0.1.0", &[]).is_ok());
    assert!(previous_minor_newest("x", "0.1.0", &tags).is_err());
    assert!(previous_minor_newest("0.2.0", "y", &tags).is_err());
}

/// CodeRabbit on 1e944d8: an empty `### Upgrade notes` heading is no upgrade notes.
#[test]
fn upgrade_notes_need_text_under_the_heading() {
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n\n### Upgrade notes\n\n### Fixed\n\n- a\n"
    ));
    assert!(!has_upgrade_notes("## [0.2.0]\n\n### Upgrade notes\n\n"));
    // Fable 06d12cb, nit 3: a bare list marker or an HTML comment is no text.
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n-\n*\n<!-- write here -->\n### Fixed\n- a\n"
    ));
    // CodeRabbit on 4e03512: a comment over several lines is no text either, nor is an unterminated one; text
    // beside a comment is.
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n<!--\nwrite the steps here\n-->\n### Fixed\n- a\n"
    ));
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n<!-- todo\nsteps\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n<!--\nx\n--> run it\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n\n### Upgrade notes\n\n- run it\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n### Fixed\n- a\n### Upgrade notes\nrun it\n"
    ));
}

/// CodeRabbit on 4e03512: the YAML and shell forms that changed what the reader saw.
#[test]
fn kind_commands_are_read_as_yaml_and_bash_give_them() {
    let k = |w: &str| image_versions(&[("w.yml", w)], "kindest/node", 2);
    // An escaped quote does not close a double-quoted value, so the ` #` after it is text, not a comment.
    assert_eq!(
        k("a:\n  run: \"echo \\\" #\\\"; kind create cluster --image kindest/node:v1.34.0\"\n")
            .unwrap(),
        ["1.34"]
    );
    assert_eq!(
        release_workflow::strip_comment(r#"a: "x \" # y" # z"#),
        r#"a: "x \" # y""#
    );
    // A blank line in a folded block is a line break: the `--image` line is a command of its own.
    let folded = "a:\n  run: >\n    kind create cluster\n\n    --image kindest/node:v1.34.0\n";
    assert!(k(folded).unwrap_err().contains("without `--image`"));
    // Bash joins a backslash-newline with nothing in between: `kin\` + `d` is `kind`; the indentation beyond the
    // block's is text, so it still separates words.
    let split =
        "a:\n  run: |\n    kin\\\n    d create cluster \\\n      --image kindest/node:v1.34.0\n";
    assert_eq!(k(split).unwrap(), ["1.34"]);
    let glued = "a:\n  run: |\n    kind create cluster\\\n    --image kindest/node:v1.34.0\n";
    // Joined, that is `kind create cluster--image ..`, a subcommand kind refuses: no cluster, no version.
    assert_eq!(k(glued).unwrap(), Vec::<String>::new());
    // A quoted literal subcommand is the same argument.
    assert_eq!(
        k("a:\n  run: kind 'create' \"cluster\" --image kindest/node:v1.36.0\n").unwrap(),
        ["1.36"]
    );
    // kind runs the last `--image` only.
    let e = k(
        "a:\n  run: kind create cluster --image kindest/node:v1.9.0 --image kindest/node:v1.10.0\n",
    )
    .unwrap_err();
    assert!(e.contains("second `--image"), "{e}");
    // CodeRabbit on 2478589: in a folded block a backslash line and one blank line are a Bash continuation, so the
    // `--image` is kind's; a backslash line folded onto the next text line is an escaped blank (`\ --image`), not
    // the option.
    assert_eq!(
        k("a:\n  run: >\n    kind create cluster \\\n\n    --image kindest/node:v1.34.0\n")
            .unwrap(),
        ["1.34"]
    );
    assert!(
        k("a:\n  run: >\n    kind create cluster \\\n    --image kindest/node:v1.34.0\n")
            .unwrap_err()
            .contains("without `--image`")
    );
    // Two blank lines leave a line break after the joined one: the `--image` line is a command of its own.
    assert!(
        k("a:\n  run: >\n    kind create cluster \\\n\n\n    --image kindest/node:v1.34.0\n")
            .unwrap_err()
            .contains("without `--image`")
    );
    // CodeRabbit on 2478589: a subcommand word that needs expansion is not read; another subcommand with an
    // expanded argument is no cluster.
    let e = k("a:\n  run: kind \"$OP\" cluster --image kindest/node:v1.34.0\n").unwrap_err();
    assert!(e.contains("cannot read"), "{e}");
    assert_eq!(
        k("a:\n  run: kind load docker-image \"$IMG\" --name x\n").unwrap(),
        Vec::<String>::new()
    );
}

/// Fable 4e03512, finding 1: options between `create` and `cluster` (cobra takes kind's persistent flags anywhere
/// among the subcommand words) leave a command the rule cannot read, wrapped or quoted too.
#[test]
fn kind_options_between_the_subcommand_words_are_refused() {
    let k = |w: &str| image_versions(&[("w.yml", w)], "kindest/node", 2);
    for run in [
        "kind create -q cluster",
        "kind create -v 1 cluster --image kindest/node:v1.31.0",
        "kind create --verbosity=1 cluster",
        "true && sudo kind create -q cluster",
        "timeout 600 kind create -q cluster",
        "\"echo a\\nkind create -q cluster\"",
        "./bin/kind create --name x cluster --image kindest/node:v1.31.0",
        // Fable 6215e91, finding 2: a root option's value written apart is no subcommand word.
        "kind -v 1 create \"$C\"",
        "kind --loglevel debug \"$OP\" cluster",
        // Fable 98567ca, nit A: the option as a quoted word, and a short group ending in `v`.
        "kind '-v' 1 create \"$C\"",
        "kind \"--verbosity\" 1 create \"$C\"",
        "kind -qv 1 create \"$C\"",
    ] {
        let e = k(&format!("a:\n  - run: {run}\n")).unwrap_err();
        assert!(
            e.starts_with("w.yml: line 2: ") && e.contains("cannot read"),
            "{run}: {e}"
        );
    }
    // A mention under another key is refused in order with words between, too.
    let e = k("a:\n  - uses: r/retry@0123456789abcdef0123456789abcdef01234567\n    with:\n      command: kind create -q cluster\n").unwrap_err();
    assert!(e.contains("under `command`"), "{e}");
    // Printing it is still fine.
    assert_eq!(
        k("a:\n  - run: echo kind create -q cluster\n").unwrap(),
        Vec::<String>::new()
    );
}

/// Fable 4e03512, nit A: `\xNN`, `\uNNNN` and `\UNNNNNNNN` are decoded; every other unknown escape in a quoted
/// `run` value is refused, whatever it names.
#[test]
fn quoted_run_values_decode_hex_escapes_and_refuse_the_rest() {
    let k = |w: &str| image_versions(&[("w.yml", w)], "kindest/node", 2);
    assert_eq!(
        k("a:\n  - run: \"\\x6bind create cluster --image kindest/node:v1.34.0\"\n").unwrap(),
        ["1.34"]
    );
    assert_eq!(
        k("a:\n  - run: \"\\u006bind create cluster --image kindest/node:v1.35.0\"\n").unwrap(),
        ["1.35"]
    );
    assert_eq!(
        k("a:\n  - run: \"echo a\\x0a\\U0000006bind create cluster --image kindest/node:v1.36.0\"\n")
            .unwrap(),
        ["1.36"]
    );
    for (run, what) in [
        ("\"\\x6bind create cluster\"", "without `--image`"),
        ("\"echo a\\rb\"", "YAML escape `\\r`"),
        ("\"echo \\0\"", "YAML escape `\\0`"),
        ("\"echo \\x6\"", "not a character"),
        ("\"echo \\uD800\"", "not a character"),
        // Fable 6215e91, nit C: a decoded control character other than a line feed or a tab.
        ("\"echo a\\x0db\"", "control character"),
        ("\"ki\\x00nd create cluster\"", "control character"),
        ("\"echo \\u001b\"", "control character"),
    ] {
        let e = k(&format!("a:\n  - run: {run}\n")).unwrap_err();
        assert!(e.contains(what), "{run}: {e}");
    }
}

/// CodeRabbit on 2478589: `container` counts as a job's key only.
#[test]
fn container_counts_under_a_job_only() {
    let p = |w: &str| image_versions(&[("w.yml", w)], "postgres", 1);
    assert_eq!(
        p("env:\n  container: postgres:19\njobs:\n  x:\n    env:\n      container: postgres:18\n    container: postgres:17\n")
            .unwrap(),
        ["17"]
    );
    assert_eq!(
        p("jobs:\n  x:\n    steps:\n      - uses: a/b@c\n        with:\n          container:\n            image: postgres:16\n")
            .unwrap(),
        Vec::<String>::new()
    );
}

/// CodeRabbit on 2478589: a heading inside an HTML comment is no heading, and its text no notes.
#[test]
fn upgrade_notes_inside_a_comment_do_not_count() {
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Upgrade notes\n<!--\n### Upgrade notes\nhidden\n-->\n### Fixed\n- a\n"
    ));
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n<!-- ### Upgrade notes\nhidden -->\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n<!-- note -->\n### Upgrade notes\nrun it\n"
    ));
}

/// Fable 6215e91, finding 1: an image position whose value is an expression is an error, the whole image, its name
/// or its tag alike; an expression elsewhere in the job is not.
#[test]
fn image_expressions_are_refused() {
    let p = |w: &str| image_versions(&[("w.yml", w)], "postgres", 1);
    let matrix = "jobs:\n  a:\n    container:\n      image: postgres:16\n  b:\n    strategy:\n      matrix:\n        pg: ['postgres:17', 'postgres:18']\n    services:\n      pg:\n        image: ${{ matrix.pg }}\n";
    let e = p(matrix).unwrap_err();
    assert!(
        e.starts_with("w.yml: line 11: ") && e.contains("must be written out"),
        "{e}"
    );
    for (w, line) in [
        (
            "jobs:\n  a:\n    container: ${{ matrix.image }}\n",
            "line 3",
        ),
        (
            "jobs:\n  a:\n    container:\n      image: ${{ vars.PG_IMAGE }}\n",
            "line 4",
        ),
        (
            "jobs:\n  a:\n    services:\n      db:\n        image: ghcr.io/x/${{ matrix.db }}:15\n",
            "line 5",
        ),
        (
            "jobs:\n  a:\n    steps:\n      - uses: docker://${{ matrix.image }}\n",
            "line 4",
        ),
    ] {
        let e = p(w).unwrap_err();
        assert!(
            e.starts_with(&format!("w.yml: {line}: ")) && e.contains("expression"),
            "{w}: {e}"
        );
    }
    assert_eq!(
        p("jobs:\n  a:\n    env:\n      image: ${{ matrix.x }}\n    container: postgres:16\n")
            .unwrap(),
        ["16"]
    );
}

/// Fable 6215e91, nit A: a `<!--` in a code span or a fenced block is code, not a comment.
#[test]
fn upgrade_notes_ignore_comment_marks_in_code() {
    assert!(has_upgrade_notes(
        "## [0.2.0]\n### Added\n- write `<!--` once\n### Upgrade notes\nrun it\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n### Added\n```\n<!--\n```\n### Upgrade notes\nrun it\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n### Added\n- ``a ` <!-- b``\n### Upgrade notes\nrun it\n"
    ));
    // A comment after a code span is still a comment; an unclosed backtick is text.
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n- `x`\n### Upgrade notes\n<!-- `y` -->\n"
    ));
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n- a ` b\n### Upgrade notes\n<!-- hidden -->\n"
    ));
}

/// Fable 6215e91, nit B: a run that cannot be read is an error, not skipped; an older counting run of `ci.yml`
/// on the commit that is not completed fails the rule.
#[test]
fn gates_refuse_an_unreadable_run_and_an_unfinished_older_run() {
    let mut api = Api::new()
        .on(LIST, &ok_runs())
        .on(&run_path(701), "not json");
    let e = api.rule().unwrap_err();
    assert!(e.contains("run 701"), "{e}");

    let older = |status: &str| {
        let mut r: serde_json::Value = serde_json::from_str(&run_json(GATES_WORKFLOW)).unwrap();
        r["id"] = serde_json::json!(600);
        r["status"] = serde_json::json!(status);
        serde_json::json!({"total_count": 1, "workflow_runs": [r]}).to_string()
    };
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW)
        .only(RUNS, &older("in_progress"));
    let e = api.rule().unwrap_err();
    assert!(
        e.contains("run 600 of") && e.contains("`in_progress`"),
        "{e}"
    );
    let mut api = with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW)
        .only(RUNS, &older("completed"));
    assert!(api.rule().is_ok());
    // An unfinished older run that does not count (a pull_request run) does not.
    let mut prs: serde_json::Value = serde_json::from_str(&older("queued")).unwrap();
    prs["workflow_runs"][0]["event"] = serde_json::json!("pull_request");
    let mut api =
        with_run(Api::new().on(LIST, &ok_runs()), 1, GATES_WORKFLOW).only(RUNS, &prs.to_string());
    assert!(api.rule().is_ok());
}

/// Fable 98567ca, finding 1: a one- or two-backtick code span ends with its block, so a stray backtick does not
/// hide a comment after a heading or a list item; a fence runs on.
#[test]
fn code_spans_end_with_their_block() {
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Added\n- the ` char\n### Upgrade notes\n<!-- none -->\n### Fixed\n- the ` again\n"
    ));
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n### Added\n- x ` y\n### Upgrade notes\n<!-- use `foo` -->\n"
    ));
    assert!(!has_upgrade_notes(
        "## [0.2.0]\n- a ` b\n\nc ` <!--\n### Upgrade notes\n-->\n"
    ));
    // A span over two lines of one paragraph, and a fence over a blank line, are still code.
    assert!(has_upgrade_notes(
        "## [0.2.0]\n- a `x\n  <!-- y` b\n### Upgrade notes\nrun it\n"
    ));
    assert!(has_upgrade_notes(
        "## [0.2.0]\n```\n<!--\n\n```\n### Upgrade notes\nrun it\n"
    ));
}

/// Fable 98567ca, finding 2: under a job, a container, services, a service or an image written as a flow
/// collection, a block scalar or an expression is an error.
#[test]
fn image_positions_must_be_one_written_value() {
    let p = |w: &str| image_versions(&[("w.yml", w)], "postgres", 1);
    for (w, line) in [
        (
            "jobs:\n  a:\n    services:\n      pg: { image: postgres:17 }\n",
            "line 4",
        ),
        (
            "jobs:\n  a:\n    container: { image: postgres:17 }\n",
            "line 3",
        ),
        (
            "jobs:\n  a:\n    container:\n      image: >-\n        postgres:17\n",
            "line 4",
        ),
        (
            "jobs:\n  a:\n    services: ${{ fromJSON(needs.x.outputs.svc) }}\n",
            "line 3",
        ),
        ("jobs:\n  a:\n    services: [pg]\n", "line 3"),
    ] {
        let e = p(w).unwrap_err();
        assert!(
            e.starts_with(&format!("w.yml: {line}: ")) && e.contains("block keys"),
            "{w}: {e}"
        );
    }
    // Block keys, and the same forms outside a job's image positions, pass.
    assert_eq!(
        p("env:\n  container: { a: b }\njobs:\n  a:\n    services:\n      pg:\n        image: postgres:17\n        options: >-\n          --health-cmd x\n").unwrap(),
        ["17"]
    );
}
