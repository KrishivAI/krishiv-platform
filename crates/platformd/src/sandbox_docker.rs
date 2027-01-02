// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The settings of `docker` sandboxes ([`DOCKER_SOCKET`] and the rest), and what the backend is given: each agent's
//! identity and who may call it.
//!
//! The egress proxy and the image with the agent in it are required: the proxy enforces the lists of hosts and is how
//! a sandbox reaches the install, and the image is how gVisor and the wall around this machine are checked.

use std::path::PathBuf;
use std::sync::Arc;

use krishiv_platform_sandbox_backend::{InCellEndpoint, InstallId, InstallKind};
use krishiv_platform_sandbox_docker::{
    AgentIdentity, AgentKeys, Callers, DockerConfig, EgressProxy, PinnedImage,
};
use krishiv_platform_sandboxes::credential::ControlKey;
use krishiv_platform_sandboxes::identity::Service;
use krishiv_sandbox_protocol::ServiceKind;

use crate::compute_loop::boolean;
use crate::sandbox_loop::SINGLE_PERSON;
use crate::sandbox_wall::extra_ports;
use crate::serve::ServeError;

/// The image Python notebook kernels run in; unset: `docker` sandboxes run no kernel.
pub const KERNEL_IMAGE: &str = "KRISHIV_NOTEBOOKS_KERNEL_IMAGE";

/// The socket of the Docker Engine. Setting it turns `docker` sandboxes on.
pub const DOCKER_SOCKET: &str = "KRISHIV_SANDBOXES_DOCKER_SOCKET";
/// The path of `krishiv-sandboxd` in the sandbox images (required with the socket).
pub const DOCKER_AGENT: &str = "KRISHIV_SANDBOXES_DOCKER_AGENT";
/// The path of `krishiv-sandbox-files` in the sandbox images (required with the socket).
pub const DOCKER_HELPER: &str = "KRISHIV_SANDBOXES_DOCKER_HELPER";
/// The image for a workspace that has set none, as `name@sha256:...`.
pub const DOCKER_IMAGE: &str = "KRISHIV_SANDBOXES_DOCKER_IMAGE";
/// An image with the agent in it, on this machine already, as `name@sha256:...` (required with the socket).
pub const DOCKER_PROBE_IMAGE: &str = "KRISHIV_SANDBOXES_DOCKER_PROBE_IMAGE";
/// The egress proxy's image, on this machine already, as `name@sha256:...` (required with the socket).
pub const DOCKER_PROXY_IMAGE: &str = "KRISHIV_SANDBOXES_DOCKER_PROXY_IMAGE";
/// The proxy's program in its image (required with the socket).
pub const DOCKER_PROXY_PROGRAM: &str = "KRISHIV_SANDBOXES_DOCKER_PROXY_PROGRAM";
/// More ranges (`address/prefix`) closed for every sandbox, separated by commas, such as this machine's public
/// addresses.
pub const DOCKER_PROXY_CLOSED: &str = "KRISHIV_SANDBOXES_DOCKER_PROXY_CLOSED";
/// Where the egress proxy reaches Spark Connect, as `host:port` (required with the socket).
pub const DOCKER_CONNECT: &str = "KRISHIV_SANDBOXES_DOCKER_CONNECT";
/// Where the egress proxy reaches Flight SQL, as `host:port`; unset: sandboxes are told of none.
pub const DOCKER_FLIGHT_SQL: &str = "KRISHIV_SANDBOXES_DOCKER_FLIGHT_SQL";

/// The settings of `docker` sandboxes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerSandboxSettings {
    /// The Docker Engine's socket.
    pub socket: PathBuf,
    /// The agent's path in the images.
    pub agent: PathBuf,
    /// The file helper's path in the images.
    pub helper: PathBuf,
    /// The image for a workspace that has set none.
    pub image: Option<PinnedImage>,
    /// The image of the Python notebook kernels ([`KERNEL_IMAGE`]).
    pub kernel_image: Option<PinnedImage>,
    /// The image gVisor and the wall are checked with.
    pub probe_image: PinnedImage,
    /// The egress proxy.
    pub proxy: EgressProxy,
    /// Spark Connect, as the proxy reaches it.
    pub connect: InCellEndpoint,
    /// Flight SQL, as the proxy reaches it.
    pub flight_sql: Option<InCellEndpoint>,
    /// Who uses the install: several, unless [`SINGLE_PERSON`] says one.
    pub install: InstallKind,
    /// The ports of [`EXTRA_PORTS`](crate::sandbox_wall::EXTRA_PORTS).
    pub extra_ports: Vec<u16>,
    /// The ports of this machine that no sandbox may reach ([`wall_ports`](crate::sandbox_wall::wall_ports)), which
    /// whoever has the whole configuration fills in.
    pub wall_ports: Vec<u16>,
}

impl DockerSandboxSettings {
    /// Reads the settings through `var`; `None` when [`DOCKER_SOCKET`] is unset or empty.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing or malformed.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let set = |name: &str| var(name).filter(|value| !value.is_empty());
        let Some(socket) = set(DOCKER_SOCKET) else {
            return Ok(None);
        };
        let required = |name: &str| {
            set(name).ok_or_else(|| {
                ServeError::Config(format!("{name} is not set, and {DOCKER_SOCKET} is"))
            })
        };
        let pinned = |name: &str| image(name, &required(name)?);
        let single = set(SINGLE_PERSON)
            .map(|text| boolean(SINGLE_PERSON, &text))
            .transpose()?;
        Ok(Some(Self {
            socket: socket.into(),
            agent: required(DOCKER_AGENT)?.into(),
            helper: required(DOCKER_HELPER)?.into(),
            image: set(DOCKER_IMAGE)
                .map(|text| image(DOCKER_IMAGE, &text))
                .transpose()?,
            kernel_image: set(KERNEL_IMAGE)
                .map(|text| image(KERNEL_IMAGE, &text))
                .transpose()?,
            probe_image: pinned(DOCKER_PROBE_IMAGE)?,
            proxy: EgressProxy {
                image: pinned(DOCKER_PROXY_IMAGE)?,
                program: required(DOCKER_PROXY_PROGRAM)?.into(),
                closed: set(DOCKER_PROXY_CLOSED)
                    .map(|list| {
                        list.split(',')
                            .map(str::trim)
                            .filter(|range| !range.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            connect: endpoint("connect", DOCKER_CONNECT, &required(DOCKER_CONNECT)?)?,
            flight_sql: set(DOCKER_FLIGHT_SQL)
                .map(|text| endpoint("flight-sql", DOCKER_FLIGHT_SQL, &text))
                .transpose()?,
            install: if single == Some(true) {
                InstallKind::SinglePerson
            } else {
                InstallKind::MultiPerson
            },
            extra_ports: extra_ports(var)?,
            wall_ports: Vec::new(),
        }))
    }

    /// What a sandbox is told of.
    #[must_use]
    pub fn services(&self) -> Vec<Service> {
        let service = |kind, at: &InCellEndpoint, scheme| Service {
            kind,
            at: at.clone(),
            scheme,
            rest: "",
        };
        let connect = service(ServiceKind::Connect, &self.connect, "sc");
        let flight_sql = self
            .flight_sql
            .as_ref()
            .map(|at| service(ServiceKind::FlightSql, at, "grpc"));
        std::iter::once(connect).chain(flight_sql).collect()
    }

    /// The backend's configuration.
    #[must_use]
    pub fn backend(&self, install: InstallId, callers: Callers, key: ControlKey) -> DockerConfig {
        self.config(install, callers, agent_keys(key))
    }

    /// What `platformd doctor` checks the host with: it starts no sandbox, so it has no caller and no key.
    pub(crate) fn host_check(&self, install: InstallId) -> DockerConfig {
        let callers = Callers {
            ca: String::new(),
            control: String::new(),
            data: None,
        };
        let keys: AgentKeys = Arc::new(|_| Err("the doctor starts no sandbox".to_owned()));
        self.config(install, callers, keys)
    }

    fn config(&self, install: InstallId, callers: Callers, keys: AgentKeys) -> DockerConfig {
        DockerConfig {
            install,
            agent: self.agent.clone(),
            helper: self.helper.clone(),
            callers,
            keys,
            probe_image: Some(self.probe_image.clone()),
            socket: self.socket.clone(),
            proxy: Some(self.proxy.clone()),
            wall_ports: self.wall_ports.clone(),
            host_ports: None,
        }
    }
}

/// Each sandbox's agent identity, derived from the control key: the same after a restart, and the one the manager
/// looks for when it connects.
fn agent_keys(key: ControlKey) -> AgentKeys {
    Arc::new(move |sandbox| {
        let derived = key.agent_key(sandbox).map_err(|e| e.to_string())?;
        Ok(AgentIdentity {
            certificate: derived.certificate().map_err(|e| e.to_string())?,
            key: derived.private_key().map_err(|e| e.to_string())?,
        })
    })
}

/// The image in `text`, the value of the variable `name`.
fn image(name: &str, text: &str) -> Result<PinnedImage, ServeError> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    text.split_once('@')
        .filter(|(reference, digest)| {
            !reference.is_empty()
                && digest
                    .strip_prefix("sha256:")
                    .is_some_and(|d| d.len() == 64 && d.bytes().all(hex))
        })
        .map(|(reference, digest)| PinnedImage {
            reference: reference.to_owned(),
            digest: digest.to_owned(),
        })
        .ok_or_else(|| {
            ServeError::Config(format!(
                "{name}: `{text}` is not an image pinned as `name@sha256:` and 64 hex digits"
            ))
        })
}

/// The endpoint `endpoint_name` at `text`, the value of the variable `name`.
fn endpoint(endpoint_name: &str, name: &str, text: &str) -> Result<InCellEndpoint, ServeError> {
    let parsed = text.rsplit_once(':').and_then(|(host, port)| {
        // An IPv6 address is written in brackets.
        let host = match host.strip_prefix('[') {
            Some(inner) => inner.strip_suffix(']')?,
            None if host.contains(':') => return None,
            None => host,
        };
        let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
        (!host.is_empty()).then(|| (host.to_owned(), port))
    });
    let (host, port) =
        parsed.ok_or_else(|| ServeError::Config(format!("{name}: `{text}` is not `host:port`")))?;
    Ok(InCellEndpoint {
        name: endpoint_name.to_owned(),
        host,
        port,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use krishiv_platform_types::{PlatformId as _, SandboxId};
    use uuid::Uuid;
    use zeroize::Zeroizing;

    use super::*;
    use crate::sandbox_wall::EXTRA_PORTS;

    const DIGEST: &str =
        "reg/sbx@sha256:0000000000000000000000000000000000000000000000000000000000000001";

    const FULL: [(&str, &str); 7] = [
        (DOCKER_SOCKET, "/var/run/docker.sock"),
        (DOCKER_AGENT, "/opt/krishiv/krishiv-sandboxd"),
        (DOCKER_HELPER, "/opt/krishiv/krishiv-sandbox-files"),
        (DOCKER_PROBE_IMAGE, DIGEST),
        (DOCKER_PROXY_IMAGE, DIGEST),
        (DOCKER_PROXY_PROGRAM, "/usr/local/bin/krishiv-egress-proxy"),
        (DOCKER_CONNECT, "10.0.0.5:15002"),
    ];

    /// The full settings with `changes` over them. An empty value counts as unset.
    fn read(changes: &[(&str, &str)]) -> Result<Option<DockerSandboxSettings>, String> {
        let map: HashMap<String, String> = FULL
            .iter()
            .chain(changes)
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        DockerSandboxSettings::from_vars(&|name: &str| map.get(name).cloned())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn without_the_socket_there_are_none_and_with_it_the_rest_is_required() {
        assert_eq!(read(&[(DOCKER_SOCKET, "")]), Ok(None));
        for (name, _) in FULL.iter().skip(1) {
            let refused = read(&[(name, "")]).err().unwrap_or_default();
            assert!(refused.contains(name), "{refused}");
        }
    }

    #[test]
    fn an_image_without_a_whole_digest_is_refused() {
        for text in [
            "reg/sbx",
            "reg/sbx:latest",
            "reg/sbx@sha256:12",
            "@sha256:0000000000000000000000000000000000000000000000000000000000000001",
            "reg/sbx@sha256:000000000000000000000000000000000000000000000000000000000000000G",
        ] {
            for name in [DOCKER_IMAGE, DOCKER_PROBE_IMAGE, DOCKER_PROXY_IMAGE] {
                let refused = read(&[(name, text)]).err().unwrap_or_default();
                assert!(refused.contains(name), "{refused}");
            }
        }
    }

    #[test]
    fn an_address_needs_a_host_and_a_port() {
        for text in ["10.0.0.5", ":1", "h:0", "h:port", "::1:5", "[::1:5"] {
            assert!(read(&[(DOCKER_CONNECT, text)]).is_err(), "{text}");
        }
    }

    #[test]
    fn sandboxes_are_told_of_what_the_proxy_reaches() -> Result<(), Box<dyn std::error::Error>> {
        let settings = read(&[
            (DOCKER_FLIGHT_SQL, "[fd00::5]:32010"),
            (DOCKER_PROXY_CLOSED, "203.0.113.7/32, ,198.51.100.0/24"),
        ])?
        .ok_or("no settings")?;
        let told: Vec<_> = settings
            .services()
            .into_iter()
            .map(|s| (s.at.name, s.at.host, s.at.port, s.scheme))
            .collect();
        assert_eq!(
            told,
            [
                ("connect".into(), "10.0.0.5".into(), 15002, "sc"),
                ("flight-sql".into(), "fd00::5".into(), 32010, "grpc"),
            ]
        );
        assert_eq!(settings.proxy.closed, ["203.0.113.7/32", "198.51.100.0/24"]);
        Ok(())
    }

    #[test]
    fn an_install_is_of_several_people_unless_it_says_one() -> Result<(), String> {
        let several = read(&[(EXTRA_PORTS, "5433,80")])?.ok_or("no settings")?;
        assert_eq!(several.install, InstallKind::MultiPerson);
        assert_eq!(several.extra_ports, [5433, 80]);
        let one = read(&[(SINGLE_PERSON, "true")])?.ok_or("no settings")?;
        assert_eq!(one.install, InstallKind::SinglePerson);
        for (name, text) in [(SINGLE_PERSON, "yes"), (EXTRA_PORTS, "http")] {
            let refused = read(&[(name, text)]).err().unwrap_or_default();
            assert!(refused.contains(name), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn an_agent_is_given_the_identity_the_manager_looks_for()
    -> Result<(), Box<dyn std::error::Error>> {
        let key = || ControlKey::new(&Zeroizing::new([7; 32]));
        let sandbox = SandboxId::from_uuid(Uuid::from_u128(1));
        let other = SandboxId::from_uuid(Uuid::from_u128(2));
        let callers = Callers {
            ca: "ca".into(),
            control: "control".into(),
            data: None,
        };
        let mut settings = read(&[])?.ok_or("no settings")?;
        settings.wall_ports = vec![8443];
        let config = settings.backend(InstallId(Uuid::from_u128(3)), callers.clone(), key());
        assert_eq!(config.callers, callers);
        assert_eq!(config.wall_ports, [8443]);
        assert!(config.proxy.is_some() && config.probe_image.is_some());
        let given = (config.keys)(sandbox)?;
        let expected = key().agent_key(sandbox)?;
        assert_eq!(given.certificate, expected.certificate()?);
        assert_eq!(given.key, expected.private_key()?);
        assert_ne!(given.certificate, (config.keys)(other)?.certificate);
        Ok(())
    }
}
