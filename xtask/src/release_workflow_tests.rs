// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of `release_workflow.rs`: the structural layer, the publishing layer and the committed files.

use super::*;

const SHA: &str = "cf430e030ddbb5b0abf93d22962f4752f3646cd9";

fn inert() -> String {
    format!(
        "\
name: release
on:
  workflow_dispatch:
permissions: {{}}
jobs:
  build:
    runs-on: ubuntu-latest # the release runner
    permissions:
      contents: read
      checks: 'read'
    steps:
      # never `git push` here
      - run: cargo build --release --locked -p platformd
      - name: check
        env:
          GH_TOKEN: ${{{{ github.token }}}}
        run: |
          echo \"publish\" is a word, not a command
          cargo xtask release-check
      - uses: actions/upload-artifact@{SHA} # v7.0.2
  arm:
    strategy:
      matrix:
        include:
          - runner: ubuntu-latest
    runs-on: ${{{{ matrix.runner }}}}
"
    )
}

fn step(run: &str) -> String {
    inert().replace("  arm:\n", &format!("      - run: {run}\n  arm:\n"))
}

fn step_uses(action: &str) -> String {
    inert().replace("  arm:\n", &format!("      - uses: {action}\n  arm:\n"))
}

fn errors_of(text: &str) -> Vec<String> {
    release_workflow_inert(text)
}

#[test]
fn an_inert_release_workflow_passes() {
    assert_eq!(errors_of(&inert()), Vec::<String>::new());
    let inline = inert().replace("on:\n  workflow_dispatch:", "on: [workflow_dispatch]");
    assert_eq!(errors_of(&inline), Vec::<String>::new());
    // Triggers one level in, whatever the indent.
    let four = inert().replace("on:\n  workflow_dispatch:", "on:\n    workflow_dispatch:");
    assert_eq!(errors_of(&four), Vec::<String>::new());
}

/// Every bypass the review of ead2b6e found, and the earlier cases, each refused.
#[test]
fn publishing_permissions_runners_uses_and_triggers_fail() {
    let cases: Vec<(String, &str)> = vec![
        (step("echo \" #\"; cargo publish"), "cargo publish"),
        (step("cargo  publish -p platformd"), "cargo publish"),
        (step("git -c x=y push origin main"), "git push"),
        (step("/usr/bin/git tag v1"), "git tag"),
        (step("gh api -X POST repos/o/r/releases"), "`gh`"),
        (step("GH release create v1"), "`gh`"),
        (step("docker push ghcr.io/x"), "docker push"),
        (
            step("curl -X POST https://uploads.github.com/x"),
            "uploads.github.com",
        ),
        (step("echo ${{ secrets.X }}"), "no secret"),
        (step("echo ${{ github.token }}"), "job token only"),
        (step("echo ${{ github['token'] }}"), "job token only"),
        (step("echo ${{ github . token }}"), "job token only"),
        (step("echo ${{ github ['token'] }}"), "job token only"),
        (
            step_uses(&format!("docker/login-action@{SHA}")),
            "uses `docker/login-action",
        ),
        (
            step_uses(&format!("docker/build-push-action@{SHA}")),
            "uses `docker/build-push-action",
        ),
        (
            format!("{}  reuse:\n    uses: ./.github/workflows/x.yml\n", inert()),
            "uses `./",
        ),
        (
            step_uses("actions/checkout@v7"),
            "pinned by a full commit SHA",
        ),
        (
            step_uses(&format!("softprops/action-gh-release@{SHA}")),
            "action-gh-release",
        ),
        (
            inert().replace("contents: read", "contents: \"write\""),
            "contents: write",
        ),
        (
            inert().replace("checks: 'read'", "actions: write"),
            "actions: write",
        ),
        (
            inert().replace("checks: 'read'", "issues: write"),
            "issues: write",
        ),
        (
            inert().replace("checks: 'read'", "pull-requests: write"),
            "pull-requests: write",
        ),
        (
            inert().replace(
                "    permissions:\n      contents: read\n",
                "    permissions: write-all\n",
            ),
            "permissions `write-all`",
        ),
        (
            inert().replace(
                "    permissions:\n      contents: read\n",
                "    permissions: { contents: write }\n",
            ),
            "permissions `{ contents: write }`",
        ),
        (
            inert().replace("permissions: {}\n", ""),
            "top-level `permissions: {}`",
        ),
        (
            inert().replace("permissions: {}\n", "permissions: read-all\n"),
            "top-level `permissions: {}`",
        ),
        (
            inert().replace("runs-on: ubuntu-latest #", "runs-on: vps2 #"),
            "runs-on `vps2`",
        ),
        (
            inert().replace("runs-on: ubuntu-latest #", "runs-on: [self-hosted, vps2] #"),
            "runs-on `[self-hosted, vps2]`",
        ),
        (
            inert().replace(
                "runs-on: ubuntu-latest # the release runner",
                "runs-on:\n      group: big",
            ),
            "runs-on ``",
        ),
        (
            inert().replace("runs-on: ubuntu-latest # the release runner", "runs-on: { group: big }"),
            "runs-on `{ group: big }`",
        ),
        (
            inert().replace("- runner: ubuntu-latest", "- runner: vps2"),
            "matrix runner `vps2`",
        ),
        (
            inert().replace(
                "  workflow_dispatch:",
                "  workflow_dispatch:\n  push:\n    tags: ['v*']",
            ),
            "trigger `push`",
        ),
        (
            inert().replace(
                "on:\n  workflow_dispatch:",
                "on: [workflow_dispatch, release]",
            ),
            "trigger `release`",
        ),
        (
            inert().replace("on:\n  workflow_dispatch:\n", ""),
            "no `on:`",
        ),
        // The review of 5deedd1: forms the subset does not model are refused, not skipped.
        (
            inert().replace(
                "  arm:\n",
                "  extra: { runs-on: [self-hosted, vps2], permissions: { contents: write }, steps: [ { uses: some/action@v1 } ] }\n  arm:\n",
            ),
            "a flow mapping",
        ),
        (
            inert().replace("          - runner: ubuntu-latest\n", "          - { arch: x86_64, runner: vps2 }\n"),
            "a flow mapping",
        ),
        (
            inert().replace(
                "        include:\n          - runner: ubuntu-latest\n",
                "        include: [ { arch: x86_64, runner: vps2 } ]\n",
            ),
            "a flow sequence",
        ),
        (
            inert().replace("        include:\n          - runner: ubuntu-latest\n", "        include: []\n"),
            "no `runner:` line",
        ),
        (
            inert().replace("    permissions:\n      contents: read\n", "    permissions:\twrite-all\n"),
            "a tab",
        ),
        (inert().replace("      checks: 'read'", "      checks:\t'read'"), "a tab"),
        (
            inert().replace("    runs-on: ubuntu-latest # the release runner\n", "    runs-on: &r ubuntu-latest\n"),
            "an anchor",
        ),
        (inert().replace("    runs-on: ubuntu-latest # the release runner\n", "    runs-on: *r\n"), "an alias"),
        (inert().replace("    runs-on: ubuntu-latest # the release runner\n", "    runs-on: !!str vps2\n"), "a tag"),
        (inert().replace("    runs-on: ubuntu-latest # the release runner\n", "    <<: *base\n"), "merge key"),
        (inert().replace("jobs:\n", "---\njobs:\n"), "is not `key: value`"),
        (step("echo '${{ toJSON(github) }}'"), "`github` context used whole"),
        (step("echo ${{ join(github.*, ',') }}"), "`github` context used whole"),
        (step("echo ${{ github }}"), "`github` context used whole"),
        (
            inert().replace("    runs-on: ubuntu-latest # the release runner\n", "    if: contains(toJSON(github), 'x')\n    runs-on: ubuntu-latest\n"),
            "`github` context used whole",
        ),
    ];
    for (text, want) in cases {
        let errors = errors_of(&text);
        assert!(
            errors.iter().any(|e| e.contains(want)),
            "want {want:?} in {errors:?} for:\n{text}"
        );
    }
}

/// The forms the review of 9e9a847 found, each refused: hidden line breaks, a runner taken from another job's
/// matrix or from an expression, an expression over two lines, keys in another case.
#[test]
fn hidden_breaks_foreign_matrices_split_expressions_and_key_case_fail() {
    let after_name = |sep: &str| {
        inert().replace(
            "      - name: check\n",
            &format!("      - name: check{sep}    permissions: write-all\n"),
        )
    };
    let mut cases = vec![];
    for (sep, code) in [
        ("\r", "U+000D"),
        ("\u{85}", "U+0085"),
        ("\u{2028}", "U+2028"),
        ("\u{2029}", "U+2029"),
        ("\u{0}", "U+0000"),
        ("\u{1b}", "U+001B"),
        ("\u{7f}", "U+007F"),
    ] {
        cases.push((after_name(sep), code.to_owned()));
    }
    let foreign = |matrix: &str| {
        format!(
            "{}  other:\n    strategy:\n{matrix}    runs-on: ${{{{ matrix.runner }}}}\n",
            inert()
        )
    };
    cases.extend([
        (
            foreign("      matrix: ${{ fromJSON(inputs.m) }}\n"),
            "`matrix: ${{ fromJSON(inputs.m) }}`".to_owned(),
        ),
        (
            foreign("      matrix:\n        include: ${{ fromJSON(inputs.m) }}\n"),
            "`include: ${{ fromJSON(inputs.m) }}`".to_owned(),
        ),
        (
            foreign("      matrix:\n        arch: [x]\n"),
            "no `runner:` line in its job's matrix".to_owned(),
        ),
        (
            format!(
                "{}  other:\n    strategy: ${{{{ fromJSON(inputs.s) }}}}\n",
                inert()
            ),
            "`strategy: ${{ fromJSON(inputs.s) }}`".to_owned(),
        ),
        (
            inert().replace(
                "    runs-on: ubuntu-latest # the release runner\n",
                "    env:\n      runner: ubuntu-latest\n    runs-on: ${{ matrix.runner }}\n",
            ),
            "no `runner:` line in its job's matrix".to_owned(),
        ),
        (
            step("|\n          echo ${{ toJSON(\n          github) }}"),
            "`github` context used whole".to_owned(),
        ),
        (
            step("|\n          echo ${{ github\n          .token }}"),
            "the job token only".to_owned(),
        ),
        (
            inert().replace(
                "    runs-on: ubuntu-latest # the release runner\n",
                "    Runs-On: vps2\n",
            ),
            "runs-on `vps2`".to_owned(),
        ),
        (
            inert().replace("      contents: read\n", "      Contents: write\n"),
            "permission `contents: write`".to_owned(),
        ),
        (
            inert().replace("on:\n  workflow_dispatch:", "On:\n  push:"),
            "trigger `push`".to_owned(),
        ),
        (
            inert().replace(
                "    runs-on: ubuntu-latest # the release runner\n",
                "    if: |\n      toJSON(github)\n    runs-on: ubuntu-latest\n",
            ),
            "an `if:` block scalar".to_owned(),
        ),
    ]);
    for (text, want) in cases {
        let errors = errors_of(&text);
        assert!(
            errors.iter().any(|e| e.contains(&want)),
            "want {want:?} in {errors:?} for:\n{text:?}"
        );
    }
    // A CRLF file is read as LF, and a second job with its own matrix passes.
    assert_eq!(
        errors_of(&inert().replace('\n', "\r\n")),
        Vec::<String>::new()
    );
    let own = format!(
        "{}  other:\n    strategy:\n      matrix:\n        runner: [ubuntu-latest]\n    runs-on: ${{{{ matrix.runner }}}}\n",
        inert()
    );
    let own_errors = errors_of(&own);
    assert!(
        !own_errors.iter().any(|e| e.contains("no `runner:` line")),
        "{own_errors:?}"
    );
}

#[test]
fn named_github_fields_and_plain_text_pass() {
    let ok = inert().replace(
        "    runs-on: ubuntu-latest # the release runner\n",
        "    if: github.repository == 'o/r' && github.ref == 'refs/heads/main'\n    runs-on: ubuntu-latest # the release runner\n",
    );
    assert_eq!(errors_of(&ok), Vec::<String>::new());
    let text = step("echo \"runs on github hosted ${{ github.sha }} into $GITHUB_OUTPUT\"");
    assert_eq!(errors_of(&text), Vec::<String>::new());
}

#[test]
fn the_bundle_script_is_checked_too() {
    let script = "#!/usr/bin/env bash\n# publishes nothing: no cargo publish, no git push\ngit rev-parse HEAD\n";
    assert_eq!(bundle_script_inert(script), Vec::<String>::new());
    for (line, want) in [
        ("cargo publish -p platformd", "cargo publish"),
        ("git -c a=b push", "git push"),
        ("gh release upload v1 x", "`gh`"),
        ("cosign sign-blob x", "cosign"),
    ] {
        let errors = bundle_script_inert(&format!("{script}{line}\n"));
        assert!(
            errors.iter().any(|e| e.contains(want)),
            "{line}: {errors:?}"
        );
    }
}

#[test]
fn comments_are_cut_outside_quotes_only() {
    assert_eq!(strip_comment("a: b # c"), "a: b");
    assert_eq!(strip_comment("a: \"b # c\""), "a: \"b # c\"");
    assert_eq!(strip_comment("a: b#c"), "a: b#c");
    assert_eq!(unquote(" 'x' "), "x");
    assert_eq!(unquote("\"x"), "\"x");
}

/// The committed workflow and bundle script are inert (the same rules `release-check` applies).
#[test]
fn the_repository_release_files_are_inert() {
    let workflow = include_str!("../../.github/workflows/release-bundle.yml");
    assert_eq!(release_workflow_inert(workflow), Vec::<String>::new());
    let script = include_str!("../../.github/scripts/release-bundle.sh");
    assert_eq!(bundle_script_inert(script), Vec::<String>::new());
}

/// CodeRabbit on 1e944d8: a command split over lines (`run: >` folds them; a backslash continues one) is read
/// whole, in the workflow and in the bundle script; ordinary multi-line builds still pass.
#[test]
fn commands_over_several_lines_are_read_whole() {
    let folded = inert().replace(
        "  arm:\n",
        "      - run: >\n          git\n          tag v1\n  arm:\n",
    );
    assert!(
        errors_of(&folded)
            .iter()
            .any(|e| e.contains("`git tag` (a command over several lines)")),
        "{:?}",
        errors_of(&folded)
    );
    let continued = inert().replace(
        "  arm:\n",
        "      - run: |\n          git \\\n            tag v1\n  arm:\n",
    );
    assert!(
        errors_of(&continued)
            .iter()
            .any(|e| e.contains("several lines"))
    );
    let build = inert().replace(
        "  arm:\n",
        "      - run: >\n          cargo build\n          --release --locked\n      - run: |\n          cargo build \\\n            --locked\n          git status\n  arm:\n",
    );
    assert_eq!(errors_of(&build), Vec::<String>::new());

    let script = "#!/usr/bin/env bash\ngit \\\n  tag v1\n";
    let e = bundle_script_inert(script);
    assert!(
        e.iter()
            .any(|e| e.starts_with("release-bundle.sh:2: `git tag`")),
        "{e:?}"
    );
    assert_eq!(
        bundle_script_inert("cargo build \\\n  --locked\n# git \\\ntag\n"),
        Vec::<String>::new()
    );
    // A trailing backslash on the last line still ends the command.
    assert!(bundle_script_inert("git \\\n").is_empty());
    assert!(!bundle_script_inert("git \\\ntag \\\n").is_empty());
    // Bash joins a backslash-newline with nothing in between, so a word split there is one word (CodeRabbit
    // 4e03512); an even number of backslashes is no continuation.
    assert!(!bundle_script_inert("git ta\\\ng v1\n").is_empty());
    assert!(bundle_script_inert("echo git ta\\\\\ng v1\n").is_empty());
}
