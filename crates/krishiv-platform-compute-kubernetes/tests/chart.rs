// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the `krishiv` chart promises about this crate's backend, checked against its template text (no `helm` here:
//! `.github/scripts/k8s-install.sh` installs the chart on a cluster):
//!
//! - the CRD revision the chart's preflight needs is this crate's [`engine_cluster::CRD_REVISION`], and `platformd`'s
//!   Role has the rights on `KrishivCluster` it needs;
//! - the preflight looks for `KrishivCompute` objects an older `platformd` made, by the label only it wrote;
//! - `platformd`'s Role and RoleBinding are in the namespaces members run in, never the release's, and bind the service
//!   account of the release namespace; its ClusterRole only reads namespaces;
//! - `platformd` runs as its image's user with a read-only root, and its install authority is on a data volume that
//!   `helm uninstall` keeps and whose modes the kubelet changes only at the first mount;
//! - member Pods take connections from `platformd`'s Pod only, on the backend's Connect and admin ports, and no other
//!   Pod in an organization's namespace takes any;
//! - the policies stay when their namespace leaves the values and when the release goes; `platformd`'s rights do not,
//!   and the preflight refuses to take them from a namespace that has a compute;
//! - managed tables come with the sample data of the image;
//! - the chart names its image in one place, `images`, and it is one the release workflow pushes.

use std::path::PathBuf;

use krishiv_platform_compute_kubernetes::backend::{
    ADMIN_PORT, COMPUTE_LABEL, CONNECT_PORT, MEMBER_LABEL,
};
use krishiv_platform_compute_kubernetes::engine_cluster;

fn read(rel: &str) -> Result<String, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

#[test]
fn the_chart_needs_this_crates_crd_revision() -> Result<(), String> {
    let helpers = read("charts/krishiv/templates/_helpers.tpl")?;
    let (_, rest) = helpers
        .split_once("{{- define \"krishiv.clusterCrdRevision\" -}}")
        .ok_or("_helpers.tpl defines no krishiv.clusterCrdRevision")?;
    let (value, _) = rest
        .split_once("{{- end }}")
        .ok_or("krishiv.clusterCrdRevision has no end")?;
    let value: u32 = value
        .trim()
        .parse()
        .map_err(|e| format!("krishiv.clusterCrdRevision {value:?}: {e}"))?;
    let writes = engine_cluster::CRD_REVISION;
    if value != writes {
        return Err(format!(
            "krishiv.clusterCrdRevision is {value}, the crate writes {writes}: change both together"
        ));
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
        "lookup \"compute.krishiv.ai/v1alpha1\" \"KrishivCompute\" $namespace \"\"".to_owned(),
        format!("hasKey $labels \"{COMPUTE_LABEL}\""),
        // With a namespace per organization, those left in the shared one, of either kind.
        "append $namespaces .Values.computeNamespace | uniq".to_owned(),
        "lookup \"cluster.krishiv.ai/v1alpha1\" \"KrishivCluster\" .Values.computeNamespace \"\""
            .to_owned(),
        format!("hasKey (.metadata.labels | default dict) \"{COMPUTE_LABEL}\""),
        // Those in a namespace that `platformd` loses its rights in.
        "lookup \"rbac.authorization.k8s.io/v1\" \"RoleBinding\" \"\" \"\"".to_owned(),
        "(eq .metadata.name $binding) (eq $from $home) (not (has $namespace $namespaces))"
            .to_owned(),
        "lookup \"cluster.krishiv.ai/v1alpha1\" \"KrishivCluster\" $namespace \"\"".to_owned(),
    ] {
        if !text.contains(&part) {
            return Err(format!("preflight.yaml does not have: {part}"));
        }
    }
    // `platformd` wrote its organization's id there, never the chart's `installId`.
    if text.contains(engine_cluster::INSTALL_LABEL) {
        return Err("preflight.yaml compares the install label".to_owned());
    }
    Ok(())
}

/// What repeats a document for each namespace members run in: the one of `computeNamespace`, or each organization's own.
const EACH_NAMESPACE: &str =
    r#"{{- range $namespace := include "krishiv.memberNamespaces" . | fromJsonArray }}"#;

/// What keeps an object in its namespace, in the metadata, with no condition around it.
const KEPT: &str = "\n  annotations:\n    helm.sh/resource-policy: keep\n";

/// The only right outside those namespaces, and only with one of each organization's own: to read their names and labels.
#[test]
fn platformds_cluster_role_only_reads_namespaces() -> Result<(), String> {
    let text = read("charts/krishiv/templates/platformd.yaml")?;
    let (before, role) = text
        .split_once("kind: ClusterRole\n")
        .ok_or("platformd.yaml has no ClusterRole")?;
    let condition = "{{- if (.Values.computes | default dict).namespacePrefix }}\n---\n";
    if !before
        .rsplit_once(condition)
        .is_some_and(|(_, between)| !between.contains("{{- end }}"))
    {
        return Err("the ClusterRole is there without a namespace per organization".to_owned());
    }
    let (_, rules) = role
        .split_once("\nrules:\n")
        .ok_or("the ClusterRole has no rules")?;
    let rules = rules.split("\n---\n").next().unwrap_or_default();
    let want =
        "  - apiGroups: [\"\"]\n    resources: [\"namespaces\"]\n    verbs: [\"get\", \"list\"]";
    if rules != want {
        return Err(format!("the ClusterRole's rules are:\n{rules}"));
    }
    Ok(())
}

#[test]
fn platformds_role_is_in_the_compute_namespace() -> Result<(), String> {
    let want = "namespace: {{ $namespace }}";
    let text = read("charts/krishiv/templates/platformd.yaml")?;
    if !text.contains(EACH_NAMESPACE) {
        return Err("the Role is not made for each namespace members run in".to_owned());
    }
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
        // Kept, they would give rights to a later service account of that name.
        if doc.contains("resource-policy") || doc.contains("  annotations:") {
            return Err(format!("a {kind:?} stays when the release goes"));
        }
        let (meta, rest) = doc
            .split_once("metadata:")
            .and_then(|(_, m)| m.split_once("\n  labels:"))
            .ok_or_else(|| format!("a {kind:?} without metadata"))?;
        if !meta.contains(want) {
            return Err(format!("a {kind:?} is not in the compute namespace"));
        }
        if kind == Some("RoleBinding") && !rest.contains("namespace: {{ $.Release.Namespace }}") {
            return Err(
                "the RoleBinding's subject is not the release namespace's service account"
                    .to_owned(),
            );
        }
    }
    if found != 2 {
        return Err(format!("{found} Role and RoleBinding documents, not 2"));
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

/// Without the setting `platformd` starts, with managed tables but no samples.
#[test]
fn managed_tables_come_with_the_images_sample_data() -> Result<(), String> {
    const SAMPLES: &str = "/usr/share/krishiv/samples";
    let deployment = platformd_deployment()?;
    let (_, root) = deployment
        .split_once("{{- with $storage.root }}\n")
        .ok_or("platformd's Deployment has no storage root")?;
    let (settings, _) = root
        .split_once("{{- end }}")
        .ok_or("the storage root has no end")?;
    let want = format!("- name: KRISHIV_SAMPLES_DIR\n              value: {SAMPLES}\n");
    if !settings.contains("- name: KRISHIV_STORAGE_ROOT\n") || !settings.contains(&want) {
        return Err(format!("with a storage root the chart sets:\n{settings}"));
    }
    if !read("deploy/images/platformd-image.sh")?.contains(SAMPLES) {
        return Err(format!("platformd's image has no {SAMPLES}"));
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
    let docs: Vec<&str> = text.split("\n---\n").skip(1).collect();
    let [members, closed] = docs[..] else {
        return Err(format!("{} network policies, not 2", docs.len()));
    };
    let mut specs = Vec::new();
    for doc in [members, closed] {
        let (meta, spec) = doc
            .split_once("\nspec:\n")
            .ok_or("a network policy has no spec")?;
        if !format!("{meta}\n").contains(KEPT)
            || !meta.contains("\n  namespace: {{ $namespace }}\n")
        {
            return Err(format!(
                "not in each of the members' namespaces, or not kept there:\n{meta}"
            ));
        }
        let lines = spec.lines().filter(|l| !l.trim_start().starts_with('#'));
        specs.push(lines.collect::<Vec<_>>());
    }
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
        "              kubernetes.io/metadata.name: {{ $.Release.Namespace }}",
        "          podSelector:",
        "            matchLabels:",
        "              app.kubernetes.io/instance: {{ $.Release.Name }}",
        "              app.kubernetes.io/component: platformd",
        "      ports:",
        &connect,
        &admin,
        "{{- if ($.Values.computes | default dict).namespacePrefix }}",
    ];
    // Every Pod, and no rule that lets anything in.
    let shut = [
        "  podSelector: {}",
        r#"  policyTypes: ["Ingress"]"#,
        "{{- end }}",
        "{{- end }}",
    ];
    if specs[0] != want || specs[1] != shut {
        return Err(format!("the members' network policies differ:\n{specs:#?}"));
    }
    if !text.contains(EACH_NAMESPACE) {
        return Err("the members' NetworkPolicy is not in each of their namespaces".to_owned());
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
    if names != ["platformd"] {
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
    let file = "charts/krishiv/Chart.yaml";
    let chart = read(file)?;
    for key in ["version", "appVersion"] {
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
    // An image written out anywhere else in the chart would be a second source.
    for file in ["platformd", "networkpolicy", "preflight"] {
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
