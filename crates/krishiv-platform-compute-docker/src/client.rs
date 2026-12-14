// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! [`Engine`] over `bollard`, on a local socket only (no TLS to a remote engine). Each call is bounded by the
//! client's timeout, never by a member's grace.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};

use bollard::Docker;
use bollard::errors::Error as BollardError;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, HostConfig,
    HostConfigLogConfig, Mount, MountType, PortBinding, RestartPolicy, RestartPolicyNameEnum,
    SystemInfo,
};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, KillContainerOptionsBuilder, ListContainersOptionsBuilder,
    RemoveContainerOptionsBuilder,
};
use jiff::Timestamp;

use crate::engine::{
    ContainerInfo, ContainerSpec, ContainerStatus, Created, Engine, EngineError, EngineSupport,
};

/// How long one Engine API call may take, in seconds.
pub const CALL_TIMEOUT_SECS: u64 = 30;
/// The log driver of every member: `local` keeps a bounded, rotated file per container (the engine's default
/// `json-file` has no size limit, so a member's output could fill the host's Docker directory).
pub const LOG_DRIVER: &str = "local";
/// The largest log file of a member before it is rotated.
pub const LOG_MAX_SIZE: &str = "10m";
/// How many rotated log files a member keeps.
pub const LOG_MAX_FILES: &str = "3";

/// The Docker Engine API on a local socket.
#[derive(Debug, Clone)]
pub struct BollardEngine {
    docker: Docker,
}

impl BollardEngine {
    /// Connect to the engine's socket (a path, or `unix://` and a path) and agree on the API version: `bollard`
    /// asks for its own (1.57 in 0.22), which older engines refuse (Docker 29.1 takes at most 1.52), so the
    /// client steps down to the engine's (SB11: any engine that speaks the Docker Engine API).
    ///
    /// # Errors
    /// [`EngineError::Unavailable`] when the socket does not exist or the engine does not answer;
    /// [`EngineError::Refused`] for an address that is not a local socket.
    pub async fn connect(socket: &str) -> Result<Self, EngineError> {
        let path = socket.strip_prefix("unix://").unwrap_or(socket);
        if !path.starts_with('/') {
            return Err(EngineError::Refused(format!(
                "{socket}: the docker backend takes a local socket path only"
            )));
        }
        let docker =
            Docker::connect_with_unix(path, CALL_TIMEOUT_SECS, bollard::API_DEFAULT_VERSION)
                .map_err(|e| map(&e))?
                .negotiate_version()
                .await
                .map_err(|e| map(&e))?;
        Ok(Self { docker })
    }
}

/// An engine error in the backend's terms.
fn map(e: &BollardError) -> EngineError {
    match e {
        BollardError::DockerResponseServerError {
            status_code,
            message,
        } => match status_code {
            404 => EngineError::NotFound(message.clone()),
            409 => EngineError::Conflict(message.clone()),
            400..=499 => EngineError::Refused(format!("{status_code}: {message}")),
            _ => EngineError::Unavailable(format!("{status_code}: {message}")),
        },
        other => EngineError::Unavailable(other.to_string()),
    }
}

/// The engine's "not set" time is year 1; anything that does not parse is not set either.
fn time(t: Option<&str>) -> Option<Timestamp> {
    let t: Timestamp = t?.parse().ok()?;
    (t > Timestamp::UNIX_EPOCH).then_some(t)
}

/// The host address of a published binding: the wildcard is reached on loopback.
fn published(binding: &PortBinding) -> Option<SocketAddr> {
    let port: u16 = binding.host_port.as_deref()?.parse().ok()?;
    let ip: IpAddr = match binding.host_ip.as_deref() {
        None | Some("" | "0.0.0.0") => IpAddr::from([127, 0, 0, 1]),
        Some("::") => IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]),
        Some(ip) => ip.parse().ok()?,
    };
    Some(SocketAddr::new(ip, port))
}

/// The limits an engine's `/info` says it can hold.
pub(crate) fn support(i: &SystemInfo) -> EngineSupport {
    EngineSupport {
        memory: i.memory_limit == Some(true),
        cpu: i.cpu_cfs_quota == Some(true),
        pids: i.pids_limit == Some(true),
        swap: i.swap_limit == Some(true),
        rootless: i
            .security_options
            .iter()
            .flatten()
            .any(|o| o.split(',').any(|kv| kv == "name=rootless")),
    }
}

/// The backend's view of an inspect answer; an answer with no state, or one the backend does not know, says
/// nothing about the process and is [`EngineError::Unavailable`] (never read as ended). A container being removed, or
/// whose removal failed (`dead`), without a start time never ran: it reads as created, since only a member that ran
/// has ended (its kept spec goes then, and a start never makes it again).
pub(crate) fn info(r: ContainerInspectResponse) -> Result<ContainerInfo, EngineError> {
    let state = r.state.unwrap_or_default();
    let status = match state.status {
        Some(ContainerStateStatusEnum::CREATED) => ContainerStatus::Created,
        Some(ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::REMOVING)
            if time(state.started_at.as_deref()).is_none() =>
        {
            ContainerStatus::Created
        }
        Some(
            ContainerStateStatusEnum::RUNNING
            | ContainerStateStatusEnum::PAUSED
            | ContainerStateStatusEnum::RESTARTING
            | ContainerStateStatusEnum::STOPPING,
        ) => ContainerStatus::Running,
        Some(
            ContainerStateStatusEnum::EXITED
            | ContainerStateStatusEnum::DEAD
            | ContainerStateStatusEnum::STOPPED
            | ContainerStateStatusEnum::REMOVING,
        ) => ContainerStatus::Exited,
        other => {
            return Err(EngineError::Unavailable(format!(
                "container {}: the engine reports no known state ({other:?})",
                r.id.as_deref().unwrap_or("?")
            )));
        }
    };
    let mut ports = BTreeMap::new();
    if status == ContainerStatus::Running {
        for (key, bindings) in r.network_settings.and_then(|n| n.ports).unwrap_or_default() {
            let Some(port) = key.strip_suffix("/tcp").and_then(|p| p.parse::<u16>().ok()) else {
                continue;
            };
            // One address per port: the first IPv4 binding, else the first.
            let bindings = bindings.unwrap_or_default();
            let addr = bindings
                .iter()
                .filter_map(published)
                .find(SocketAddr::is_ipv4)
                .or_else(|| bindings.iter().find_map(published));
            if let Some(addr) = addr {
                ports.insert(port, addr);
            }
        }
    }
    let ended = status == ContainerStatus::Exited;
    Ok(ContainerInfo {
        id: r.id.unwrap_or_default(),
        labels: r
            .config
            .and_then(|c| c.labels)
            .unwrap_or_default()
            .into_iter()
            .collect(),
        pid: state
            .pid
            .filter(|p| *p > 0 && status == ContainerStatus::Running),
        exit_code: state.exit_code.filter(|_| ended),
        finished_at: time(state.finished_at.as_deref()).filter(|_| ended),
        status,
        ports,
    })
}

/// The create body of a spec.
pub(crate) fn body(spec: &ContainerSpec) -> ContainerCreateBody {
    let keys: Vec<String> = spec
        .ports
        .iter()
        .map(|p| format!("{}/tcp", p.port))
        .collect();
    let bindings: HashMap<String, Option<Vec<PortBinding>>> = spec
        .ports
        .iter()
        .map(|p| {
            (
                format!("{}/tcp", p.port),
                Some(vec![PortBinding {
                    host_ip: Some(p.host_ip.clone()),
                    host_port: Some(String::new()),
                }]),
            )
        })
        .collect();
    ContainerCreateBody {
        hostname: Some(spec.hostname.clone()),
        user: spec.user.clone(),
        image: Some(spec.image.clone()),
        cmd: Some(spec.cmd.clone()),
        env: Some(Vec::new()),
        labels: Some(spec.labels.clone().into_iter().collect()),
        exposed_ports: Some(keys),
        stop_signal: Some("SIGTERM".to_owned()),
        host_config: Some(HostConfig {
            memory: Some(spec.memory_bytes),
            memory_swap: Some(spec.memory_bytes),
            nano_cpus: Some(spec.nano_cpus),
            pids_limit: spec.pids_limit,
            port_bindings: Some(bindings),
            // The compute manager restarts, never the engine.
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::NO),
                maximum_retry_count: None,
            }),
            // `Mounts`, not the `Binds` strings: no `:` in a path is misread, and a missing source fails the
            // create instead of being made as an empty directory.
            mounts: Some(
                spec.binds
                    .iter()
                    .map(|b| Mount {
                        typ: Some(MountType::BIND),
                        source: Some(b.source.clone()),
                        target: Some(b.target.clone()),
                        read_only: Some(b.read_only),
                        ..Mount::default()
                    })
                    .collect(),
            ),
            log_config: Some(HostConfigLogConfig {
                typ: Some(LOG_DRIVER.to_owned()),
                config: Some(HashMap::from([
                    ("max-size".to_owned(), LOG_MAX_SIZE.to_owned()),
                    ("max-file".to_owned(), LOG_MAX_FILES.to_owned()),
                ])),
            }),
            // A reaper as process 1 that passes signals on, so the engine's own handlers see them.
            init: Some(true),
            cap_drop: Some(vec!["ALL".to_owned()]),
            security_opt: Some(vec!["no-new-privileges".to_owned()]),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    }
}

impl Engine for BollardEngine {
    async fn support(&self) -> Result<EngineSupport, EngineError> {
        self.docker
            .info()
            .await
            .map(|i| support(&i))
            .map_err(|e| map(&e))
    }

    async fn image_present(&self, image: &str) -> Result<bool, EngineError> {
        match self
            .docker
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) => match map(&e) {
                EngineError::NotFound(_) => Ok(false),
                other => Err(other),
            },
        }
    }

    async fn create(&self, spec: &ContainerSpec) -> Result<Created, EngineError> {
        let options = CreateContainerOptionsBuilder::new()
            .name(&spec.name)
            .build();
        self.docker
            .create_container(Some(options), body(spec))
            .await
            .map(|r| Created {
                id: r.id,
                warnings: r.warnings,
            })
            .map_err(|e| map(&e))
    }

    async fn inspect(&self, container: &str) -> Result<Option<ContainerInfo>, EngineError> {
        match self.docker.inspect_container(container, None).await {
            Ok(r) => info(r).map(Some),
            Err(e) => match map(&e) {
                EngineError::NotFound(_) => Ok(None),
                other => Err(other),
            },
        }
    }

    async fn start(&self, container: &str) -> Result<(), EngineError> {
        match self.docker.start_container(container, None).await {
            // 304 (already started) is not an error to bollard's caller either way.
            Ok(_) => Ok(()),
            Err(BollardError::DockerResponseServerError {
                status_code: 304, ..
            }) => Ok(()),
            Err(e) => Err(map(&e)),
        }
    }

    async fn kill(&self, container: &str, signal: &str) -> Result<(), EngineError> {
        let options = KillContainerOptionsBuilder::new().signal(signal).build();
        self.docker
            .kill_container(container, Some(options))
            .await
            .map_err(|e| map(&e))
    }

    async fn remove(&self, container: &str) -> Result<(), EngineError> {
        let options = RemoveContainerOptionsBuilder::new()
            .force(true)
            .v(true)
            .build();
        match self.docker.remove_container(container, Some(options)).await {
            Ok(()) => Ok(()),
            Err(e) => match map(&e) {
                EngineError::NotFound(_) => Ok(()),
                other => Err(other),
            },
        }
    }

    async fn list(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<(String, BTreeMap<String, String>)>, EngineError> {
        let filters = HashMap::from([("label", vec![format!("{key}={value}")])]);
        let options = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        let found = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|e| map(&e))?;
        Ok(found
            .into_iter()
            .filter_map(|c| Some((c.id?, c.labels.unwrap_or_default().into_iter().collect())))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use bollard::models::{ContainerConfig, ContainerState, NetworkSettings};

    use super::*;
    use crate::engine::{Bind, Publish};

    fn server(status: u16) -> BollardError {
        BollardError::DockerResponseServerError {
            status_code: status,
            message: "m".into(),
        }
    }

    #[test]
    fn engine_answers_map_to_retry_or_not() {
        assert_eq!(map(&server(404)), EngineError::NotFound("m".into()));
        assert_eq!(map(&server(409)), EngineError::Conflict("m".into()));
        assert_eq!(map(&server(400)), EngineError::Refused("400: m".into()));
        assert_eq!(map(&server(500)), EngineError::Unavailable("500: m".into()));
        assert!(matches!(
            map(&BollardError::SocketNotFoundError("/x".into())),
            EngineError::Unavailable(_)
        ));
    }

    #[tokio::test]
    async fn only_a_local_socket_is_accepted() {
        assert!(matches!(
            BollardEngine::connect("tcp://10.0.0.1:2375").await,
            Err(EngineError::Refused(_))
        ));
        assert!(matches!(
            BollardEngine::connect("unix:///nonexistent/docker.sock").await,
            Err(EngineError::Unavailable(_))
        ));
    }

    #[test]
    fn times_before_the_epoch_are_unset() {
        assert_eq!(time(Some("0001-01-01T00:00:00Z")), None);
        assert_eq!(time(Some("not a time")), None);
        assert_eq!(time(None), None);
        assert_eq!(
            time(Some("2026-12-01T04:00:00.123456789Z")).map(|t| t.as_second()),
            Some(1_796_097_600)
        );
    }

    fn inspected(status: ContainerStateStatusEnum) -> ContainerInspectResponse {
        let ports = HashMap::from([
            (
                "15002/tcp".to_owned(),
                Some(vec![
                    PortBinding {
                        host_ip: Some("::".into()),
                        host_port: Some("40001".into()),
                    },
                    PortBinding {
                        host_ip: Some("0.0.0.0".into()),
                        host_port: Some("40001".into()),
                    },
                ]),
            ),
            (
                "4040/tcp".to_owned(),
                Some(vec![PortBinding {
                    host_ip: Some("::".into()),
                    host_port: Some("40002".into()),
                }]),
            ),
            ("53/udp".to_owned(), None),
            ("1/tcp".to_owned(), None),
        ]);
        ContainerInspectResponse {
            id: Some("abc".into()),
            state: Some(ContainerState {
                status: Some(status),
                pid: Some(77),
                exit_code: Some(143),
                started_at: Some("2026-12-01T03:00:00Z".into()),
                finished_at: Some("2026-12-01T04:00:00Z".into()),
                ..ContainerState::default()
            }),
            config: Some(ContainerConfig {
                labels: Some(HashMap::from([("k".to_owned(), "v".to_owned())])),
                ..ContainerConfig::default()
            }),
            network_settings: Some(NetworkSettings {
                ports: Some(ports),
                ..NetworkSettings::default()
            }),
            ..ContainerInspectResponse::default()
        }
    }

    #[test]
    fn a_running_container_has_ports_and_a_pid_and_no_end() -> Result<(), EngineError> {
        let i = info(inspected(ContainerStateStatusEnum::RUNNING))?;
        assert_eq!(i.status, ContainerStatus::Running);
        assert_eq!(i.id, "abc");
        assert_eq!(i.labels.get("k").map(String::as_str), Some("v"));
        assert_eq!(i.pid, Some(77));
        assert_eq!((i.exit_code, i.finished_at), (None, None));
        assert_eq!(
            i.ports.get(&15002).map(ToString::to_string).as_deref(),
            Some("127.0.0.1:40001")
        );
        assert_eq!(
            i.ports.get(&4040).map(ToString::to_string).as_deref(),
            Some("[::1]:40002")
        );
        assert_eq!(i.ports.len(), 2);
        for s in [
            ContainerStateStatusEnum::PAUSED,
            ContainerStateStatusEnum::RESTARTING,
            ContainerStateStatusEnum::STOPPING,
        ] {
            assert_eq!(info(inspected(s))?.status, ContainerStatus::Running);
        }
        Ok(())
    }

    #[test]
    fn an_ended_container_has_its_code_and_end_and_no_ports() -> Result<(), EngineError> {
        for s in [
            ContainerStateStatusEnum::EXITED,
            ContainerStateStatusEnum::DEAD,
            ContainerStateStatusEnum::STOPPED,
            ContainerStateStatusEnum::REMOVING,
        ] {
            let i = info(inspected(s))?;
            assert_eq!(i.status, ContainerStatus::Exited);
            assert_eq!(i.exit_code, Some(143));
            assert!(i.finished_at.is_some());
            assert!(i.ports.is_empty() && i.pid.is_none());
        }
        let created = info(inspected(ContainerStateStatusEnum::CREATED))?;
        assert_eq!(created.status, ContainerStatus::Created);
        assert_eq!((created.exit_code, created.finished_at), (None, None));
        Ok(())
    }

    // The forced removal of a container whose start failed on a taken port, seen by an observer meanwhile.
    #[test]
    fn a_container_removed_before_it_ever_ran_is_created_not_ended() -> Result<(), EngineError> {
        for s in [
            ContainerStateStatusEnum::DEAD,
            ContainerStateStatusEnum::REMOVING,
        ] {
            for never in [Some("0001-01-01T00:00:00Z".to_owned()), None] {
                let mut r = inspected(s);
                if let Some(state) = r.state.as_mut() {
                    state.started_at = never;
                }
                let i = info(r)?;
                assert_eq!(i.status, ContainerStatus::Created);
                assert_eq!((i.exit_code, i.finished_at, i.pid), (None, None, None));
            }
        }
        Ok(())
    }

    #[test]
    fn an_answer_with_no_known_state_is_unavailable_not_ended() {
        for r in [
            inspected(ContainerStateStatusEnum::EMPTY),
            ContainerInspectResponse::default(),
        ] {
            assert!(matches!(info(r), Err(EngineError::Unavailable(_))));
        }
    }

    #[test]
    fn info_names_the_controllers_the_engine_has() {
        let full = SystemInfo {
            memory_limit: Some(true),
            cpu_cfs_quota: Some(true),
            pids_limit: Some(true),
            swap_limit: Some(true),
            security_options: Some(vec![
                "name=seccomp,profile=builtin".into(),
                "name=rootless".into(),
            ]),
            ..SystemInfo::default()
        };
        assert_eq!(
            support(&full),
            EngineSupport {
                memory: true,
                cpu: true,
                pids: true,
                swap: true,
                rootless: true
            }
        );
        assert_eq!(
            support(&SystemInfo::default()),
            EngineSupport {
                memory: false,
                cpu: false,
                pids: false,
                swap: false,
                rootless: false
            }
        );
    }

    #[test]
    fn the_body_holds_the_limits_ports_mounts_and_no_restart() {
        let spec = ContainerSpec {
            name: "krishiv-m".into(),
            hostname: "m".into(),
            image: "img@sha256:00".into(),
            cmd: vec!["server".into()],
            labels: BTreeMap::from([("krishiv.ai/member".to_owned(), "m".to_owned())]),
            user: Some("1000:1000".into()),
            memory_bytes: 1 << 30,
            nano_cpus: 500_000_000,
            pids_limit: Some(4096),
            ports: vec![
                Publish {
                    port: 15002,
                    host_ip: "0.0.0.0".into(),
                },
                Publish {
                    port: 4040,
                    host_ip: "127.0.0.1".into(),
                },
            ],
            binds: vec![Bind {
                source: "/data/m/identity".into(),
                target: "/var/run/krishiv/identity".into(),
                read_only: true,
            }],
        };
        let b = body(&spec);
        let h = b.host_config.clone().unwrap_or_default();
        assert_eq!(h.memory, Some(1 << 30));
        assert_eq!(h.memory_swap, Some(1 << 30));
        assert_eq!(h.nano_cpus, Some(500_000_000));
        assert_eq!(
            h.restart_policy.and_then(|p| p.name),
            Some(RestartPolicyNameEnum::NO)
        );
        assert_eq!(h.pids_limit, Some(4096));
        assert_eq!(h.binds, None);
        assert_eq!(
            h.mounts,
            Some(vec![Mount {
                typ: Some(MountType::BIND),
                source: Some("/data/m/identity".into()),
                target: Some("/var/run/krishiv/identity".into()),
                read_only: Some(true),
                ..Mount::default()
            }])
        );
        let log = h.log_config.clone().unwrap_or_default();
        assert_eq!(log.typ.as_deref(), Some(LOG_DRIVER));
        let log = log.config.unwrap_or_default();
        assert_eq!(log.get("max-size").map(String::as_str), Some(LOG_MAX_SIZE));
        assert_eq!(log.get("max-file").map(String::as_str), Some(LOG_MAX_FILES));
        let bindings = h.port_bindings.unwrap_or_default();
        assert_eq!(bindings.len(), 2);
        assert_eq!(
            bindings.get("15002/tcp").cloned().flatten(),
            Some(vec![PortBinding {
                host_ip: Some("0.0.0.0".into()),
                host_port: Some(String::new()),
            }])
        );
        assert_eq!(
            bindings.get("4040/tcp").cloned().flatten(),
            Some(vec![PortBinding {
                host_ip: Some("127.0.0.1".into()),
                host_port: Some(String::new()),
            }])
        );
        assert_eq!(h.cap_drop, Some(vec!["ALL".to_owned()]));
        assert_eq!(b.env, Some(Vec::new()));
        assert_eq!(b.user.as_deref(), Some("1000:1000"));
        assert_eq!(b.stop_signal.as_deref(), Some("SIGTERM"));
        assert_eq!(
            b.exposed_ports,
            Some(vec!["15002/tcp".to_owned(), "4040/tcp".to_owned()])
        );
        let rw = body(&ContainerSpec {
            binds: vec![Bind {
                source: "/a".into(),
                target: "/b".into(),
                read_only: false,
            }],
            ..spec
        });
        assert_eq!(
            rw.host_config
                .and_then(|h| h.mounts)
                .and_then(|m| m.first().and_then(|m| m.read_only)),
            Some(false)
        );
    }
}
