// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox lines of the report: the Docker backend's own checks of this host
//! ([`krishiv_platform_sandbox_docker::doctor`]), with the settings `serve` would give it.
//!
//! Nothing is added for an install with no `docker` sandboxes. The checks start containers and remove them again; no
//! sandbox is started, so no control key is read or made.

use std::borrow::Cow;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use krishiv_platform_sandbox_backend::{Check as BackendCheck, CheckState, InstallId, InstallKind};
use krishiv_platform_store::Store;
use krishiv_platform_types::doctor::{CheckStatus, Finding};

use super::{CHECK_TIMEOUT, Found, Line};
use crate::sandbox_loop::SandboxSettings;
use crate::serve::ServeConfig;

/// The bound on a Docker Engine that hangs. The backend bounds each of its steps; together they can take about two
/// minutes, and cutting them short leaves containers behind for `serve` to remove.
const SANDBOX_TIMEOUT: Duration = Duration::from_secs(300);

const SAME_ENVIRONMENT: &str =
    "run it with the environment `platformd serve` has; `serve` names the variable";

pub(super) async fn lines(
    store: Option<&Store>,
    var: &impl Fn(&str) -> Option<String>,
) -> Vec<Line> {
    // The ports closed to sandboxes follow from all of serve's settings.
    let (settings, listeners_read) = match ServeConfig::from_vars(var) {
        Ok(config) => (config.sandboxes, true),
        Err(_) => match SandboxSettings::from_vars(var) {
            Ok(settings) => (settings, false),
            Err(_) => {
                return vec![line(
                    "sandbox-settings",
                    Finding::failure(
                        "a sandbox setting is missing or malformed, or two backends are set",
                        SAME_ENVIRONMENT,
                    ),
                )];
            }
        },
    };
    let Some(SandboxSettings::Docker(mut docker)) = settings else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    // An install one person uses closes no port, as `serve` has it.
    if !listeners_read && docker.install == InstallKind::MultiPerson {
        docker.wall_ports.clone_from(&docker.extra_ports);
        lines.push(line(
            "sandbox-closed-ports",
            Finding::warning(
                "serve's settings could not be read: of the ports closed to sandboxes only the extra ones are checked",
                SAME_ENVIRONMENT,
            ),
        ));
    }
    let identity = match store {
        Some(store) => tokio::time::timeout(CHECK_TIMEOUT, store.install_identity())
            .await
            .ok()
            .and_then(Result::ok)
            .flatten(),
        None => None,
    };
    let Some(identity) = identity else {
        lines.push(line(
            "sandbox",
            Finding::warning(
                "the sandbox host was not checked: the install has no identity yet, or the database did not answer",
                "run `platformd init` if the install is new, then the doctor again",
            ),
        ));
        return lines;
    };
    let config = docker.host_check(InstallId(identity.org_id));
    let checked = tokio::time::timeout(
        SANDBOX_TIMEOUT,
        krishiv_platform_sandbox_docker::doctor::check(&config, docker.install),
    )
    .await;
    match checked {
        Ok(checks) => lines.extend(
            checks
                .into_iter()
                .filter(|check| applies(check.name, docker.install))
                .map(found),
        ),
        Err(_) => lines.push(line(
            "sandbox",
            Finding::failure(
                "the checks of the sandbox host did not finish in time",
                "look at the Docker Engine: it may hang; a container the check left is removed by `serve`",
            ),
        )),
    }
    lines
}

fn line(name: &'static str, finding: Finding) -> Line {
    Line {
        name,
        finding: finding.into(),
    }
}

/// Whether the backend's check says something about an install of this kind. With no closed port, which is how an
/// install one person uses is, the backend can only warn that none is set.
fn applies(check: &str, install: InstallKind) -> bool {
    check != "sandbox.docker.wall" || install == InstallKind::MultiPerson
}

/// The backend's reasons can quote Docker or name this machine's addresses, so they are [`redacted`]. Its fixes are
/// fixed sentences.
fn found(check: BackendCheck) -> Line {
    Line {
        name: check.name,
        finding: Found {
            status: match check.state {
                CheckState::Ok => CheckStatus::Ok,
                CheckState::Warning => CheckStatus::Warning,
                CheckState::Failure => CheckStatus::Failure,
            },
            reason: Cow::Owned(redacted(&check.reason)),
            fix: check.fix.map(Cow::Owned),
        },
    }
}

/// `text` with every word that is a path, a URL, an address, a range of addresses or a pinned image replaced.
fn redacted(text: &str) -> String {
    let hidden = |word: &str| {
        // Brackets stay: they are part of an IPv6 address with a port.
        let word = word.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || "/[]".contains(c)));
        word.contains('/')
            || word.contains("@sha256:")
            || word.parse::<SocketAddr>().is_ok()
            || word.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
    };
    text.split_whitespace()
        .map(|word| if hidden(word) { "[hidden]" } else { word })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::{InstallKind, applies, redacted};

    #[test]
    fn an_install_of_one_person_has_no_closed_ports_to_check() {
        assert!(!applies("sandbox.docker.wall", InstallKind::SinglePerson));
        assert!(applies("sandbox.docker.wall", InstallKind::MultiPerson));
        assert!(applies("sandbox.docker.engine", InstallKind::SinglePerson));
    }

    #[test]
    fn paths_addresses_and_images_are_hidden_and_the_words_and_ports_stay() {
        assert_eq!(
            redacted(
                "failed: (/run/user/docker.sock), 10.1.2.3: 172.17.0.0/16 [fd00::1]:8080, [fd00::2] fd00::1 \
                 registry.example@sha256:00 port 8080, 9000."
            ),
            "failed: [hidden] [hidden] [hidden] [hidden] [hidden] [hidden] [hidden] port 8080, 9000."
        );
    }
}
