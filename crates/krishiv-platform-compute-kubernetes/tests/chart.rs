// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What the `krishiv` chart promises about this crate's kind, checked against its template text (no `helm` here:
//! the rendered-chart tests run on a cluster, #190 K1.3):
//!
//! - the CRD revision the chart's preflight needs is this crate's [`crd::CRD_REVISION`];
//! - the operator's Role has no right on Secrets (F4: the kubelet mounts the Secrets a Pod names) and names no
//!   Kueue kind (TA2.10 "Kueue: no code"), and its only custom kind is `compute.krishiv.ai` (OD2).

use std::path::PathBuf;

use krishiv_platform_compute_kubernetes::crd;

fn read(rel: &str) -> Result<String, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The text between `# operator-rules-begin` and `# operator-rules-end` in the operator template.
fn operator_rules() -> Result<String, String> {
    let text = read("charts/krishiv/templates/operator.yaml")?;
    let (_, rest) = text
        .split_once("# operator-rules-begin")
        .ok_or("operator.yaml has no `# operator-rules-begin` line")?;
    let (rules, _) = rest
        .split_once("# operator-rules-end")
        .ok_or("operator.yaml has no `# operator-rules-end` line")?;
    Ok(rules.to_owned())
}

#[test]
fn the_chart_needs_this_crates_crd_revision() -> Result<(), String> {
    let helpers = read("charts/krishiv/templates/_helpers.tpl")?;
    let (_, rest) = helpers
        .split_once(r#"{{- define "krishiv.crdRevision" -}}"#)
        .ok_or("_helpers.tpl defines no krishiv.crdRevision")?;
    let (value, _) = rest
        .split_once("{{- end }}")
        .ok_or("krishiv.crdRevision has no end")?;
    let value: u32 = value
        .trim()
        .parse()
        .map_err(|e| format!("krishiv.crdRevision {value:?}: {e}"))?;
    if value == crd::CRD_REVISION {
        Ok(())
    } else {
        Err(format!(
            "the chart needs CRD revision {value}, the crate writes {}: change both together",
            crd::CRD_REVISION
        ))
    }
}

#[test]
fn the_operator_has_no_right_on_secrets() -> Result<(), String> {
    let rules = operator_rules()?;
    for word in ["secrets", "\"*\""] {
        if rules.contains(word) {
            return Err(format!("the operator's Role names {word}:\n{rules}"));
        }
    }
    Ok(())
}

#[test]
fn the_operator_names_no_kueue_kind_and_only_its_own_custom_group() -> Result<(), String> {
    let rules = operator_rules()?;
    if rules.contains("kueue") {
        return Err(format!("the operator's Role names a Kueue kind:\n{rules}"));
    }
    for line in rules.lines().filter(|l| l.contains("apiGroups:")) {
        let groups = line
            .split_once('[')
            .and_then(|(_, g)| g.split_once(']'))
            .map(|(g, _)| g)
            .ok_or_else(|| format!("an apiGroups line not in [..] form: {line}"))?;
        for group in groups.split(',').map(|g| g.trim().trim_matches('"')) {
            let allowed = group.is_empty() || group == "events.k8s.io" || group == crd::GROUP;
            if !allowed {
                return Err(format!("the operator's Role names the group {group:?}"));
            }
        }
    }
    Ok(())
}
