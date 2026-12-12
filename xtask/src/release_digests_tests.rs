// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tests of `release_digests.rs`: the rules hold on the committed files and refuse each way of dropping them.

use super::*;

fn read(rel: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| unreachable!("{rel}: {e}"))
}

#[test]
fn the_committed_release_workflow_holds() {
    let e = release_digests("release.yml", &read(".github/workflows/release.yml"));
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn the_committed_scan_workflow_holds() {
    let e = scans_runners(
        "security-scans.yml",
        &read(".github/workflows/security-scans.yml"),
    );
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn a_download_without_a_verify_is_refused() {
    let text = read(".github/workflows/release.yml")
        .replace("artifact-digests.sh verify", "true # no check");
    let e = release_digests("release.yml", &text);
    assert!(e.iter().any(|m| m.contains("download-artifact")), "{e:?}");
}

#[test]
fn an_upload_without_an_emit_is_refused() {
    let text =
        read(".github/workflows/release.yml").replace("artifact-digests.sh emit", "true # no list");
    let e = release_digests("release.yml", &text);
    assert!(e.iter().any(|m| m.contains("upload-artifact")), "{e:?}");
}

#[test]
fn a_verify_only_in_a_comment_does_not_count() {
    let text = read(".github/workflows/release.yml").replace(
        "run: .github/scripts/artifact-digests.sh verify",
        "run: true # artifact-digests.sh verify",
    );
    assert!(!release_digests("release.yml", &text).is_empty());
}

#[test]
fn scans_on_vps2_or_without_a_runner_are_refused() {
    let base = read(".github/workflows/release.yml");
    let vps2 = base.replace(
        "runner: '\"ubuntu-24.04\"'",
        "runner: '[\"self-hosted\",\"vps2\"]'",
    );
    assert!(
        release_digests("release.yml", &vps2)
            .iter()
            .any(|m| m.contains("self-hosted"))
    );
    let none = base.replace("      runner: '\"ubuntu-24.04\"'\n", "");
    assert!(
        release_digests("release.yml", &none)
            .iter()
            .any(|m| m.contains("no `runner:`"))
    );
}

#[test]
fn a_scan_job_pinned_to_vps2_is_refused_but_report_may() {
    let text = read(".github/workflows/security-scans.yml").replacen(
        "runs-on: ${{ fromJSON(inputs.runner || '[\"self-hosted\",\"vps2\"]') }}",
        "runs-on: [self-hosted, vps2]",
        1,
    );
    let e = scans_runners("security-scans.yml", &text);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].contains("job `targets`"));
}

#[test]
fn live_without_a_verify_is_refused() {
    let text =
        read(".github/workflows/security-scans.yml").replace("artifact-digests.sh verify", "true");
    assert!(!scans_runners("security-scans.yml", &text).is_empty());
}

#[test]
fn the_scorecard_tag_run_and_its_gate_requirement_cannot_be_dropped() {
    for needle in [
        "ci-tool.sh scorecard",
        "scorecard-result.sh",
        "scorecard.outputs.checks",
    ] {
        let text = read(".github/workflows/security-scans.yml").replace(needle, "true");
        let e = scans_runners("security-scans.yml", &text);
        assert!(e.iter().any(|m| m.contains(needle)), "{needle}: {e:?}");
    }
}

#[test]
fn sign_must_refuse_a_shared_name_and_count_after_the_copy() {
    for needle in ["comm -12", "dist holds"] {
        let text = read(".github/workflows/release.yml").replace(needle, "true");
        let e = release_digests("release.yml", &text);
        assert!(e.iter().any(|m| m.contains(needle)), "{needle}: {e:?}");
    }
}

#[test]
fn live_must_verify_before_the_setup_step() {
    let text = read(".github/workflows/security-scans.yml");
    assert!(scans_runners("security-scans.yml", &text).is_empty());
    let setup = "      - uses: ./.github/actions/setup\n";
    let verify = "      - name: the bundle is the one `render` uploaded";
    let moved = text
        .replacen(setup, "", 1)
        .replacen(verify, &format!("{setup}{verify}"), 1);
    let e = scans_runners("security-scans.yml", &moved);
    assert!(e.iter().any(|m| m.contains("download-artifact")), "{e:?}");
}
