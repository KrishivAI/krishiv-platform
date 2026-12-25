// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The checks of this backend's host for `krishiv doctor`.
//!
//! They are those the backend makes itself, and they explain what it found; where the isolation is missing, it is the
//! backend that refuses to start sandboxes. They open no backend and sweep nothing, so they can run beside a
//! `platformd`. What they start in Docker they remove again.
//!
//! | Name | What it checks | Left out |
//! |---|---|---|
//! | `sandbox.docker.engine` | the engine answers, and runs as root | never |
//! | `sandbox.docker.gvisor` | a sandbox has gVisor's kernel | without an engine, like all below |
//! | `sandbox.docker.disk_limit` | a sandbox is held to its disk size | |
//! | `sandbox.docker.bridge` | Docker's own network is there | no host ports to reach, or a proxy |
//! | `sandbox.docker.host_ports` | a sandbox reaches this machine's listeners | no host ports to reach, or a proxy |
//! | `sandbox.docker.wall` | no sandbox reaches this machine's closed ports | |
//! | `sandbox.docker.listeners` | the closed ports are all that this machine listens on | no closed ports |
//!
//! What is missing is a failure on an install of several people and a warning on one of a single person, unless no
//! sandbox starts without it. A check that could not run is a warning.

use krishiv_platform_sandbox_backend::{Check, InstallKind, SandboxError};

use crate::client::BollardEngine;
use crate::engine::{Engine, EngineError};
use crate::{DockerConfig, disk, gvisor, listeners, reach, wall};

const ENGINE: &str = "sandbox.docker.engine";
const GVISOR: &str = "sandbox.docker.gvisor";
const DISK: &str = "sandbox.docker.disk_limit";
const BRIDGE: &str = "sandbox.docker.bridge";
const HOST_PORTS: &str = "sandbox.docker.host_ports";
const WALL: &str = "sandbox.docker.wall";
const LISTENERS: &str = "sandbox.docker.listeners";

const AGAIN: &str = "Make sure that the sandbox image is on this machine and that Docker answers, then check again.";

/// Checks the host of the Docker backend.
pub async fn check(config: &DockerConfig, install: InstallKind) -> Vec<Check> {
    match BollardEngine::open(&config.socket).await {
        Ok(engine) => check_with_engine(&engine, config, install).await,
        Err(e) => vec![no_engine(&e)],
    }
}

/// The same with an engine that is open already.
pub async fn check_with_engine<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    install: InstallKind,
) -> Vec<Check> {
    let info = match engine.info().await {
        Ok(info) => info,
        Err(e) => return vec![no_engine(&e)],
    };
    if info.rootless {
        return vec![Check::failure(
            ENGINE,
            "the Docker Engine runs without root, so the addresses of its containers are not reachable",
            "Use a Docker Engine that runs as root.",
        )];
    }
    let mut checks = vec![Check::ok(
        ENGINE,
        "the Docker Engine answers, and runs as root",
    )];

    let runtime = gvisor::choose(engine, config, &info).await;
    checks.push(match &runtime.limit {
        None => Check::ok(GVISOR, "sandboxes run under gVisor (runsc)"),
        Some(limit) if runtime.unknown => Check::warning(GVISOR, limit, AGAIN),
        Some(limit) => missing(
            install,
            GVISOR,
            limit,
            "Install gVisor and register it with Docker as the runtime runsc (`runsc install`), then restart Docker.",
        ),
    });

    let disk = disk::check(engine, config, runtime.isolation).await;
    checks.push(match &disk.limit {
        None => Check::ok(DISK, "the engine holds a sandbox to its disk size"),
        Some(limit) if disk.unknown => Check::warning(DISK, limit, AGAIN),
        // The size is there; what is missing is gVisor, which may only be unchecked.
        Some(limit) if disk.sized && runtime.unknown => Check::warning(DISK, limit, AGAIN),
        Some(limit) if disk.sized => missing(install, DISK, limit, "Install gVisor."),
        Some(limit) => missing(
            install,
            DISK,
            limit,
            "Put Docker's data on an XFS file system that is mounted with the option pquota.",
        ),
    });

    let name = runtime.name.as_deref();
    if let Some(host) = config.host_ports.clone().filter(|_| config.proxy.is_none()) {
        checks.push(bridge(engine).await);
        let keeper = reach::Keeper::new(host, info.pools);
        checks.push(host_ports(keeper.pass(engine, config, name).await));
    }
    checks.push(closed(engine, config, install, name).await);
    if !config.wall_ports.is_empty() {
        checks.push(others(config, listeners::open().await));
    }
    checks
}

/// A part of the isolation that is not there.
fn missing(install: InstallKind, name: &'static str, reason: &str, fix: &str) -> Check {
    match install {
        InstallKind::SinglePerson => Check::warning(name, reason, fix),
        InstallKind::MultiPerson => Check::failure(name, reason, fix),
    }
}

/// The engine's own text can hold the path of its socket, which is not repeated.
fn no_engine(error: &EngineError) -> Check {
    Check::failure(
        ENGINE,
        &format!(
            "the Docker Engine does not answer: {}",
            error.cause().as_str()
        ),
        "Start Docker, and make sure that the user of platformd may use its socket.",
    )
}

async fn bridge<E: Engine>(engine: &E) -> Check {
    match engine.network(reach::BRIDGE).await {
        Ok(Some(_)) => Check::ok(BRIDGE, "Docker's own network is there"),
        Ok(None) => Check::failure(
            BRIDGE,
            "Docker runs without its own network (bridge), through which sandboxes reach this machine",
            "Take the line \"bridge\": \"none\" out of /etc/docker/daemon.json, then restart Docker.",
        ),
        Err(e) => Check::warning(
            BRIDGE,
            &format!("Docker's own network could not be checked: {e}"),
            AGAIN,
        ),
    }
}

fn host_ports(found: Result<(), SandboxError>) -> Check {
    match found {
        Ok(()) => Check::ok(HOST_PORTS, "a sandbox reaches this machine's listeners"),
        Err(SandboxError::HostUnreachable { reason }) => Check::failure(
            HOST_PORTS,
            &reason,
            "Let the firewall of this machine accept connections from Docker's networks to these ports.",
        ),
        Err(e) => Check::warning(HOST_PORTS, &e.to_string(), AGAIN),
    }
}

async fn closed<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    install: InstallKind,
    runtime: Option<&str>,
) -> Check {
    if config.proxy.is_none() {
        return match install {
            InstallKind::SinglePerson => Check::warning(
                WALL,
                "network access from your code is not limited on this install",
                "Nothing, while you are the only one who uses this install. For several people, set it up as an \
                 install of several people.",
            ),
            InstallKind::MultiPerson => Check::failure(
                WALL,
                "no egress proxy is set, so a sandbox with a way out reaches every host",
                "Set the image of the egress proxy.",
            ),
        };
    }
    if config.wall_ports.is_empty() {
        return missing(
            install,
            WALL,
            "no ports of this machine are set to check its firewall with",
            "Set the ports that no sandbox may reach.",
        );
    }
    match wall::Keeper::new().look(engine, config, runtime).await {
        Ok(()) => Check::ok(WALL, "this machine's ports are closed to sandboxes"),
        Err(open) if open.reached => Check::failure(
            WALL,
            &open.reason,
            "Add a firewall rule that drops new connections from Docker's networks to this machine. It comes after \
             the rule that accepts established connections, and before every rule that rejects them or accepts new \
             ones: a port that answers \"refused\" counts as reached.",
        ),
        Err(open) if open.pools_used_up => Check::warning(
            WALL,
            &open.reason,
            "Add address ranges under \"default-address-pools\" in /etc/docker/daemon.json, then restart Docker.",
        ),
        Err(open) => Check::warning(WALL, &open.reason, AGAIN),
    }
}

/// The listeners of this machine that the check of the firewall does not dial.
fn others(
    config: &DockerConfig,
    open: Result<std::collections::BTreeSet<u16>, &'static str>,
) -> Check {
    let open = match open {
        Ok(open) => open,
        Err(reason) => {
            return Check::warning(
                LISTENERS,
                reason,
                "Run the check on the machine itself, as a user that may read /proc/net.",
            );
        }
    };
    let left: Vec<String> = open
        .iter()
        .filter(|port| !config.wall_ports.contains(port))
        .map(u16::to_string)
        .collect();
    if left.is_empty() {
        return Check::ok(
            LISTENERS,
            "the check of the firewall dials every port this machine listens on",
        );
    }
    Check::warning(
        LISTENERS,
        &format!(
            "this machine also listens on ports that the check of the firewall does not dial: {}",
            left.join(", ")
        ),
        "Add the ports that no sandbox may reach to the setting sandbox.wall_probe.extra_ports, or close them.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_sandbox_backend::CheckState;

    #[test]
    fn a_host_check_that_could_not_run_is_no_failure() {
        let closed = host_ports(Err(SandboxError::HostUnreachable {
            reason: "port 8080".to_owned(),
        }));
        assert_eq!(closed.state, CheckState::Failure);
        let unsure = host_ports(Err(SandboxError::Unavailable {
            reason: "no answer".to_owned(),
        }));
        assert_eq!(unsure.state, CheckState::Warning);
        assert_eq!(host_ports(Ok(())).state, CheckState::Ok);
    }
}
