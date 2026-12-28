// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the `krishiv` chart promises about this crate's kind, checked against its template text (no `helm` here: the
//! rendered-chart tests run on a cluster):
//!
//! - the CRD revisions the chart's preflight needs are this crate's [`crd::CRD_REVISION`] and
//!   [`engine_cluster::CRD_REVISION`], and `platformd`'s Role has the rights on `KrishivCluster` it needs;
//! - the preflight looks for `KrishivCompute` objects an older `platformd` made, by the label only it wrote;
//! - the operator's Role has no right on Secrets (the kubelet mounts the Secrets a Pod names) and no wildcard,
//!   quoted or not, names no Kueue kind (TA2.10 "Kueue: no code"), and its only custom kind is
//!   `compute.krishiv.ai`;
//! - the operator's and `platformd`'s Roles and RoleBindings are in the compute namespace, never the release's,
//!   and bind the service accounts of the release namespace.
//! - `platformd` runs as its image's user with a read-only root, and its install authority is on a data volume that
//!   `helm uninstall` keeps and whose modes the kubelet changes only at the first mount.
//! - member Pods take connections from `platformd`'s Pod only, on the backend's Connect and admin ports.
//! - the chart names its images in one place, `images`, and they are the ones the release workflow pushes.

use std::path::PathBuf;

use krishiv_platform_compute_kubernetes::backend::{
    ADMIN_PORT, COMPUTE_LABEL, CONNECT_PORT, MEMBER_LABEL,
};
use krishiv_platform_compute_kubernetes::{crd, engine_cluster};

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
    for (helper, writes) in [
        ("krishiv.crdRevision", crd::CRD_REVISION),
        ("krishiv.clusterCrdRevision", engine_cluster::CRD_REVISION),
    ] {
        let (_, rest) = helpers
            .split_once(&format!("{{{{- define \"{helper}\" -}}}}"))
            .ok_or_else(|| format!("_helpers.tpl defines no {helper}"))?;
        let (value, _) = rest
            .split_once("{{- end }}")
            .ok_or_else(|| format!("{helper} has no end"))?;
        let value: u32 = value
            .trim()
            .parse()
            .map_err(|e| format!("{helper} {value:?}: {e}"))?;
        if value != writes {
            return Err(format!(
                "{helper} is {value}, the crate writes {writes}: change both together"
            ));
        }
    }
    Ok(())
}

#[test]
fn platformd_may_write_clusters_and_no_older_compute_kind() -> Result<(), String> {
    let text = read("charts/krishiv/templates/platformd.yaml")?;
    let rule = format!(
        "  - apiGroups: [\"{}\"]\n    resources: [\"krishivclusters\"]\n    verbs: [\"get\", \"list\", \"watch\", \"create\", \"patch\", \"delete\"]",
        engine_cluster::GROUP
    );
    if !text.contains(&rule) {
        return Err(format!("platformd's Role does not have:\n{rule}"));
    }
    if text.contains("krishivcomputes") {
        return Err("platformd's Role still names krishivcomputes".to_owned());
    }
    Ok(())
}

/// `.github/scripts/k8s-install.sh` checks on a cluster that such an object stops an upgrade.
#[test]
fn the_preflight_looks_for_computes_of_an_older_platformd() -> Result<(), String> {
    let text = read("charts/krishiv/templates/preflight.yaml")?;
    for part in [
        format!(
            "lookup \"{}/{}\" \"KrishivCompute\" $namespace \"\"",
            crd::GROUP,
            crd::VERSION
        ),
        format!("hasKey $labels \"{COMPUTE_LABEL}\""),
    ] {
        if !text.contains(&part) {
            return Err(format!("preflight.yaml does not have: {part}"));
        }
    }
    // `platformd` wrote its organization's id there, never the chart's `installId`.
    if text.contains(crd::INSTALL_LABEL) {
        return Err("preflight.yaml compares the install label".to_owned());
    }
    Ok(())
}

/// The rules without comments, quotes or case, so `'*'`, `*` and `"*"` or `Secrets` and `secrets` read the same.
fn normalised(rules: &str) -> String {
    rules
        .lines()
        .map(|l| l.split_once('#').map_or(l, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(['"', '\''], "")
        .to_lowercase()
}

#[test]
fn the_operator_has_no_right_on_secrets_and_no_wildcard() -> Result<(), String> {
    let rules = normalised(&operator_rules()?);
    for word in ["secret", "*"] {
        if rules.contains(word) {
            return Err(format!("the operator's Role names {word}:\n{rules}"));
        }
    }
    Ok(())
}

#[test]
fn the_wildcard_check_reads_every_spelling() {
    for spelling in [
        "verbs: ['*']",
        "verbs: [*]",
        "resources: [\"*\"]",
        "- *",
        "resources: [Secrets]",
        "resources: ['SECRETS']",
    ] {
        let rules = normalised(spelling);
        assert!(
            rules.contains('*') || rules.contains("secret"),
            "{spelling}"
        );
    }
    assert!(!normalised("verbs: [get] # not * here").contains('*'));
}

#[test]
fn the_operator_reads_only_configmaps_beyond_its_pods_services_and_events() -> Result<(), String> {
    let rules = normalised(&operator_rules()?);
    let (_, after) = rules
        .split_once("resources: [configmaps]")
        .ok_or("the operator's Role has no configmaps rule")?;
    let verbs = after
        .lines()
        .find(|l| l.contains("verbs:"))
        .ok_or("the configmaps rule has no verbs")?;
    if verbs.trim() == "verbs: [get]" {
        Ok(())
    } else {
        Err(format!("configmaps: {verbs} (only get)"))
    }
}

#[test]
fn both_roles_are_in_the_compute_namespace() -> Result<(), String> {
    let want = r#"namespace: {{ include "krishiv.computeNamespace" . }}"#;
    for file in [
        "charts/krishiv/templates/operator.yaml",
        "charts/krishiv/templates/platformd.yaml",
    ] {
        let text = read(file)?;
        let mut found = 0;
        for doc in text.split("\n---\n") {
            let kind = doc
                .lines()
                .find_map(|l| l.strip_prefix("kind: "))
                .map(str::trim);
            if !matches!(kind, Some("Role" | "RoleBinding")) {
                continue;
            }
            found += 1;
            let (meta, rest) = doc
                .split_once("metadata:")
                .and_then(|(_, m)| m.split_once("\n  labels:"))
                .ok_or_else(|| format!("{file}: a {kind:?} without metadata"))?;
            if !meta.contains(want) {
                return Err(format!(
                    "{file}: a {kind:?} is not in the compute namespace"
                ));
            }
            if kind == Some("RoleBinding") && !rest.contains("namespace: {{ .Release.Namespace }}")
            {
                return Err(format!(
                    "{file}: the RoleBinding's subject is not the release namespace's service account"
                ));
            }
        }
        if found != 2 {
            return Err(format!(
                "{file}: {found} Role and RoleBinding documents, not 2"
            ));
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

/// `platformd`'s Deployment document (the one whose `kind:` is `Deployment`).
fn platformd_deployment() -> Result<String, String> {
    let text = read("charts/krishiv/templates/platformd.yaml")?;
    text.split("\n---\n")
        .find(|doc| doc.lines().any(|l| l.trim() == "kind: Deployment"))
        .map(str::to_owned)
        .ok_or_else(|| "platformd.yaml has no Deployment".to_owned())
}

#[test]
fn platformd_runs_as_the_image_user_and_never_regroups_its_volume_after_the_first_mount()
-> Result<(), String> {
    let deployment = platformd_deployment()?;
    // The image's user (platformd-image.sh `--user 65532:65532`): the authority directory is checked to be owned by
    // the user that reads it, so the uid may not change between starts.
    let image = read("deploy/images/platformd-image.sh")?;
    if !image.contains("--user 65532:65532") {
        return Err(
            "platformd-image.sh no longer sets user 65532:65532: change the chart's uid with it"
                .to_owned(),
        );
    }
    // Each line inside the block it belongs to: the Pod's `securityContext` (6 spaces
    // in, under `template.spec`) or the container's (10 spaces in). `fsGroup` under a container's block is refused
    // or ignored by the API server.
    let pod = block(&deployment, "      securityContext:");
    let container = block(&deployment, "          securityContext:");
    for (in_block, name, want) in [
        (&pod, "Pod", "runAsUser: 65532"),
        (&pod, "Pod", "runAsGroup: 65532"),
        (&pod, "Pod", "fsGroup: 65532"),
        // `Always` (the default) adds group bits to every file at every mount, and platformd refuses an authority
        // directory with group bits: its second start would stop.
        (&pod, "Pod", "fsGroupChangePolicy: OnRootMismatch"),
        (&container, "container", "readOnlyRootFilesystem: true"),
    ] {
        if !in_block.iter().any(|l| l.trim() == want) {
            return Err(format!("platformd's {name} securityContext lacks `{want}`"));
        }
    }
    Ok(())
}

/// The lines indented under the first line that is exactly `header`.
fn block<'a>(text: &'a str, header: &str) -> Vec<&'a str> {
    let indent = header.len() - header.trim_start().len();
    text.lines()
        .skip_while(|l| *l != header)
        .skip(1)
        .take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() > indent)
        .collect()
}

#[test]
fn the_install_authority_and_the_root_key_are_on_platformds_kept_data_volume() -> Result<(), String>
{
    let deployment = platformd_deployment()?;
    let data_mount = deployment
        .lines()
        .skip_while(|l| l.trim() != "- name: data")
        .nth(1)
        .and_then(|l| l.trim().strip_prefix("mountPath: "))
        .ok_or("platformd's Deployment mounts no `data` volume")?;
    for name in ["KRISHIV_AUTHORITY_DIR", "KRISHIV_ROOT_KEY_FILE"] {
        let path = deployment
            .lines()
            .skip_while(|l| l.trim() != format!("- name: {name}"))
            .nth(1)
            .and_then(|l| l.trim().strip_prefix("value: "))
            .ok_or_else(|| format!("platformd's Deployment sets no {name}"))?;
        if !path.starts_with(&format!("{data_mount}/")) {
            return Err(format!(
                "{name} ({path}) is not on the data volume ({data_mount})"
            ));
        }
    }
    let text = read("charts/krishiv/templates/platformd.yaml")?;
    let claim = text
        .split("\n---\n")
        .find(|doc| {
            doc.lines()
                .any(|l| l.trim() == "kind: PersistentVolumeClaim")
        })
        .ok_or("platformd.yaml has no PersistentVolumeClaim")?;
    // A reinstall over the same database refuses to start without the same files: uninstall keeps the claim.
    if !claim
        .lines()
        .any(|l| l.trim() == "helm.sh/resource-policy: keep")
    {
        return Err("platformd's data claim is not kept on uninstall".to_owned());
    }
    if !deployment.contains("claimName: {{ .Release.Name }}-platformd-data")
        || !claim.contains("name: {{ .Release.Name }}-platformd-data")
    {
        return Err("the data volume is not platformd's claim".to_owned());
    }
    Ok(())
}

#[test]
fn members_take_connections_from_platformd_only() -> Result<(), String> {
    let text = read("charts/krishiv/templates/networkpolicy.yaml")?;
    let (_, spec) = text
        .split_once("\nspec:\n")
        .ok_or("networkpolicy.yaml has no spec")?;
    let spec: Vec<&str> = spec
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect();
    let member = format!("      - {{key: {MEMBER_LABEL}, operator: Exists}}");
    let connect = format!("        - {{protocol: TCP, port: {CONNECT_PORT}}}");
    let admin = format!("        - {{protocol: TCP, port: {ADMIN_PORT}}}");
    // The whole spec: one added peer, port or rule would open the members further.
    let want = [
        "  podSelector:",
        "    matchExpressions:",
        &member,
        r#"  policyTypes: ["Ingress"]"#,
        "  ingress:",
        "    - from:",
        "        - namespaceSelector:",
        "            matchLabels:",
        "              kubernetes.io/metadata.name: {{ .Release.Namespace }}",
        "          podSelector:",
        "            matchLabels:",
        "              app.kubernetes.io/instance: {{ .Release.Name }}",
        "              app.kubernetes.io/component: platformd",
        "      ports:",
        &connect,
        &admin,
    ];
    if spec != want {
        return Err(format!(
            "the members' NetworkPolicy differs:\n{}",
            spec.join("\n")
        ));
    }
    if !text.contains(r#"namespace: {{ include "krishiv.computeNamespace" . }}"#) {
        return Err("the members' NetworkPolicy is not in the compute namespace".to_owned());
    }
    Ok(())
}

/// Images of the chart that no release has yet. One leaves this list in the change that makes the release build it.
const NOT_RELEASED: [&str; 0] = [];

#[test]
fn the_charts_images_are_the_releases() -> Result<(), String> {
    let values = read("charts/krishiv/values.yaml")?;
    let registry = values
        .lines()
        .find_map(|l| l.strip_prefix("  registry: "))
        .ok_or("values.yaml has no images.registry")?;
    let helpers = read("charts/krishiv/templates/_helpers.tpl")?;
    let names: Vec<&str> = helpers
        .split(r#"include "krishiv.image" (dict "root" . "name" ""#)
        .skip(1)
        .filter_map(|rest| rest.split_once('"').map(|(name, _)| name))
        .collect();
    if names != ["platformd", "operator", "collector"] {
        return Err(format!("the chart's images are {names:?}"));
    }
    let release = read(".github/workflows/release.yml")?;
    for name in names {
        let repo = format!("_REPO: {registry}/{name}");
        let released = release.lines().any(|l| l.trim_end().ends_with(&repo));
        if released == NOT_RELEASED.contains(&name) {
            return Err(format!(
                "release.yml has `{repo}`: {released}; keep the chart, the release and NOT_RELEASED equal"
            ));
        }
    }
    // The default tag is the chart's appVersion, and a release's tag is the workspace version (release.yml checks it).
    // The chart's own version changes in the same commit (RELEASING.md).
    // The chart of the custom kinds has a version only.
    for (file, keys) in [
        ("charts/krishiv/Chart.yaml", &["version", "appVersion"][..]),
        ("charts/krishiv-crds/Chart.yaml", &["version"][..]),
    ] {
        let chart = read(file)?;
        for key in keys {
            let found = chart
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(": "))
                .ok_or_else(|| format!("{file} has no {key}"))?;
            if found != env!("CARGO_PKG_VERSION") {
                return Err(format!(
                    "{file}: {key} is {found}, the workspace version is {}: they change in one commit",
                    env!("CARGO_PKG_VERSION")
                ));
            }
        }
    }
    // An image written out anywhere else in the chart would be a second source.
    for file in ["platformd", "operator", "networkpolicy", "preflight"] {
        let text = read(&format!("charts/krishiv/templates/{file}.yaml"))?;
        if let Some(line) = text.lines().find(|l| l.contains("ghcr.io/")) {
            return Err(format!("{file}.yaml names an image itself: {line}"));
        }
    }
    let written = values.lines().filter(|l| l.contains("ghcr.io/")).count();
    if written != 1 {
        return Err(format!(
            "values.yaml names a registry {written} times: only images.registry may"
        ));
    }
    Ok(())
}
