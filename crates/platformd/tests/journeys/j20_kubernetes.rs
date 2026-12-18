// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J20 Kubernetes: an operator installs the platform on a cluster with the Helm chart and runs it there: the `kubernetes` compute backend, quotas, profiles and policies, the router, an upgrade. The test cluster is kind. Checkpoint: Sat 01-09.

use super::common::{Step, pending};

#[test]
#[ignore = "KB-1"]
fn s01_a_helm_install_brings_platformd_and_the_router_up() -> Step {
    pending(
        "KB-1",
        "the Helm chart installs platformd and the router; both pods are ready and /readyz answers",
    )
}

#[test]
#[ignore = "KB-1"]
fn s02_a_compute_is_a_labelled_pod() -> Step {
    pending(
        "KB-1",
        "a compute created through the API is a pod of the `kubernetes` backend, labelled with org, workspace and owner",
    )
}

#[test]
#[ignore = "RT-1"]
fn s03_a_statement_through_the_router_reaches_the_pod() -> Step {
    pending(
        "RT-1",
        "a statement sent through the router reaches that compute and answers",
    )
}

#[test]
#[ignore = "KB-1"]
fn s04_a_compute_past_the_org_quota_is_refused() -> Step {
    pending(
        "KB-1",
        "the org quota refuses a compute past its limit naming the quota; nothing is created",
    )
}

#[test]
#[ignore = "KB-1"]
fn s05_a_workload_profile_sets_the_pods_resources() -> Step {
    pending(
        "KB-1",
        "a workload profile sets the pod's resources; the pod carries them",
    )
}

#[test]
#[ignore = "KB-1"]
fn s06_a_compute_policy_refuses_and_the_scan_lists() -> Step {
    pending(
        "KB-1",
        "a compute policy refuses a disallowed setting; the compliance scan lists the offending compute",
    )
}

#[test]
#[ignore = "KB-1"]
fn s07_an_upgrade_drains_and_replaces_the_compute() -> Step {
    pending(
        "KB-1",
        "drain-and-replace upgrade: new statements are served by the new compute while the old one drains",
    )
}

#[test]
#[ignore = "RT-2"]
fn s08_a_router_pod_can_be_lost() -> Step {
    pending(
        "RT-2",
        "one router pod is killed; statements keep succeeding through the others",
    )
}

#[test]
#[ignore = "OP-1"]
fn s09_a_crashed_pod_shows_on_the_health_page() -> Step {
    pending(
        "OP-1",
        "a crashed compute pod shows on the health page and raises the alert",
    )
}

#[test]
#[ignore = "KB-1"]
fn s10_uninstall_leaves_nothing_behind() -> Step {
    pending(
        "KB-1",
        "helm uninstall leaves no pod, volume claim or secret of the platform behind",
    )
}
