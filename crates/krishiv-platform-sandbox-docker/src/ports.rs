// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which ports of this machine a container reaches: `krishiv-sandboxd dial` in a container like a sandbox's.

use krishiv_platform_sandbox_backend::label;

use crate::engine::{ContainerSpec, Engine, EngineError, HostName, Purpose};
use crate::{DockerConfig, gvisor};

/// What one port takes in the output at most: `65535=unreachable` and a space.
const PORT_OUTPUT: usize = 18;

/// What became of the connection to one port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Word {
    Connected,
    Refused,
    Timeout,
    Unreachable,
    Error,
}

impl Word {
    fn read(word: &str) -> Option<Self> {
        [
            Self::Connected,
            Self::Refused,
            Self::Timeout,
            Self::Unreachable,
            Self::Error,
        ]
        .into_iter()
        .find(|known| known.as_str() == word)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::Unreachable => "unreachable",
            Self::Error => "error",
        }
    }
}

/// A container for a check: what a sandbox's has, without its files.
pub(crate) fn container(
    config: &DockerConfig,
    runtime: Option<&str>,
    name: &str,
    image: String,
    argv: Vec<String>,
) -> ContainerSpec {
    ContainerSpec {
        name: name.to_owned(),
        image,
        argv,
        labels: [(label::INSTALL.to_owned(), config.install.0.to_string())].into(),
        runtime: runtime.map(str::to_owned),
        network: Some(name.to_owned()),
        host_names: Vec::new(),
        purpose: Purpose::Sandbox,
        memory_bytes: gvisor::PROBE_MEMORY,
        cpu_millis: 1000,
        tmp_bytes: 1 << 20,
        mounts: Vec::new(),
    }
}

/// Dials the ports of `to` from a container on the network of the same name, and gives its answer as it is. `to` is
/// an address, or one of `host_names`.
pub(crate) async fn dial<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    mut container: ContainerSpec,
    (to, host_names): (String, Vec<HostName>),
    ports: &[u16],
) -> Result<String, EngineError> {
    container.argv = vec![config.agent.display().to_string(), "dial".to_owned(), to];
    container.argv.extend(ports.iter().map(u16::to_string));
    container.host_names = host_names;
    gvisor::said(engine, &container, 64 + PORT_OUTPUT * ports.len()).await
}

/// What the agent says of the ports: one `port=word` for each, in the order asked. `None` for anything else.
pub(crate) fn words(ports: &[u16], said: &str) -> Option<Vec<(u16, Word)>> {
    let mut said = said.split_whitespace();
    let mut words = Vec::with_capacity(ports.len());
    for port in ports {
        let (of, word) = said.next()?.split_once('=')?;
        if of != port.to_string() {
            return None;
        }
        words.push((*port, Word::read(word)?));
    }
    said.next().is_none().then_some(words)
}
