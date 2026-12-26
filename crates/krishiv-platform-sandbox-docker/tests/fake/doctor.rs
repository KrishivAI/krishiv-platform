// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checks for `krishiv doctor`.

use krishiv_platform_sandbox_backend::{Check, CheckState, InstallKind};
use krishiv_platform_sandbox_docker::doctor;

use super::reach::{DROPPED, REACHED, at_home};
use super::*;

const ONE: InstallKind = InstallKind::SinglePerson;
const MANY: InstallKind = InstallKind::MultiPerson;

async fn look(fake: &Fake, config: &DockerConfig, install: InstallKind) -> Vec<Check> {
    let checks = doctor::check_with_engine(fake, config, install).await;
    assert!(fake.is_empty(), "the checks leave nothing");
    for check in &checks {
        assert_eq!(
            check.fix.is_none(),
            check.state == CheckState::Ok,
            "{check:?}"
        );
        assert!(check.name.starts_with("sandbox.docker."), "{check:?}");
    }
    checks
}

/// The check's state and reason; `None` when it was left out.
fn of(checks: &[Check], name: &str) -> Option<(CheckState, String)> {
    let full = format!("sandbox.docker.{name}");
    checks
        .iter()
        .find(|check| check.name == full)
        .map(|check| (check.state, check.reason.clone()))
}

#[track_caller]
fn found(checks: &[Check], name: &str, state: CheckState, part: &str) {
    let got = of(checks, name);
    assert!(
        got.as_ref()
            .is_some_and(|(is, reason)| *is == state && reason.contains(part)),
        "{name}: {got:?}"
    );
}

fn with_bridge(fake: &Fake) {
    let network = NetworkInfo {
        name: "bridge".to_owned(),
        gateway: None,
        labels: BTreeMap::new(),
        created_at: None,
    };
    fake.state().networks.insert("bridge".to_owned(), network);
}

#[tokio::test]
async fn without_a_usable_engine_there_is_one_failure() {
    let fake = engine();
    fake.state().info.rootless = true;
    let checks = look(&fake, &config(), ONE).await;
    assert_eq!(checks.len(), 1);
    found(&checks, "engine", CheckState::Failure, "without root");

    let mut config = config();
    config.socket = std::env::temp_dir().join("krishiv-no-such-engine.sock");
    let checks = doctor::check(&config, ONE).await;
    assert_eq!(checks.len(), 1);
    found(&checks, "engine", CheckState::Failure, "does not answer");
    assert!(
        !format!("{checks:?}").contains("no-such-engine"),
        "{checks:?}"
    );
}

#[tokio::test]
async fn missing_isolation_fails_only_for_several_people() {
    for (install, state) in [(ONE, CheckState::Warning), (MANY, CheckState::Failure)] {
        let fake = engine();
        let checks = look(&fake, &config(), install).await;
        found(&checks, "engine", CheckState::Ok, "answers");
        found(&checks, "gvisor", state, "not installed");
        found(&checks, "disk_limit", state, NO_QUOTA);
        found(&checks, "wall", state, "");
        for left_out in ["bridge", "host_ports", "listeners"] {
            assert_eq!(of(&checks, left_out), None);
        }
        fake.state().quota = true;
        let checks = look(&fake, &config(), install).await;
        found(&checks, "disk_limit", state, "without gVisor");
    }
    let checks = look(&engine(), &config(), ONE).await;
    found(
        &checks,
        "wall",
        CheckState::Warning,
        "network access from your code is not limited on this install",
    );
}

#[tokio::test]
async fn a_check_that_could_not_run_is_a_warning() {
    let fake = engine();
    fake.state().info.runtimes.push("runsc".to_owned());
    let mut config = config();
    config.probe_image = None;
    let checks = look(&fake, &config, MANY).await;
    found(&checks, "gvisor", CheckState::Warning, "no image is set");
    found(
        &checks,
        "disk_limit",
        CheckState::Warning,
        "no image is set",
    );

    let (fake, config) = walled("");
    let checks = look(&fake, &config, MANY).await;
    found(&checks, "wall", CheckState::Warning, "unclear");
}

#[tokio::test]
async fn gvisor_is_ok_when_a_sandbox_has_its_kernel() {
    let fake = engine();
    fake.state().info.runtimes.push("runsc".to_owned());
    fake.state().prints = Some((0, "4.4.0\n".to_owned()));
    fake.state().quota = true;
    let checks = look(&fake, &config(), MANY).await;
    found(&checks, "gvisor", CheckState::Ok, "gVisor");
    found(&checks, "disk_limit", CheckState::Ok, "");
}

#[tokio::test]
async fn an_open_machine_is_a_failure_and_the_backend_starts_nothing() {
    let (fake, config) = walled(CLOSED);
    found(
        &look(&fake, &config, MANY).await,
        "wall",
        CheckState::Ok,
        "closed",
    );

    let (fake, config) = walled("80=timeout 5432=refused\n");
    let checks = look(&fake, &config, MANY).await;
    found(
        &checks,
        "wall",
        CheckState::Failure,
        "port 5432 of this machine (refused)",
    );
    assert!(of(&checks, "listeners").is_some());
    let backend = open(&fake, &config).await;
    assert!(
        backend.create(&spec(&config)).await.is_err(),
        "the backend refuses by itself"
    );
}

#[tokio::test]
async fn listeners_out_of_reach_are_a_failure_with_the_reason() {
    let (fake, config, _) = at_home(REACHED);
    let checks = doctor::check_with_engine(&fake, &config, ONE).await;
    found(&checks, "host_ports", CheckState::Ok, "reaches");
    found(
        &checks,
        "bridge",
        CheckState::Failure,
        "without its own network",
    );

    let (fake, config, _) = at_home(DROPPED);
    with_bridge(&fake);
    let checks = doctor::check_with_engine(&fake, &config, ONE).await;
    found(&checks, "host_ports", CheckState::Failure, "15002");
    found(&checks, "bridge", CheckState::Ok, "");
}

#[tokio::test]
async fn a_firewall_with_nothing_to_check_it_with_is_said() {
    for (install, state) in [(ONE, CheckState::Warning), (MANY, CheckState::Failure)] {
        let (fake, config) = proxied();
        let checks = look(&fake, &config, install).await;
        found(&checks, "wall", state, "no ports of this machine");
        assert_eq!(of(&checks, "listeners"), None);
    }
}

#[tokio::test]
async fn no_network_left_for_the_firewall_check_is_a_warning() {
    let (fake, config) = walled(CLOSED);
    fake.state().pools_used_up = true;
    let checks = look(&fake, &config, MANY).await;
    found(&checks, "wall", CheckState::Warning, "address pool");
    assert!(
        checks.iter().any(|check| check
            .fix
            .as_deref()
            .is_some_and(|fix| fix.contains("default-address-pools"))),
        "{checks:?}"
    );
}
