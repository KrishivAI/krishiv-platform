// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The release's artifact-digest rules (platform 0.1 security finding C-1), over `release.yml` and
//! `security-scans.yml` (line-based, as `policy::workflow_lint`):
//!
//! 1. In `release.yml` the step before every `upload-artifact` lists the files' SHA-256 (`artifact-digests.sh emit`),
//!    and the first step after every `download-artifact` run (or the step after a run of downloads) compares them
//!    (`artifact-digests.sh verify`), so a file swapped between the upload and the download is refused.
//! 2. `release.yml` calls `security-scans.yml` with a `runner:` input that names no vps2 runner and passes
//!    `bundle_files:`.
//! 3. In `security-scans.yml` only the `report` job (it runs on a failed schedule, never from a tag) may name vps2
//!    literally; the others take their runner from `inputs.runner`, and `live` verifies the bundle it downloads.

const SCRIPT: &str = ".github/scripts/artifact-digests.sh";

/// Steps of a workflow: the text of each `      - ` item (six spaces) with its 1-based first line. A step ends at
/// the next step or at a line indented less than six spaces.
fn steps(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut open = false;
    for (n, line) in text.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if line.starts_with("      - ") {
            out.push((n + 1, String::new()));
            open = true;
        } else if !line.trim().is_empty() && indent < 6 {
            open = false;
        }
        if let (true, Some((_, body))) = (open, out.last_mut()) {
            body.push_str(line);
            body.push('\n');
        }
    }
    out
}

fn code_lines(step: &str) -> impl Iterator<Item = &str> {
    step.lines().filter(|l| !l.trim_start().starts_with('#'))
}

fn has(step: &str, needle: &str) -> bool {
    code_lines(step).any(|l| l.contains(needle))
}

/// Every `download-artifact` step is followed, before any other step (setup included), by one running `verify`.
fn downloads_verified(file: &str, text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let steps = steps(text);
    for (i, (line, step)) in steps.iter().enumerate() {
        if has(step, "actions/download-artifact") {
            let next = steps[i + 1..]
                .iter()
                .find(|(_, s)| !has(s, "actions/download-artifact"));
            if !next.is_some_and(|(_, s)| has(s, SCRIPT) && has(s, " verify ")) {
                errors.push(format!(
                    "{file}:{line}: a download-artifact step is not followed by a step running `{SCRIPT} verify` before any other step (finding C-1)"
                ));
            }
        }
    }
    errors
}

/// The errors of `release.yml` (`file` is its name for messages).
pub(crate) fn release_digests(file: &str, text: &str) -> Vec<String> {
    let mut errors = downloads_verified(file, text);
    let steps = steps(text);
    for (i, (line, step)) in steps.iter().enumerate() {
        if has(step, "actions/upload-artifact") {
            let prev = i.checked_sub(1).map(|p| steps[p].1.as_str()).unwrap_or("");
            if !(has(prev, SCRIPT) && has(prev, " emit ")) {
                errors.push(format!(
                    "{file}:{line}: an upload-artifact step is not preceded by a step running `{SCRIPT} emit` (finding C-1)"
                ));
            }
        }
    }
    // N-1: `sign` refuses a name in both of its sets and counts the files after the copy.
    for (needle, what) in [
        ("comm -12", "sign's refusal of a name in both artifact sets"),
        ("dist holds", "sign's count of the files after the copy"),
    ] {
        if !text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.contains(needle))
        {
            errors.push(format!("{file}: missing {what} (`{needle}`)"));
        }
    }
    // The call of the scan workflow.
    match text.find("uses: ./.github/workflows/security-scans.yml") {
        None => errors.push(format!(
            "{file}: release.yml does not call security-scans.yml"
        )),
        Some(at) => {
            let call: String = text[at..]
                .lines()
                .skip(1)
                .take_while(|l| l.starts_with("    "))
                .collect::<Vec<_>>()
                .join("\n");
            let runner = call.lines().find(|l| l.trim_start().starts_with("runner:"));
            match runner {
                None => errors.push(format!(
                    "{file}: the security-scans call passes no `runner:`; the release's scans would run on vps2 (finding C-1)"
                )),
                Some(l) if l.contains("vps2") || l.contains("self-hosted") => errors.push(format!(
                    "{file}: the security-scans call names a self-hosted runner (`{}`); the release's scans must run on a GitHub-hosted runner (finding C-1)",
                    l.trim()
                )),
                Some(_) => {}
            }
            if !call
                .lines()
                .any(|l| l.trim_start().starts_with("bundle_files:"))
            {
                errors.push(format!(
                    "{file}: the security-scans call passes no `bundle_files:` (the digests `live` checks the bundle against)"
                ));
            }
        }
    }
    errors
}

/// The errors of `security-scans.yml`.
pub(crate) fn scans_runners(file: &str, text: &str) -> Vec<String> {
    let mut errors = downloads_verified(file, text);
    let mut job = String::new();
    for (n, line) in text.lines().enumerate() {
        if line.starts_with("  ") && !line.starts_with("   ") && line.trim_end().ends_with(':') {
            job = line.trim().trim_end_matches(':').to_string();
        }
        let t = line.trim_start();
        if let Some(v) = t.strip_prefix("runs-on:") {
            let v = v.trim();
            let literal_vps2 =
                (v.contains("vps2") || v.contains("self-hosted")) && !v.contains("inputs.runner");
            if literal_vps2 && job != "report" {
                errors.push(format!(
                    "{file}:{}: job `{job}` names vps2 literally; the release's scan jobs take `inputs.runner` (finding C-1)",
                    n + 1
                ));
            }
        }
    }
    for (needle, what) in [
        (
            "ci-tool.sh scorecard",
            "the release tag's Scorecard run (the pinned command-line tool)",
        ),
        ("scorecard-result.sh", "the Scorecard result-file check"),
        (
            "scorecard.outputs.checks",
            "the gate's requirement of a Scorecard result",
        ),
    ] {
        if !text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|l| l.contains(needle))
        {
            errors.push(format!("{file}: missing {what} (`{needle}`)"));
        }
    }
    if !text.contains(&format!("{SCRIPT} verify")) {
        errors.push(format!(
            "{file}: `live` does not verify the downloaded bundle with `{SCRIPT} verify`"
        ));
    }
    errors
}

#[cfg(test)]
#[path = "release_digests_tests.rs"]
mod tests;
