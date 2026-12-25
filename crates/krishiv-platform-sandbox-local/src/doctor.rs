// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The checks of this backend's host for `krishiv doctor`.
//!
//! They only read: they open no backend, make no directory or cgroup and start nothing, so they can run beside a
//! `platformd`.
//!
//! | Name | What it checks |
//! |---|---|
//! | `sandbox.local_process.setup` | the sandbox directory and the programs can be used |
//! | `sandbox.local_process.limits` | CPU, memory and the number of processes are held |
//! | `sandbox.local_process.user` | user code has a user of its own, which it never has with this backend |
//!
//! What is missing is a failure on an install of several people and a warning on one of a single person, unless no
//! sandbox starts without it.

use krishiv_platform_backend_common::cgroup::Cgroups;
use krishiv_platform_sandbox_backend::{Check, InstallKind, SandboxError};

use crate::{LocalConfig, NO_OWN_USER, shared, unavailable, usable};

const SETUP: &str = "sandbox.local_process.setup";
const LIMITS: &str = "sandbox.local_process.limits";
const USER: &str = "sandbox.local_process.user";

/// Checks the host of the `local-process` backend.
pub async fn check(config: &LocalConfig, install: InstallKind) -> Vec<Check> {
    let config = config.clone();
    let found = tokio::task::spawn_blocking(move || {
        let cgroup = config.cgroup.as_deref();
        (
            usable(&config),
            cgroup.map(|root| Cgroups::check(root).map_err(shared)),
        )
    })
    .await;
    let (setup, cgroup) = match found {
        Ok(found) => found,
        Err(e) => {
            let cut = unavailable(format!("the check was cut off: {e}"));
            return vec![Check::warning(SETUP, &reason(&cut), "Check again.")];
        }
    };
    vec![
        match setup {
            Ok(()) => Check::ok(SETUP, "the sandbox directory and the programs can be used"),
            Err(e) => Check::failure(
                SETUP,
                &reason(&e),
                "Set the sandbox directory to a short absolute path, and install the sandbox programs of this \
                 release.",
            ),
        },
        match cgroup {
            Some(Ok(())) => Check::ok(
                LIMITS,
                "a sandbox is held to its CPU, memory and number of processes",
            ),
            Some(Err(e)) => Check::failure(
                LIMITS,
                &reason(&e),
                "Give platformd a cgroup v2 subtree of its own with the memory and pids controllers (systemd: \
                 Delegate=yes).",
            ),
            None => missing(
                install,
                LIMITS,
                "no cgroup is set, so nothing holds a sandbox to its CPU, memory and number of processes",
                "Set a cgroup v2 subtree for sandboxes.",
            ),
        },
        missing(
            install,
            USER,
            NO_OWN_USER,
            "Use the Docker backend with gVisor when people share this install or run code they do not trust.",
        ),
    ]
}

fn missing(install: InstallKind, name: &'static str, reason: &str, fix: &str) -> Check {
    match install {
        InstallKind::SinglePerson => Check::warning(name, reason, fix),
        InstallKind::MultiPerson => Check::failure(name, reason, fix),
    }
}

/// The text of the error without its kind in front.
fn reason(error: &SandboxError) -> String {
    match error {
        SandboxError::Invalid { reason } | SandboxError::Unavailable { reason } => reason.clone(),
        other => other.to_string(),
    }
}
