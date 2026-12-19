// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether the machine's firewall keeps sandboxes away from the machine itself. A network without a way out still has
//! the machine in it, at the gateway's address, and Docker closes none of its ports. So a container on such a network
//! dials them. Only silence counts as closed: a refusal shows that the packet arrived.

use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_sandbox_backend::label;
use krishiv_platform_types::log::Cause;
use tokio::time::Instant;
use uuid::Uuid;

use crate::engine::{ContainerSpec, Engine, EngineError, NetworkSpec, Purpose};
use crate::{DockerConfig, gvisor};

/// The time between two checks when no sandbox is made.
pub(crate) const EVERY: Duration = Duration::from_mins(15);

/// How long after its end a check still answers for the next sandbox.
const SHARED_FOR: Duration = Duration::from_secs(5);

/// How long a check may take, and then the removal of what it made.
const LIMIT: Duration = Duration::from_secs(10);

/// What one port takes in the output at most: `65535=unreachable` and a space.
const PORT_OUTPUT: usize = 18;

/// Why the machine does not count as closed to sandboxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Open {
    pub(crate) reason: String,
    /// The reason as the log may have it, without names and texts from outside.
    cause: Cause,
    /// Docker had no network left for the check.
    pub(crate) pools_used_up: bool,
}

impl Open {
    fn because(cause: impl Into<Cause>) -> Self {
        let cause = cause.into();
        Self {
            reason: cause.as_str().to_owned(),
            cause,
            pools_used_up: false,
        }
    }
}

impl From<EngineError> for Open {
    fn from(error: EngineError) -> Self {
        Self {
            reason: format!("the check of the machine's firewall failed: {error}"),
            cause: Cause::new("the check of the machine's firewall failed: ").cause(&error.cause()),
            pools_used_up: matches!(error, EngineError::PoolsUsedUp(_)),
        }
    }
}

type Found = Result<(), Open>;

/// The checks and their last result.
#[derive(Debug)]
pub(crate) struct Keeper {
    /// The last check's end and result. Held during a check, so there is one at a time.
    turn: tokio::sync::Mutex<Option<(Instant, Found)>>,
    /// The last result again, for those who cannot wait for a check.
    last: Mutex<Found>,
}

impl Keeper {
    pub(crate) fn new() -> Self {
        Self {
            turn: tokio::sync::Mutex::default(),
            last: Mutex::new(Err(Open::because("the machine's firewall was not checked"))),
        }
    }

    /// The last result, without a check.
    pub(crate) fn last(&self) -> Found {
        self.last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Checks, unless a check has just ended.
    pub(crate) async fn look<E: Engine>(
        &self,
        engine: &E,
        config: &DockerConfig,
        runtime: Option<&str>,
    ) -> Found {
        let mut turn = self.turn.lock().await;
        if let Some((ended, found)) = &*turn
            && ended.elapsed() < SHARED_FOR
        {
            return found.clone();
        }
        let found = check(engine, config, runtime).await;
        *turn = Some((Instant::now(), found.clone()));
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != found {
            match &found {
                Ok(()) => tracing::info!("this machine's ports are closed to sandboxes"),
                Err(open) => tracing::warn!(
                    cause = %open.cause,
                    "this machine does not count as closed to sandboxes, so no new one is made"
                ),
            }
            last.clone_from(&found);
        }
        found
    }
}

async fn check<E: Engine>(engine: &E, config: &DockerConfig, runtime: Option<&str>) -> Found {
    if config.proxy.is_none() {
        return Err(Open::because(
            "no egress proxy is set, so a sandbox with a way out reaches every host",
        ));
    }
    let name = format!("{}{}", crate::PROBE_PREFIX, Uuid::now_v7().simple());
    let found = match tokio::time::timeout(LIMIT, probe(engine, config, runtime, &name)).await {
        Ok(found) => found,
        Err(_) => Err(Open::because(
            Cause::new("the check of the machine's firewall gave no answer in ").duration(LIMIT),
        )),
    };
    // A create waits for this, also with an engine that hangs. What is not removed now is removed by a later sweep.
    let _ = tokio::time::timeout(LIMIT, async {
        let _ = engine.remove_container(&name).await;
        let _ = engine.remove_network(&name).await;
    })
    .await;
    found
}

async fn probe<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    runtime: Option<&str>,
    name: &str,
) -> Found {
    let Some(image) = &config.probe_image else {
        return Err(Open::because(
            "no image is set to check the machine's firewall with",
        ));
    };
    let resolved = engine
        .image(&image.reference, &image.digest)
        .await?
        .ok_or_else(|| {
            let missing = "the image to check the machine's firewall with is missing";
            Open {
                reason: format!("{missing}: {}", image.reference),
                ..Open::because(missing)
            }
        })?;
    let labels = [(label::INSTALL.to_owned(), config.install.0.to_string())];
    engine
        .create_network(&NetworkSpec {
            name: name.to_owned(),
            internal: true,
            fixed_addresses: false,
            labels: labels.clone().into(),
        })
        .await?;
    let gateway = engine
        .network(name)
        .await?
        .and_then(|network| network.gateway)
        .ok_or_else(|| {
            Open::because("the network to check the machine's firewall from has no gateway")
        })?;
    let said = gvisor::said(
        engine,
        &ContainerSpec {
            name: name.to_owned(),
            image: resolved,
            argv: argv(config, gateway),
            labels: labels.into(),
            runtime: runtime.map(str::to_owned),
            network: Some(name.to_owned()),
            host_names: Vec::new(),
            purpose: Purpose::Sandbox,
            memory_bytes: gvisor::PROBE_MEMORY,
            cpu_millis: 1000,
            tmp_bytes: 1 << 20,
            mounts: Vec::new(),
        },
        64 + PORT_OUTPUT * config.wall_ports.len(),
    )
    .await?;
    read(&config.wall_ports, &said)
}

fn argv(config: &DockerConfig, gateway: IpAddr) -> Vec<String> {
    let mut argv = vec![
        config.agent.display().to_string(),
        "dial".to_owned(),
        gateway.to_string(),
    ];
    argv.extend(config.wall_ports.iter().map(u16::to_string));
    argv
}

/// What the agent says of the ports: one `port=word` for each, in the order asked. Anything else closes nothing.
fn read(ports: &[u16], said: &str) -> Found {
    let unclear = || Open::because("the check of the machine's firewall gave an unclear answer");
    let mut words = said.split_whitespace();
    let mut open = None;
    for port in ports {
        let (of, word) = words
            .next()
            .and_then(|word| word.split_once('='))
            .ok_or_else(unclear)?;
        if of != port.to_string() {
            return Err(unclear());
        }
        match word {
            "timeout" | "unreachable" => {}
            "connected" => {
                open.get_or_insert((port, "connected"));
            }
            "refused" => {
                open.get_or_insert((port, "refused"));
            }
            "error" => {
                open.get_or_insert((port, "error"));
            }
            _ => return Err(unclear()),
        }
    }
    if words.next().is_some() {
        return Err(unclear());
    }
    match open {
        None => Ok(()),
        Some((port, "error")) => Err(Open::because(
            Cause::new("the check of the machine's firewall could not dial port ")
                .number(usize::from(*port)),
        )),
        Some((port, word)) => Err(Open::because(
            Cause::new("a sandbox reaches port ")
                .number(usize::from(*port))
                .words(" of this machine (")
                .words(word)
                .words("): its firewall has to drop what comes from Docker's networks"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_silence_on_every_port_closes_the_machine() {
        assert_eq!(read(&[80, 5432], "80=timeout 5432=unreachable"), Ok(()));
        for (said, part) in [
            ("80=timeout 5432=refused", "port 5432"),
            ("80=connected 5432=refused", "port 80"),
            ("80=error 5432=timeout", "could not dial port 80"),
            ("80=timeout", "unclear"),
            ("", "unclear"),
            ("5432=timeout 80=timeout", "unclear"),
            ("80=timeout 5432=timeout 1=timeout", "unclear"),
            ("80=timeout 5432=closed", "unclear"),
            ("80 timeout 5432 timeout", "unclear"),
        ] {
            let reason = read(&[80, 5432], said).err().map(|open| open.reason);
            assert!(
                reason.as_ref().is_some_and(|r| r.contains(part)),
                "{said:?}: {reason:?}"
            );
        }
    }
}
