// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the PR policy checks.

use super::*;

#[test]
fn size_counts_tests_at_half_and_skips_generated_files() {
    let numstat = "100\t20\tcrates/a/src/lib.rs\n30\t1\tcrates/a/tests/it.rs\n5000\t0\tCargo.lock\n\
                   900\t0\topenapi.json\n-\t-\tdocs/logo.png\n-\t-\tui/apps/console/tests/screenshots/a.png\n";
    let r = pr_size(numstat);
    assert_eq!(r.counted, 120 + 16);
    assert_eq!(r.test_lines, 31);
    assert_eq!(r.excluded_lines, 5900);
    assert_eq!(r.binaries, vec!["docs/logo.png".to_owned()]);
}

#[test]
fn size_is_a_report_of_any_size() {
    let r = pr_size("250000\t0\tcrates/a/src/lib.rs\n");
    assert_eq!(r.counted, 250_000);
}

#[test]
fn size_follows_renames_to_the_new_path() {
    let r = pr_size("3\t1\tcrates/a/{src => tests}/x.rs\n2\t0\told.rs => .sqlx/q.json\n");
    assert_eq!(r.test_lines, 4);
    assert_eq!(r.excluded_lines, 2);
    assert_eq!(r.counted, 2);
}

/// `rust`, `ui`, `workflows`, `text`, in that order.
fn flags(paths: &[&str]) -> (bool, bool, bool, bool) {
    let c = changes(paths);
    (c.rust, c.ui, c.workflows, c.text)
}

#[test]
fn changes_skip_rust_for_docs_and_ui_only() {
    assert_eq!(
        flags(&["README.md", "changelog.d/x.md", "docs/a.html"]),
        (false, false, false, true)
    );
    assert_eq!(
        flags(&["ui/apps/console/src/x.ts"]),
        (false, true, false, false)
    );
    assert_eq!(flags(&["crates/a/CLAUDE.md"]), (true, false, false, true));
    assert_eq!(
        flags(&[".github/workflows/ci.yml"]),
        (true, false, true, true)
    );
    assert_eq!(flags(&["openapi.json"]), (true, true, false, false));
    assert_eq!(flags(&[]), (true, true, true, true));
}

#[test]
fn changes_scope_the_workflow_and_text_lints_to_their_paths() {
    // Rust source alone: neither lint.
    assert_eq!(flags(&["crates/a/src/lib.rs"]), (true, false, false, false));
    // The lint's own rules live in xtask.
    assert_eq!(
        flags(&["xtask/src/workflow_lint.rs"]),
        (true, false, true, false)
    );
    assert_eq!(
        flags(&[".github/actions/setup/action.yml"]),
        (true, false, true, true)
    );
    // Text: TOML, shell, Python, the onboarding and compose folders, the hooks, the install script.
    for p in [
        "Cargo.toml",
        "crates/a/Cargo.toml",
        ".github/scripts/x.sh",
        "deploy/onboarding/agent.py",
        "deploy/onboarding/new.md",
        "deploy/compose/compose.yml",
        "deploy/install/krishiv",
        ".githooks/pre-commit",
        ".markdownlint-cli2.yaml",
        "_typos.toml",
    ] {
        assert!(flags(&[p]).3, "{p} is a text path");
    }
    for p in [
        "Cargo.lock",
        "crates/a/src/x.rs",
        "ui/apps/console/src/x.ts",
        "openapi.json",
    ] {
        assert!(!flags(&[p]).3, "{p} is not a text path");
    }
    // The ui workflow's own paths: the npm licence list too.
    assert!(flags(&["licensing.toml"]).1);
}

#[test]
fn fragments_are_the_topic_files_of_changelog_d() {
    let paths = [
        "changelog.d/README.md",
        "changelog.d/sub/x.md",
        "changelog.d/a.md",
        "crates/a/src/lib.rs",
        "changelog.d/b.txt",
        "changelog.d/c.md",
    ];
    assert_eq!(fragments(&paths), ["changelog.d/a.md", "changelog.d/c.md"]);
    assert!(fragments(&["docs/x.md"]).is_empty());
}

#[test]
fn changelog_fragment_is_needed_for_crates_and_ui() {
    assert!(changelog_fragment(&["crates/a/src/lib.rs"]).is_err());
    assert!(changelog_fragment(&["ui/x.ts", "changelog.d/README.md"]).is_err());
    assert!(changelog_fragment(&["ui/x.ts", "changelog.d/sub/x.md"]).is_err());
    assert!(changelog_fragment(&["crates/a/src/lib.rs", "changelog.d/store-pools.md"]).is_ok());
    assert!(changelog_fragment(&[".github/workflows/ci.yml", "xtask/src/main.rs"]).is_ok());
}

#[test]
fn a_migration_on_the_base_branch_is_frozen() {
    let shipped = "crates/krishiv-platform-store/migrations/20261201000000_init.sql";
    let errors = frozen_migrations(&["docs/x.md", shipped])
        .err()
        .unwrap_or_default();
    assert!(
        matches!(&errors[..], [e] if e.starts_with(shipped)),
        "{errors:?}"
    );
    assert!(frozen_migrations(&["crates/krishiv-platform-store/src/migrate.rs"]).is_ok());
    assert!(frozen_migrations(&[]).is_ok());
}

const BASE: &[&str] = &[
    "crates/krishiv-platform-store/migrations/20261219220000_flags_tables.sql",
    "crates/krishiv-platform-store/migrations/20261220190000_records_alerts.sql",
];
const LOCKED: &str = "-- SPDX-License-Identifier: AGPL-3.0-only\n/* a block\ncomment */\n\nSET lock_timeout = '5s';\nCREATE TABLE t ();\n";
const DIR: &str = "crates/krishiv-platform-store/migrations/";

fn added(name: &str, text: &str) -> Vec<String> {
    let path = format!("{DIR}{name}");
    new_migrations(BASE, &[(path.as_str(), text)])
        .err()
        .unwrap_or_default()
}

#[test]
fn a_new_migration_is_later_unique_and_sets_its_lock_wait() {
    assert_eq!(
        added("20261221090000_new_table.sql", LOCKED),
        Vec::<String>::new()
    );
    assert!(new_migrations(BASE, &[]).is_ok());
    assert!(new_migrations(&[], &[("m/20261221090000_a.sql", LOCKED)]).is_ok());
}

#[test]
fn a_migration_not_later_than_the_newest_on_the_base_is_refused() {
    let older = added("20261220180000_old.sql", LOCKED);
    assert!(
        matches!(&older[..], [e] if e.contains("not later than the newest")),
        "{older:?}"
    );
    let same = added("20261220190000_records_again.sql", LOCKED);
    assert!(
        matches!(&same[..], [a, b] if a.contains("not later") && b.contains("another migration has the version")),
        "{same:?}"
    );
}

#[test]
fn two_added_migrations_may_not_share_a_version() {
    let one = format!("{DIR}20261221090000_a.sql");
    let two = format!("{DIR}20261221090000_b.sql");
    let errors = new_migrations(BASE, &[(one.as_str(), LOCKED), (two.as_str(), LOCKED)])
        .err()
        .unwrap_or_default();
    assert!(
        matches!(&errors[..], [e] if e.starts_with(&two) && e.contains("another migration")),
        "{errors:?}"
    );
}

#[test]
fn a_migration_is_named_as_sqlx_reads_it() {
    for name in [
        "2026122109_short.sql",
        "20261221090000_Upper.sql",
        "20261221090000_.sql",
        "20261221090000.sql",
        "20261221090000_a.txt",
        "2026122109000x_a.sql",
    ] {
        let errors = added(name, LOCKED);
        assert!(
            matches!(&errors[..], [e] if e.contains("is named <14-digit version>")),
            "{name}: {errors:?}"
        );
    }
}

#[test]
fn a_migration_sets_a_finite_lock_wait_before_anything_else() {
    for text in [
        "CREATE TABLE t ();\n",
        "CREATE TABLE t ();\nSET lock_timeout = '5s';\n",
        "SET lock_timeout = 0;\n",
        "SET lock_timeout = '0';\n",
        "SET lock_timeout = '5weeks';\n",
        "SET lock_timeout = '5';\n",
        "SET statement_timeout = '5s';\n",
        "",
    ] {
        let errors = added("20261221090000_x.sql", text);
        assert!(
            matches!(&errors[..], [e] if e.contains("first statement is not")),
            "{text:?}: {errors:?}"
        );
    }
    for text in [
        "SET lock_timeout = '5s';",
        "set LOCK_TIMEOUT='750ms';\nCREATE TABLE t ();",
        "SET lock_timeout = '5s' ; SET x = 1;",
        "SET lock_timeout = '1min';\n",
    ] {
        assert!(added("20261221090000_x.sql", text).is_empty(), "{text:?}");
    }
}

#[test]
fn a_no_transaction_migration_needs_no_lock_wait() {
    let build = "-- no-transaction\nCREATE INDEX CONCURRENTLY i ON t (a);\n";
    assert!(added("20261221090000_i.sql", build).is_empty());
    // The marker is only sqlx's when it is the first line.
    let late = "-- SPDX\n-- no-transaction\nCREATE INDEX CONCURRENTLY i ON t (a);\n";
    assert_eq!(added("20261221090000_i.sql", late).len(), 1);
}

const GOOD: &str = "\
on:
  pull_request:
jobs:
  a:
    runs-on: ${{ github.event_name != 'pull_request' && github.event_name != 'merge_group' && fromJSON('[\"self-hosted\",\"vps2\"]') || 'ubuntu-latest' }}
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
      - uses: ./.github/actions/local
      - uses: docker://alpine@sha256:0000000000000000000000000000000000000000000000000000000000000000
";

#[test]
fn workflow_lint_accepts_pinned_actions_on_vps2() {
    assert_eq!(workflow_lint("ci.yml", GOOD), Vec::<String>::new());
}

#[test]
fn workflow_lint_accepts_only_actions_of_this_repository_by_the_dollar_form() {
    let with = |uses: &str| GOOD.replace("./.github/actions/local", uses);
    assert_eq!(
        workflow_lint("ci.yml", &with("$/.github/actions/local")),
        Vec::<String>::new()
    );
    for refused in [
        "$/.github/workflows/called.yml",
        "$/.github/actions/",
        "$/.github/actions/../workflows/called.yml",
        "$/elsewhere",
        "$owner/repo@v1",
    ] {
        let errors = workflow_lint("ci.yml", &with(refused));
        assert_eq!(errors.len(), 1, "{refused}: {errors:?}");
        assert!(errors[0].contains("is not pinned"), "{errors:?}");
    }
}

#[test]
fn workflow_lint_refuses_tags_and_other_runners() {
    let text = "on: [push]\njobs:\n  a:\n    runs-on: [self-hosted, big]\n    steps:\n      \
                - uses: actions/checkout@v4\n      - uses: docker://alpine:3\n";
    let errors = workflow_lint("x.yml", text);
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(errors[0].contains("other than vps2"));
    assert!(errors[1].contains("actions/checkout@v4"));
}

#[test]
fn workflow_lint_refuses_pull_request_target_and_vps2_for_strangers() {
    let prt = "on:\n  pull_request_target:\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", prt)[0].contains("pull_request_target is refused"));
    let comment = "on:\n  issue_comment:\n    types: [created]\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    let errors = workflow_lint("x.yml", comment);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("a stranger can start (x.yml:2)"));
    let listed = "on: [push, workflow_run]\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    assert_eq!(workflow_lint("x.yml", listed).len(), 1);
    let perms = "on:\n  push:\npermissions:\n  issues: write\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    assert!(workflow_lint("x.yml", perms).is_empty());
    let hosted = "on:\n  issue_comment:\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", hosted).is_empty());
    // A runner from an expression may be vps2: refused on a stranger's trigger and on a pull request (a fork's
    // would be queued on vps2), fine on a push.
    for runs_on in [
        "${{ matrix.runner }}",
        "${{ vars.RUNNER }}",
        "${{ inputs.runner }}",
    ] {
        for (trigger, refused) in [
            ("issue_comment", true),
            ("workflow_run", true),
            ("pull_request", true),
            ("push", false),
        ] {
            let text = format!(
                "on:\n  {trigger}:\njobs:\n  a:\n    strategy:\n      matrix:\n        runner: [vps2]\n    runs-on: {runs_on}\n"
            );
            let errors = workflow_lint("x.yml", &text);
            assert_eq!(
                errors
                    .iter()
                    .any(|e| e.contains("a runner from an expression")),
                refused,
                "{trigger} {runs_on}: {errors:?}"
            );
        }
    }
}

#[test]
fn workflow_lint_refuses_vps2_for_a_fork_pull_request() {
    let bare = "on:\n  pull_request:\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    let errors = workflow_lint("x.yml", bare);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("x.yml:5: vps2 on a pull_request workflow without"));
    let listed = "on: [pull_request, push]\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    assert_eq!(workflow_lint("x.yml", listed).len(), 1);
    let push = "on:\n  push:\n  merge_group:\njobs:\n  a:\n    runs-on: [self-hosted, vps2]\n";
    assert!(workflow_lint("x.yml", push).is_empty());
    let hosted = "on:\n  pull_request:\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", hosted).is_empty());
}

#[test]
fn workflow_lint_refuses_a_guard_that_sends_the_merge_queue_to_vps2() {
    let queue_arm = "github.event_name != 'merge_group' && ";
    assert!(SAME_REPO_GUARD.contains(queue_arm));
    let job = |runs_on: &str| {
        format!("on:\n  pull_request:\n  merge_group:\njobs:\n  a:\n    runs-on: {runs_on}\n")
    };
    assert!(workflow_lint("x.yml", &job(SAME_REPO_GUARD)).is_empty());
    let errors = workflow_lint("x.yml", &job(&SAME_REPO_GUARD.replace(queue_arm, "")));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("x.yml:6: vps2 on a pull_request workflow without"));
}

#[test]
fn workflow_lint_refuses_a_guard_that_only_contains_the_comparison() {
    let inverted = "on:\n  pull_request:\njobs:\n  a:\n    runs-on: ${{ github.event.pull_request.head.repo.full_name == github.repository && 'ubuntu-latest' || fromJSON('[\"self-hosted\",\"vps2\"]') }}\n";
    let errors = workflow_lint("x.yml", inverted);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("x.yml:5: vps2 on a pull_request workflow without"));
}

#[test]
fn release_identity_needs_the_exact_signer() {
    let good = format!(
        "notes: {} <file>; or {}.\n",
        RELEASE_IDENTITY[0], RELEASE_IDENTITY[1]
    );
    assert!(release_identity("release.yml", &good).is_empty());
    let loose = "--certificate-identity-regexp '^https://github.com/$REPO/' ; gh attestation verify <file> -R $REPO\n";
    let errors = release_identity("release.yml", loose);
    assert_eq!(errors.len(), 3, "{errors:?}");
    let real = include_str!("../../.github/workflows/release.yml");
    assert!(release_identity("release.yml", real).is_empty());
}

#[test]
fn workflow_lint_guards_every_form_of_a_vps2_runner() {
    for runs_on in ["vps2", "[vps2]", "[self-hosted, vps2]"] {
        let text = format!("on:\n  pull_request:\njobs:\n  a:\n    runs-on: {runs_on}\n");
        let errors = workflow_lint("x.yml", &text);
        assert_eq!(errors.len(), 1, "{runs_on}: {errors:?}");
        assert!(errors[0].contains("vps2 on a pull_request workflow without"));
    }
    let block =
        "on:\n  pull_request:\njobs:\n  a:\n    runs-on:\n      - self-hosted\n      - vps2\n";
    let errors = workflow_lint("x.yml", block);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("x.yml:5: vps2 on a pull_request workflow without"));
    let stranger = "on:\n  issue_comment:\njobs:\n  a:\n    runs-on: vps2\n";
    assert!(workflow_lint("x.yml", stranger)[0].contains("a stranger can start"));
}

const CALLED: &str = "\
on:
  workflow_call:
permissions: {}
jobs:
  gate:
    permissions:
      contents: read
  report:
    if: github.event_name == 'schedule'
    permissions:
      issues: write
";

#[test]
fn reusable_permissions_need_every_scope_the_called_jobs_ask_for() {
    let called =
        |path: &str| (path == "./.github/workflows/called.yml").then(|| CALLED.to_string());
    let short = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/called.yml\n    permissions:\n      contents: read\n";
    let errors = reusable_permissions("release.yml", short, &called);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("release.yml:3: job `scans`"));
    assert!(errors[0].contains("job `report` asks for `issues: write`"));
    let full = format!("{short}      issues: write\n");
    assert!(reusable_permissions("release.yml", &full, &called).is_empty());
    let read = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/called.yml\n    permissions:\n      contents: read\n      issues: read\n";
    assert_eq!(reusable_permissions("release.yml", read, &called).len(), 1);
    let all = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/called.yml\n    permissions: write-all\n";
    assert!(reusable_permissions("release.yml", all, &called).is_empty());
    let missing = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/gone.yml\n";
    assert!(reusable_permissions("release.yml", missing, &called)[0].contains("does not exist"));
    let real = include_str!("../../.github/workflows/release.yml");
    let scans = include_str!("../../.github/workflows/security-scans.yml");
    let real_called =
        |path: &str| (path == "./.github/workflows/security-scans.yml").then(|| scans.to_string());
    assert_eq!(
        reusable_permissions("release.yml", real, &real_called),
        Vec::<String>::new()
    );
}

/// Fable review of 0bb2334, finding 1 (a): a called job with no block of its own has the called file's
/// workflow-level `permissions:`, and the call must grant it.
#[test]
fn reusable_permissions_read_the_called_workflow_default() {
    let callee = "on: [workflow_call]\npermissions:\n  issues: write\njobs:\n  report:\n    runs-on: ubuntu-latest\n";
    let called = |path: &str| (path == "./.github/workflows/c.yml").then(|| callee.to_string());
    let short = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/c.yml\n    permissions:\n      contents: read\n";
    let errors = reusable_permissions("release.yml", short, &called);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("job `report` asks for `issues: write`"));
    // The job's own block wins over the workflow default.
    let own = callee.replace(
        "    runs-on:",
        "    permissions:\n      contents: read\n    runs-on:",
    );
    let called_own = |path: &str| (path == "./.github/workflows/c.yml").then(|| own.clone());
    assert!(reusable_permissions("release.yml", short, &called_own).is_empty());
    // `permissions: {}` at the top of the callee asks for nothing.
    let empty =
        "on: [workflow_call]\npermissions: {}\njobs:\n  report:\n    runs-on: ubuntu-latest\n";
    let called_empty =
        |path: &str| (path == "./.github/workflows/c.yml").then(|| empty.to_string());
    assert!(reusable_permissions("release.yml", short, &called_empty).is_empty());
}

/// Finding 1 (b): a flow map is refused, in the caller and in the called file, at job and workflow level.
#[test]
fn reusable_permissions_refuse_a_flow_map() {
    let callee = "on: [workflow_call]\njobs:\n  report:\n    permissions: { issues: write }\n";
    let called = |path: &str| (path == "./.github/workflows/c.yml").then(|| callee.to_string());
    let caller = "on: [push]\njobs:\n  scans:\n    uses: ./.github/workflows/c.yml\n    permissions: write-all\n";
    let errors = reusable_permissions("release.yml", caller, &called);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("./.github/workflows/c.yml:4: write `permissions` as a block"));
    let top = "on: [push]\npermissions: { contents: read }\njobs:\n  build:\n    runs-on: ubuntu-latest\n";
    let errors = reusable_permissions("ci.yml", top, &called);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("ci.yml:2: write `permissions` as a block"));
}

/// The nit of 0bb2334: a calling job with no block of its own grants the caller's workflow-level permissions.
#[test]
fn reusable_permissions_read_the_caller_workflow_default() {
    let callee = "on: [workflow_call]\njobs:\n  report:\n    permissions:\n      issues: write\n";
    let called = |path: &str| (path == "./.github/workflows/c.yml").then(|| callee.to_string());
    let caller = "on: [push]\npermissions:\n  issues: write\njobs:\n  scans:\n    uses: ./.github/workflows/c.yml\n";
    assert_eq!(
        reusable_permissions("release.yml", caller, &called),
        Vec::<String>::new()
    );
    let low = caller.replace("issues: write", "issues: read");
    assert_eq!(reusable_permissions("release.yml", &low, &called).len(), 1);
}

#[test]
fn workflow_lint_reads_block_and_flow_runs_on() {
    // A block list of labels, judged whole.
    let block = "on:\n  issue_comment:\njobs:\n  a:\n    runs-on:\n      - self-hosted\n      - vps2\n    steps: []\n";
    let errors = workflow_lint("x.yml", block);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(
        "x.yml:5: a runner of ours (vps2 or Celesto) on a workflow a stranger can start"
    ));
    let other = "on: [push]\njobs:\n  a:\n    runs-on:\n      - self-hosted\n\n      # note\n      - big-box\n    steps: []\n";
    let errors = workflow_lint("x.yml", other);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("other than vps2 (`self-hosted big-box`)"));
    // A runner group, in the block or the flow form, is refused even with vps2 among its labels.
    let group = "on: [push]\njobs:\n  a:\n    runs-on:\n      group: ours\n      labels: [vps2]\n";
    assert!(workflow_lint("x.yml", group)[0].contains("other than vps2"));
    let flow = "on: [push]\njobs:\n  a:\n    runs-on: {group: ours, labels: [self-hosted, vps2]}\n";
    assert_eq!(workflow_lint("x.yml", flow).len(), 1);
    // The block ends where the indentation returns: a later key is not part of it.
    let ends = "on: [push]\njobs:\n  a:\n    runs-on:\n      - ubuntu-latest\n    env:\n      X: self-hosted\n";
    assert!(workflow_lint("x.yml", ends).is_empty());
    let vps2 = "on: [push]\njobs:\n  a:\n    runs-on:\n      - self-hosted\n      - vps2\n";
    assert!(workflow_lint("x.yml", vps2).is_empty());
}

#[test]
fn workflow_lint_checks_composite_action_pins() {
    let action = "name: setup\nruns:\n  using: composite\n  steps:\n    - uses: actions/cache@v4\n    - uses: ./local\n";
    let errors = workflow_lint(".github/actions/setup/action.yml", action);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("action.yml:5: `actions/cache@v4` is not pinned"));
}

#[test]
fn the_repository_workflows_and_actions_pass_the_lint() {
    let root = crate::files::test_root();
    assert_eq!(crate::policy_cmd::workflow_lint(&root), Ok(()));
}

#[test]
fn workflow_lint_ignores_comments() {
    assert!(workflow_lint("x.yml", "# pull_request_target is refused\non: [push]\n").is_empty());
}

/// Test accounts: the id is the login's position in this list plus one, so a login keeps one id across a test.
fn acct(login: &str) -> Account {
    const IDS: [&str; 7] = [
        "alice",
        "bob",
        "mallory",
        "eve",
        "x",
        "techgopal",
        "shehatathe",
    ];
    let lower = login.to_ascii_lowercase();
    let id = match lower.as_str() {
        "techgopal" => 44_522_021,
        "shehatathe" => 343_708_768,
        "web-flow" => WEB_FLOW_ID,
        other => IDS
            .iter()
            .position(|l| *l == other)
            .map_or(999, |p| p as u64 + 1),
    };
    Account::new(id, login)
}

fn commit(sha: &str, login: Option<&str>) -> Commit {
    Commit {
        sha: sha.to_owned(),
        author: login.map(acct),
        committer: login.map(acct),
        co_authors: Vec::new(),
    }
}

fn input<'a>(opener: &'a Account, commits: &'a [Commit]) -> ClaInput<'a> {
    ClaInput {
        opener,
        commits,
        expected: commits.len(),
    }
}

fn allow_list() -> BTreeSet<u64> {
    parse_allow_list(
        "techgopal 44522021 2026-11-28 owner, private phase\n# comment\nshehatathe 343708768 2026-11-28 author\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"))
}

fn signed(json: &str) -> BTreeSet<u64> {
    parse_signed(json).unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn cla_passes_signed_and_allowed_identities() {
    let signed = signed(
        r#"{"individual": [{"login": "Alice", "id": 1}], "corporate": {"Acme": [{"login": "bob", "id": 2}]}}"#,
    );
    let commits = [
        commit("1", Some("alice")),
        commit("2", Some("BOB")),
        commit("3", Some("TechGopal")),
        commit("4", Some("shehatathe")),
    ];
    let v = cla_verdict(&input(&acct("TechGopal"), &commits), &signed, &allow_list());
    assert!(v.passes(), "{v:?}");
    assert!(
        v.description()
            .starts_with("the PR opener and every commit")
    );
    // A signed outside opener with signed commits passes without the allow list.
    let v = cla_verdict(
        &input(&acct("alice"), &commits[..2]),
        &signed,
        &allow_list(),
    );
    assert!(v.passes(), "{v:?}");
}

#[test]
fn cla_matches_ids_not_logins() {
    // `alice` signed as id 1, renamed her account, and someone else registered the freed login `alice`.
    let signed = signed(r#"{"individual": [{"login": "alice", "id": 1}]}"#);
    let impostor = Account::new(500, "alice");
    let commits = [Commit {
        sha: "1".to_owned(),
        author: Some(impostor.clone()),
        committer: Some(impostor.clone()),
        co_authors: Vec::new(),
    }];
    let v = cla_verdict(&input(&impostor, &commits), &signed, &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["alice"]);
    // The same for the allow list: a freed `techgopal` login under another id is no allowed opener.
    let fake = Account::new(501, "techgopal");
    let commits = [commit("1", Some("techgopal"))];
    let v = cla_verdict(&input(&fake, &commits), &BTreeSet::new(), &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["techgopal"]);
    // And the renamed signer still passes under her new login.
    let renamed = Account::new(1, "alice-new");
    let commits = [Commit {
        sha: "1".to_owned(),
        author: Some(renamed.clone()),
        committer: Some(renamed.clone()),
        co_authors: Vec::new(),
    }];
    assert!(cla_verdict(&input(&renamed, &commits), &signed, &allow_list()).passes());
}

#[test]
fn cla_fails_an_unsigned_or_unlinked_author() {
    let none = BTreeSet::new();
    let commits = [commit("1", Some("mallory")), commit("2", Some("mallory"))];
    let v = cla_verdict(&input(&acct("mallory"), &commits), &none, &none);
    assert_eq!(v.unsigned.len(), 1);
    assert!(v.description().contains("not signed: mallory"));
    let commits = [commit("abc", None)];
    let v = cla_verdict(&input(&acct("techgopal"), &commits), &none, &allow_list());
    assert!(!v.passes());
    assert!(v.description().contains("no GitHub account"));
    assert!(v.description().chars().count() <= 140);
}

#[test]
fn cla_does_not_trust_an_allowed_identity_behind_an_unsigned_opener() {
    // The commits use the owner's public noreply email, so GitHub links them to an allowed account; the opener, whom
    // GitHub authenticates, has signed nothing (the gate proof's planted case).
    let commits = [commit("1", Some("techgopal"))];
    let v = cla_verdict(
        &input(&acct("mallory"), &commits),
        &BTreeSet::new(),
        &allow_list(),
    );
    assert!(!v.passes());
    assert_eq!(
        v.unsigned.iter().collect::<Vec<_>>(),
        ["mallory", "techgopal"]
    );
    // Even a signed opener cannot vouch for an allowed identity that has not signed.
    let signed = signed(r#"{"individual": [{"login": "mallory", "id": 3}]}"#);
    let v = cla_verdict(&input(&acct("mallory"), &commits), &signed, &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["techgopal"]);
}

#[test]
fn cla_checks_committers_and_co_authors() {
    let signed = signed(r#"{"individual": [{"login": "alice", "id": 1}]}"#);
    let alice = acct("alice");
    let mut c = commit("1", Some("alice"));
    c.committer = Some(acct("eve"));
    let v = cla_verdict(&input(&alice, &[c.clone()]), &signed, &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["eve"]);
    // GitHub's web-flow commits web merges and squashes; it is no person.
    c.committer = Some(acct("web-flow"));
    assert!(cla_verdict(&input(&alice, &[c.clone()]), &signed, &allow_list()).passes());
    // As an author, web-flow is not skipped (the author email can be set to its noreply address).
    let mut w = c.clone();
    w.author = Some(acct("web-flow"));
    let v = cla_verdict(&input(&alice, &[w]), &signed, &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["web-flow"]);
    c.co_authors = co_authors("fix\n\nCo-authored-by: Eve <4+Eve@users.noreply.github.com>\n");
    let v = cla_verdict(&input(&alice, &[c.clone()]), &signed, &allow_list());
    assert_eq!(v.unsigned.iter().collect::<Vec<_>>(), ["eve"]);
    c.co_authors = co_authors("fix\n\nco-authored-by: Someone <someone@example.com>\n");
    let v = cla_verdict(&input(&alice, &[c]), &signed, &allow_list());
    assert_eq!(v.unlinked, ["1"]);
}

#[test]
fn co_author_trailers_give_noreply_accounts_with_an_id() {
    let msg = "x\n\nCo-authored-by: A <1+Alice@users.noreply.github.com>\nCo-Authored-By: B <bob@users.noreply.github.com>\nCo-authored-by: C <c@example.com>\nCo-authored-by: D <x+d@users.noreply.github.com>\nSigned-off-by: D <d@x>\n";
    assert_eq!(
        co_authors(msg),
        [Some(Account::new(1, "alice")), None, None, None]
    );
}

#[test]
fn cla_fails_an_incomplete_commit_list() {
    let signed = signed(r#"{"individual": [{"login": "alice", "id": 1}]}"#);
    let alice = acct("alice");
    let v = cla_verdict(&input(&alice, &[]), &signed, &allow_list());
    assert!(!v.passes());
    assert!(v.description().contains("no commits"));
    let commits = [commit("1", Some("alice"))];
    let short = ClaInput {
        opener: &alice,
        commits: &commits,
        expected: 2,
    };
    assert!(
        cla_verdict(&short, &signed, &allow_list())
            .description()
            .contains("read 1 of the PR's 2")
    );
    let long = ClaInput {
        opener: &alice,
        commits: &commits,
        expected: MAX_PR_COMMITS + 1,
    };
    assert!(
        cla_verdict(&long, &signed, &allow_list())
            .description()
            .contains("squash or split")
    );
}

#[test]
fn parse_commits_reads_author_committer_and_trailers() {
    let json = r#"[[{"sha":"a1","author":{"login":"Alice","id":1},"committer":{"login":"web-flow","id":19864447},
        "commit":{"message":"m\n\nCo-authored-by: B <2+bob@users.noreply.github.com>"}},
        {"sha":"b2","author":null,"committer":{"login":"no-id"},"commit":{"message":"n"}}]]"#;
    let c = parse_commits(json).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].author, Some(Account::new(1, "alice")));
    assert_eq!(c[0].committer, Some(Account::new(WEB_FLOW_ID, "web-flow")));
    assert_eq!(c[0].co_authors, [Some(Account::new(2, "bob"))]);
    assert_eq!(c[1].author, None);
    assert_eq!(c[1].committer, None);
    assert!(parse_commits(r#"[{"sha":"x"}]"#).is_err());
}

#[test]
fn signed_json_needs_ids() {
    assert!(parse_signed(r#"{"individual": ["alice"]}"#).is_err());
    assert!(parse_signed(r#"{"individual": [{"login": "alice"}]}"#).is_err());
    assert!(parse_signed(r#"{"individual": {}}"#).is_err());
    assert!(parse_signed("not json").is_err());
    assert_eq!(signed("{}"), BTreeSet::new());
}

#[test]
fn allow_list_lines_need_an_id_a_date_and_a_reason() {
    assert!(parse_allow_list("techgopal\n").is_err());
    assert!(parse_allow_list("techgopal 2026-11-28 x\n").is_err());
    assert!(parse_allow_list("techgopal 44522021 28-11-2026 x\n").is_err());
    assert!(parse_allow_list("techgopal 44522021 2026-11-28\n").is_err());
    assert_eq!(
        parse_allow_list("techgopal 44522021 2026-11-28 x\n")
            .unwrap_or_else(|e| unreachable!("{e}")),
        BTreeSet::from([44_522_021])
    );
}

#[test]
fn the_repository_allow_list_parses() {
    let text = std::fs::read_to_string(crate::files::test_root().join("cla/allow-list.txt"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        parse_allow_list(&text).unwrap_or_else(|e| unreachable!("{e}")),
        BTreeSet::from([44_522_021, 343_708_768])
    );
}

#[test]
fn commits_json_reads_pages_and_null_authors() {
    let pages = r#"[[{"sha": "a", "author": {"login": "x", "id": 5}, "committer": {"login": "x", "id": 5}, "commit": {"message": "m"}}],
        [{"sha": "b", "author": null, "committer": null, "commit": {"message": "m"}}]]"#;
    assert_eq!(
        parse_commits(pages).unwrap_or_else(|e| unreachable!("{e}")),
        vec![commit("a", Some("x")), commit("b", None)]
    );
    assert!(parse_commits(r#"[{"author": null}]"#).is_err());
}

#[test]
fn deny_ignores_need_a_reason_with_a_future_look_again_date() {
    let ok = "[advisories]\nignore = [{ id = \"RUSTSEC-2026-0001\", reason = \"no fix yet; look again 2026-12-31\" }]\n";
    assert!(deny_ignores(ok, "2026-11-28").is_empty());
    assert!(deny_ignores(ok, "2027-01-01")[0].contains("has passed"));
    let bare = "[advisories]\nignore = [\"RUSTSEC-2026-0001\"]\n";
    assert!(deny_ignores(bare, "2026-11-28")[0].contains("needs `{ id, reason }`"));
    let undated = "[advisories]\nignore = [{ id = \"R\", reason = \"later\" }]\n";
    assert!(deny_ignores(undated, "2026-11-28")[0].contains("look again YYYY-MM-DD"));
    assert!(deny_ignores("[advisories]\nversion = 2\n", "2026-11-28").is_empty());
}

#[test]
fn today_is_a_date() {
    let today = today_utc();
    assert!(is_date(&today), "{today}");
    assert!(today.as_str() > "2026-01-01");
}

#[test]
fn workflow_lint_takes_the_cla_guard_on_its_stranger_triggers() {
    let guarded = format!(
        "on:\n  workflow_run:\n    workflows: [ci]\n  issue_comment:\njobs:\n  cla:\n    runs-on: {CLA_GUARD}\n"
    );
    assert_eq!(workflow_lint("cla.yml", &guarded), Vec::<String>::new());
    // Any other form, or the guard beside another vps2 job, is still refused.
    let bare = "on:\n  workflow_run:\njobs:\n  cla:\n    runs-on: [self-hosted, vps2]\n";
    assert!(workflow_lint("cla.yml", bare)[0].contains("a stranger can start"));
    let both = format!("{guarded}  other:\n    runs-on: [self-hosted, vps2]\n");
    assert!(workflow_lint("cla.yml", &both)[0].contains("a stranger can start"));
    let loose = guarded.replace("MEMBER", "NONE");
    assert!(workflow_lint("cla.yml", &loose)[0].contains("a stranger can start"));
    // The guard before C-2 (vps2 for a member's run even once the repository is public) is refused.
    let public_on_vps2 = guarded.replace("github.event.repository.private && ", "");
    assert_ne!(public_on_vps2, guarded);
    assert!(workflow_lint("cla.yml", &public_on_vps2)[0].contains("a stranger can start"));
    // The guard is no pull-request guard.
    let pr = format!("on:\n  pull_request:\njobs:\n  a:\n    runs-on: {CLA_GUARD}\n");
    assert!(workflow_lint("x.yml", &pr)[0].contains("without"));
    // Only cla.yml may use it: another comment workflow could check out the PR head.
    let comment = format!("on:\n  issue_comment:\njobs:\n  bench:\n    runs-on: {CLA_GUARD}\n");
    assert!(workflow_lint(".github/workflows/x.yml", &comment)[0].contains("a stranger can start"));
    assert_eq!(
        workflow_lint(".github/workflows/cla.yml", &comment),
        Vec::<String>::new()
    );
}

#[test]
fn workflow_lint_takes_the_cla_guard_only_over_default_branch_checkouts() {
    let job = format!(
        "on:\n  workflow_run:\n    workflows: [ci]\njobs:\n  cla:\n    runs-on: {CLA_GUARD}\n    steps:\n"
    );
    let pin = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1";
    let default_ref = "          ref: ${{ github.event.repository.default_branch }}\n";
    // The `- uses:` form and the `- name:` then `uses:` form, each with the default branch: passes.
    let good = format!(
        "{job}      - uses: {pin} # v7\n        with:\n  {default_ref}          persist-credentials: false\n      - name: again\n        uses: {pin}\n        with:\n  {default_ref}      - run: echo ok\n"
    );
    assert_eq!(workflow_lint("cla.yml", &good), Vec::<String>::new());
    // A checkout of the PR head (or of no named ref) is refused, naming the checkout's line.
    let head = good.replacen(
        "ref: ${{ github.event.repository.default_branch }}",
        "ref: ${{ github.event.workflow_run.head_sha }}",
        1,
    );
    let errors = workflow_lint("cla.yml", &head);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("needs every checkout") && errors[0].contains("cla.yml:8"),
        "{errors:?}"
    );
    let bare = format!("{job}      - uses: {pin}\n      - run: echo ok\n");
    assert!(workflow_lint("cla.yml", &bare)[0].contains("needs every checkout"));
    // Another repository (a fork's default branch), a ref under `env:`, and a flow-style step are refused too.
    let fork = good.replacen(
        "          persist-credentials: false\n",
        "          repository: ${{ github.event.workflow_run.head_repository.full_name }}\n",
        1,
    );
    assert!(workflow_lint("cla.yml", &fork)[0].contains("needs every checkout"));
    let env = format!("{job}      - uses: {pin}\n        env:\n  {default_ref}");
    assert!(workflow_lint("cla.yml", &env)[0].contains("needs every checkout"));
    let flow = format!("{job}      - {{ uses: {pin}, with: {{ ref: main }} }}\n");
    assert!(workflow_lint("cla.yml", &flow)[0].contains("needs every checkout"));
    // The ref of the NEXT step does not count for this one.
    let next = format!("{job}      - uses: {pin}\n      - name: x\n        with:\n  {default_ref}");
    assert!(workflow_lint("cla.yml", &next)[0].contains("needs every checkout"));
}

#[test]
fn workflow_lint_refuses_a_colon_in_a_plain_step_name() {
    let bad = "on:\n  push:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - name: build (TA5.3 (a): x)\n        run: true\n";
    let errors = workflow_lint("x.yml", bad);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("x.yml:7: "), "{errors:?}");
    assert!(errors[0].contains("not valid YAML"), "{errors:?}");
    let fixed = bad.replace("(a): x", "(a), x");
    assert_eq!(workflow_lint("x.yml", &fixed), Vec::<String>::new());
    let quoted = bad.replace(
        "name: build (TA5.3 (a): x)",
        "name: \"build (TA5.3 (a): x)\"",
    );
    assert_eq!(workflow_lint("x.yml", &quoted), Vec::<String>::new());
    let job_name =
        "name: ci\non:\n  push:\njobs:\n  a:\n    name: a: b\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", job_name)[0].contains("not valid YAML"));
}

#[test]
fn workflow_lint_reads_a_name_up_to_its_comment() {
    let job = "on:\n  push:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n";
    let commented = format!("{job}      - name: a step # see: b\n");
    assert!(workflow_lint("x.yml", &commented).is_empty());
    let colon = format!("{job}      - name: a step: b # c\n");
    let errors = workflow_lint("x.yml", &colon);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("not valid YAML"), "{errors:?}");
}

#[test]
fn workflow_lint_takes_the_celesto_guard_on_trusted_runs_only() {
    let job = |on: &str, runs_on: &str| format!("on:\n{on}jobs:\n  a:\n    runs-on: {runs_on}\n");
    // The exact guard on a pull_request workflow: no error.
    let guarded = job("  pull_request:\n  push:\n  merge_group:\n", CELESTO_GUARD);
    assert!(
        workflow_lint("x.yml", &guarded).is_empty(),
        "{:?}",
        workflow_lint("x.yml", &guarded)
    );
    // A Celesto label any other way: a literal, a flow list, a guard without the fork arm, a matrix value.
    for other in [
        "celesto-memory",
        "[celesto-memory]",
        "${{ vars.KRISHIV_CELESTO != 'off' && 'celesto-memory' || 'ubuntu-latest' }}",
        "Celesto-Memory",
    ] {
        let errors = workflow_lint("x.yml", &job("  push:\n", other));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("x.yml:5: a Celesto runner other than as")),
            "{other}: {errors:?}"
        );
    }
    let matrix = "on:\n  push:\njobs:\n  a:\n    strategy:\n      matrix:\n        r: [celesto-memory]\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", matrix)[0].contains("x.yml:7: a Celesto runner other than as"));
    // Never on a workflow a stranger can start, guard or not.
    let stranger = job("  issue_comment:\n", CELESTO_GUARD);
    let errors = workflow_lint("x.yml", &stranger);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("a runner of ours (vps2 or Celesto) on a workflow a stranger can start")
    );
    // A composite action picks no runner, so it may match Celesto's runner names.
    let action = "runs:\n  using: composite\n  steps:\n    - run: |\n        case \"$RUNNER_NAME\" in celesto-*) ;; esac\n";
    assert!(workflow_lint(".github/actions/setup/action.yml", action).is_empty());
    // A comment may name it.
    let comment = "on:\n  push:\n# The light jobs go to celesto-memory.\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
    assert!(workflow_lint("x.yml", comment).is_empty());
}

#[test]
fn the_celesto_guard_sends_forks_away_and_falls_back_to_a_hosted_runner() {
    // Its three arms, in order: a fork's pull request first, then the trusted events while the variable is not `off`,
    // then a GitHub-hosted runner for everything else (vps2 was shut down on 2026-12-15).
    let fork = "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest'";
    let trusted = "vars.KRISHIV_CELESTO != 'off' && contains(fromJSON('[\"pull_request\",\"push\",\"merge_group\"]'), github.event_name) && 'celesto-memory'";
    assert_eq!(
        CELESTO_GUARD,
        format!("${{{{ {fork} || {trusted} || 'ubuntu-latest' }}}}")
    );
    // ci.yml uses it on 11 light jobs and pr-policy.yml on its one; the rest of ci.yml's runners are GitHub-hosted.
    for (name, text, jobs) in [
        (".github/workflows/ci.yml", CI, 11),
        (".github/workflows/pr-policy.yml", PR_POLICY, 1),
    ] {
        let guarded = text
            .lines()
            .filter(|l| {
                l.trim_start().strip_prefix("runs-on:").map(str::trim) == Some(CELESTO_GUARD)
            })
            .count();
        assert_eq!(guarded, jobs, "{name}");
        assert!(workflow_lint(name, text).is_empty(), "{name}");
    }
}

const CI: &str = include_str!("../../.github/workflows/ci.yml");
const PR_POLICY: &str = include_str!("../../.github/workflows/pr-policy.yml");

/// The lines of one job, without its name; empty when the job is missing, so an assertion on it fails.
fn job_of(workflow: &str, job: &str) -> String {
    let (_, body) = workflow
        .split_once(&format!("\n  {job}:\n"))
        .unwrap_or_default();
    body.lines()
        .take_while(|l| l.is_empty() || l.starts_with("   "))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The `on:` block of a workflow, without its comments.
fn triggers(workflow: &str) -> String {
    let (_, body) = workflow.split_once("\non:\n").unwrap_or_default();
    body.lines()
        .take_while(|l| l.starts_with(' '))
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The merge queue ran the whole gate on the commit that a push to main brings, so the push starts nothing. An edit or
/// a label reruns the pull request policy alone: in ci.yml it would cancel the running gate.
#[test]
fn a_push_an_edit_or_a_label_does_not_start_the_gate() {
    let gate = triggers(CI);
    assert!(gate.contains(
        "    types: [opened, synchronize, reopened, ready_for_review, converted_to_draft]\n"
    ));
    assert!(gate.contains("  merge_group:\n"));
    assert!(!gate.contains("  push:"), "{gate}");
    let policy = triggers(PR_POLICY);
    assert!(
        policy.contains("    types: [opened, synchronize, reopened, edited, labeled, unlabeled]\n")
    );
    let codeql = triggers(include_str!("../../.github/workflows/codeql.yml"));
    assert!(codeql.contains("  schedule:\n") && !codeql.contains("  push:"));
}

/// The ruleset names `gates-ready` alone, so the gate itself must need the policy workflow's job, under its name there.
#[test]
fn gates_ready_needs_the_pull_request_policy() {
    let policy = job_of(PR_POLICY, "pr-policy");
    // The script's own cases (which verdicts pass, the queue's pull requests, the label `release`) run there.
    for script in ["check-ai-attribution.sh", "pr-policy-result-test.sh"] {
        assert!(policy.contains(script), "{script}");
    }
    let result = job_of(CI, "pr-policy-result");
    for line in [
        "if: github.event_name == 'merge_group' || github.event_name == 'pull_request' && needs.changes.outputs.heavy == 'true'",
        "HEAD_SHA: ${{ github.event.pull_request.head.sha }}",
        "GROUP_SHA: ${{ github.event.merge_group.head_sha }}",
        r#"run: .github/scripts/pr-policy-result.sh "$EVENT""#,
    ] {
        assert!(result.contains(line), "{line}");
    }
    let gates = job_of(CI, "gates-ready");
    assert!(gates.contains("osv, pr-policy-result, migrations-queue,"));
    assert!(gates.contains(r#"jobs="secrets private-terms pr-policy-result osv "#));
}

/// The queue and nightly need the whole gate.
#[test]
fn the_queue_and_nightly_need_the_heavy_jobs() {
    let not_on_a_draft =
        "${{ github.event_name != 'pull_request' || github.event.pull_request.draft != true }}";
    for output in ["full", "heavy"] {
        let line = format!("      {output}: {not_on_a_draft}\n");
        assert!(CI.contains(&line), "{output}");
    }
    let gates = job_of(CI, "gates-ready");
    let heavy = r#"if [ "$(echo "$NEEDS" | jq -r '.changes.outputs.heavy')" != true ]; then"#;
    assert!(gates.contains(heavy));
    let queue = gates
        .split_once("\n          else\n")
        .and_then(|(_, rest)| rest.split_once("\n          fi\n"))
        .map(|(branch, _)| branch)
        .unwrap_or_default();
    let jobs = r#"jobs="rust openapi generated private-terms machete""#;
    let base_relative =
        r#"[ "$EVENT" = merge_group ] && jobs="$jobs migrations-queue pr-policy-result""#;
    let console = r#"[ "$EVENT" = merge_group ] && jobs="$jobs console-on-engine""#;
    let expected = format!("{jobs}\n            {base_relative}\n            {console}");
    assert!(queue.trim_end().ends_with(&expected), "{queue}");
    // The queue's migration rules run against the queue's base, and the gate waits for them.
    assert!(gates.contains("migrations-queue, console-on-engine,"));
    let job = job_of(CI, "migrations-queue");
    for line in [
        "if: github.event_name == 'merge_group'",
        "fetch-depth: 0",
        "BASE_SHA: ${{ github.event.merge_group.base_sha }}",
        r#"xtask.sh migrations --base "$BASE_SHA""#,
        r#"xtask.sh frozen-migrations --base "$BASE_SHA""#,
    ] {
        assert!(job.contains(line), "{line}");
    }
}

/// The Playwright run leaves pull requests (owner, 2026-12-26), except into `release/*`, which has no merge queue; the
/// queue and nightly need it.
#[test]
fn the_console_e2e_runs_in_the_queue_and_not_on_a_pull_request() {
    let switch = "      e2e: ${{ github.event_name != 'pull_request' || github.event.pull_request.draft != true && startsWith(github.base_ref, 'release/') }}\n";
    assert!(CI.contains(switch));
    assert!(job_of(CI, "ui").contains("      e2e: ${{ needs.changes.outputs.e2e == 'true' }}\n"));
    let ui = include_str!("../../.github/workflows/ui.yml");
    assert!(job_of(ui, "e2e").contains("    if: inputs.e2e\n"));
    let gates = job_of(CI, "gates-ready");
    assert!(gates.contains(
        "for out in rust ui heavy e2e docs integration kubernetes osv semgrep workflows text; do"
    ));
    let needed = r#"if [ "$(echo "$NEEDS" | jq -r '.changes.outputs.e2e')" = true ] && [ "$(echo "$NEEDS" | jq -r '.changes.outputs.ui')" = true ]; then"#;
    assert!(gates.contains(needed));
}

/// rust-docs leaves pull requests the same way (owner, 2026-12-26). The Kubernetes tests leave the queue (owner,
/// 2026-12-27): they run on a ready pull request that changes the chart or the Kubernetes backend, on a push to main and
/// nightly.
#[test]
fn rust_docs_run_in_the_queue_and_the_kubernetes_tests_outside_it() {
    let docs = "      docs: ${{ github.event_name != 'pull_request' || github.event.pull_request.draft != true && startsWith(github.base_ref, 'release/') }}\n";
    assert!(CI.contains(docs));
    let rust_docs = job_of(CI, "rust-docs");
    assert!(rust_docs.contains("needs.changes.outputs.docs == 'true'"));
    let changes = job_of(CI, "changes");
    for line in [
        "            kubernetes=false\n",
        "            kubernetes=true\n",
        "              kubernetes=false\n",
        r#"if [ "$READY_PR" = true ]; then kubernetes=$(.github/scripts/k8s-paths.sh "$base"); fi"#,
        r#"printf 'kubernetes=%s\n%s\n' "$kubernetes" "$repeat" | tee -a "$GITHUB_OUTPUT""#,
    ] {
        assert!(changes.contains(line), "{line}");
    }
    let kubernetes = job_of(CI, "kubernetes");
    assert!(kubernetes.contains("    if: needs.changes.outputs.kubernetes == 'true'\n"));
    assert!(kubernetes.contains("    uses: ./.github/workflows/kubernetes.yml\n"));
    let called = include_str!("../../.github/workflows/kubernetes.yml");
    assert!(!called.contains("pull_request"));
    let main = include_str!("../../.github/workflows/kubernetes-main.yml");
    assert!(main.contains("on:\n  push:\n    branches: [main]\n"));
    assert!(job_of(main, "kubernetes").contains("    uses: ./.github/workflows/kubernetes.yml\n"));
    let gates = job_of(CI, "gates-ready");
    let needs = gates.lines().find(|l| l.starts_with("    needs: ["));
    let needs = needs.unwrap_or_default();
    assert!(needs.contains(" rust-docs,") && needs.contains(" kubernetes]"));
    for line in [
        r#"if [ "$docs" = true ]; then"#,
        r#"[ "$rust" = true ] && jobs="$jobs rust-docs""#,
        "for pair in workflows:workflow-lint text:text-lint ui:ui kubernetes:kubernetes osv:osv semgrep:semgrep; do",
    ] {
        assert!(gates.contains(line), "{line}");
    }
}

/// The integration tests run in shards in the queue, nightly and on a release pull request, and the gate waits for them; a
/// pull request runs the `openapi` test, so a stale `openapi.json` fails before the queue.
#[test]
fn the_integration_tests_run_in_shards_and_the_gate_needs_them() {
    let release = "startsWith(github.base_ref, 'release/') || contains(github.event.pull_request.labels.*.name, 'release')";
    let ready = "github.event.pull_request.draft != true";
    let switch = format!(
        "      integration: ${{{{ github.event_name != 'pull_request' || {ready} && ({release}) }}}}\n"
    );
    assert!(CI.contains(&switch));
    let tests = job_of(CI, "rust-tests");
    assert!(tests.contains("needs.changes.outputs.integration == 'true'"));
    assert!(tests.contains("PARTITION: slice:${{ matrix.shard }}/${{ strategy.job-total }}\n"));
    assert!(tests.contains(r#"--partition "$PARTITION""#));
    let rust = job_of(CI, "rust");
    assert!(rust.contains("needs.changes.outputs.integration != 'true'"));
    assert!(rust.contains("'--workspace --lib --bins --test openapi'"));
    let gates = job_of(CI, "gates-ready");
    assert!(gates.contains(" rust-tests,"));
    assert!(gates.contains("jq -r '.changes.outputs.integration')\" = true ]; then"));
    assert!(gates.contains(r#"[ "$rust" = true ] && jobs="$jobs rust-tests""#));
}

/// In the queue, osv and semgrep run only when the group changed a file they read (owner, 2026-12-27): each pull
/// request ran them already. Everywhere else they run.
#[test]
fn osv_and_semgrep_skip_in_the_queue_only_when_their_files_did_not_change() {
    let changes = job_of(CI, "changes");
    assert!(changes.contains(r#"repeat=$(printf 'osv=true\nsemgrep=true')"#));
    assert!(changes.contains(r#"repeat=$(.github/scripts/queue-paths.sh "$from")"#));
    for job in ["osv", "semgrep"] {
        let when = format!("needs.changes.outputs.{job} == 'true'\n");
        assert!(job_of(CI, job).contains(&when), "{job}");
    }
}

/// The dependency and local-check steps stay on pull requests: they moved from rust-docs to machete.
#[test]
fn cargo_deny_stays_on_a_pull_request() {
    let machete = job_of(CI, "machete");
    assert!(machete.contains(r#"run: '"$(.github/scripts/ci-tool.sh cargo-deny)" check'"#));
    assert!(!job_of(CI, "rust-docs").contains("ci-tool.sh cargo-deny"));
}

/// A failed run on main shows on no pull request, so the workflows that hold moved jobs open an issue.
#[test]
fn a_failed_run_on_main_is_reported() {
    let codspeed = include_str!("../../.github/workflows/codspeed.yml");
    let nightly = include_str!("../../.github/workflows/nightly.yml");
    let on_push = "    if: failure() && github.event_name == 'push'\n";
    let on_schedule = "    if: failure() && github.event_name == 'schedule'\n";
    let kubernetes = include_str!("../../.github/workflows/kubernetes-main.yml");
    for (workflow, when) in [
        (codspeed, on_push),
        (kubernetes, on_push),
        (nightly, on_schedule),
    ] {
        let report = job_of(workflow, "report");
        assert!(report.contains(when), "{when}");
        // Quoted: the text holds ": ", and GitHub refuses the whole file when it is a plain scalar.
        assert!(report.contains("run: '.github/scripts/report-failure.sh \""));
    }
    assert!(job_of(nightly, "report").contains(
        "    needs: [ci, sandbox-docker, real-engine, catalog-conformance, mcp-clients, marquez]\n"
    ));
    assert!(job_of(codspeed, "benchmarks").contains("    if: needs.scope.outputs.run == 'true'\n"));
}

#[test]
fn a_nested_block_comment_does_not_hide_the_lock_wait() {
    let nested = "/* outer /* inner */ CREATE TABLE u (); */\nSET lock_timeout = '5s';\n";
    assert_eq!(added("20261221090000_a.sql", nested), Vec::<String>::new());
    let commented_out = "/* /* */ SET lock_timeout = '5s'; */\nCREATE TABLE t ();\n";
    assert_eq!(added("20261221090000_b.sql", commented_out).len(), 1);
}
