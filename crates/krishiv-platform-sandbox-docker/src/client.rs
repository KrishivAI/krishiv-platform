// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The real engine: the Docker Engine API over the local socket. What every container of this backend has in common
//! is set here, so no caller can leave it out.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::ops::ControlFlow;
use std::path::Path;
use std::pin::pin;

use bollard::Docker;
use bollard::errors::Error as BollardError;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum,
    ContainerSummaryStateEnum, EndpointIpamConfig, EndpointSettings, HealthConfig, HostConfig,
    HostConfigCgroupnsModeEnum, HostConfigLogConfig, Ipam, IpamConfig, Mount, MountType,
    MountVolumeOptions, MountVolumeOptionsDriverConfig, NetworkConnectRequest,
    NetworkCreateRequest, NetworkDisconnectRequest, RestartPolicy, RestartPolicyNameEnum,
};
use bollard::query_parameters::{
    ContainerArchiveInfoOptionsBuilder, CreateContainerOptionsBuilder,
    DownloadFromContainerOptionsBuilder, InspectContainerOptions, InspectImageOptions,
    InspectNetworkOptions, KillContainerOptionsBuilder, ListContainersOptionsBuilder,
    ListNetworksOptionsBuilder, LogsOptionsBuilder, RemoveContainerOptionsBuilder,
    StartContainerOptions, UploadToContainerOptionsBuilder,
};
use jiff::Timestamp;
use tokio_stream::{Stream, StreamExt as _};

use crate::engine::{
    ContainerInfo, ContainerMount, ContainerSpec, ContainerStatus, Engine, EngineError, EngineInfo,
    MountKind, NetworkInfo, NetworkSpec, PathKind, Purpose,
};
use crate::proxy::USER as PROXY_USER;

/// How often a range is picked when others take it first.
const RANGE_TRIES: u32 = 5;

/// How long one call may take.
const CALL_TIMEOUT_SECS: u64 = 30;

/// The most processes and threads in one sandbox.
const PROCESSES: i64 = 4096;

/// What the engine keeps of a container's output: the size of a file and how many of them.
const LOG_SIZE: &str = "16m";
const LOG_FILES: &str = "2";

/// What the agent needs of root: to become the sandbox's user, and to end that user's processes.
const CAPABILITIES: [&str; 3] = ["SETUID", "SETGID", "KILL"];

/// The bit for a link in the file mode of the archive calls.
const LINK: u32 = 1 << 27;

/// A Docker Engine on this machine.
#[derive(Clone, Debug)]
pub struct BollardEngine {
    docker: Docker,
}

impl BollardEngine {
    /// Opens the engine behind a socket.
    ///
    /// # Errors
    /// [`EngineError::Refused`] when `socket` is no absolute path, [`EngineError::Unavailable`] when no engine answers.
    pub async fn open(socket: &Path) -> Result<Self, EngineError> {
        let path = socket
            .to_str()
            .filter(|path| path.starts_with('/'))
            .ok_or_else(|| {
                EngineError::Refused(format!(
                    "{}: the docker backend takes the absolute path of a local socket only",
                    socket.display()
                ))
            })?;
        let docker =
            Docker::connect_with_unix(path, CALL_TIMEOUT_SECS, bollard::API_DEFAULT_VERSION)
                .map_err(|e| map(&e))?
                .negotiate_version()
                .await
                .map_err(|e| map(&e))?;
        Ok(Self { docker })
    }
}

impl BollardEngine {
    /// Makes a network and returns its number.
    async fn make_network(
        &self,
        spec: &NetworkSpec,
        range: Option<IpamConfig>,
    ) -> Result<String, EngineError> {
        let request = NetworkCreateRequest {
            name: spec.name.clone(),
            driver: Some("bridge".to_owned()),
            internal: Some(spec.internal),
            attachable: Some(false),
            enable_ipv4: Some(true),
            enable_ipv6: Some(false),
            labels: Some(unordered(&spec.labels)),
            ipam: range.map(|range| Ipam {
                config: Some(vec![range]),
                ..Default::default()
            }),
            ..Default::default()
        };
        match self.docker.create_network(request).await {
            Ok(made) => Ok(made.id),
            Err(BollardError::DockerResponseServerError { message, .. })
                if message.contains("address pool") =>
            {
                Err(EngineError::PoolsUsedUp(message))
            }
            Err(e) => Err(map(&e)),
        }
    }

    async fn range(&self, network: &str) -> Result<IpamConfig, EngineError> {
        let found = self
            .docker
            .inspect_network(network, None::<InspectNetworkOptions>)
            .await
            .map_err(|e| map(&e))?;
        same_range(found.ipam).ok_or_else(|| {
            EngineError::Unavailable("the engine does not tell a network's range".to_owned())
        })
    }
}

impl Engine for BollardEngine {
    async fn info(&self) -> Result<EngineInfo, EngineError> {
        let info = self.docker.info().await.map_err(|e| map(&e))?;
        Ok(EngineInfo {
            runtimes: info.runtimes.unwrap_or_default().into_keys().collect(),
            kernel: info.kernel_version.unwrap_or_default(),
            rootless: info
                .security_options
                .unwrap_or_default()
                .iter()
                .any(|option| option.split(',').any(|part| part == "name=rootless")),
            pools: info
                .default_address_pools
                .unwrap_or_default()
                .into_iter()
                .filter_map(|pool| pool.base)
                .collect(),
        })
    }

    async fn image(&self, reference: &str, digest: &str) -> Result<Option<String>, EngineError> {
        let pinned = format!("{reference}@{digest}");
        match self
            .docker
            .inspect_image(&pinned, None::<InspectImageOptions>)
            .await
        {
            Ok(_) => return Ok(Some(pinned)),
            Err(e) => match map(&e) {
                EngineError::NotFound(_) => {}
                other => return Err(other),
            },
        }
        // An image that was built or loaded here has no registry digest. Its id is a digest of its content too.
        match self
            .docker
            .inspect_image(digest, None::<InspectImageOptions>)
            .await
        {
            Ok(image) if image.id.as_deref() == Some(digest) => Ok(Some(digest.to_owned())),
            Ok(_) => Ok(None),
            Err(e) => none_when_missing(&e),
        }
    }

    async fn create_network(&self, spec: &NetworkSpec) -> Result<(), EngineError> {
        if !spec.fixed_addresses {
            return self.make_network(spec, None).await.map(|_| ());
        }
        // Engines before 29.1 take a fixed address only in a network whose range was asked for. The engine knows which
        // ranges are free, so it picks one for a first network, and the second asks for that one.
        let mut tries = RANGE_TRIES;
        loop {
            let first = self.make_network(spec, None).await?;
            let range = self.range(&first).await;
            // By its number: the name is about to be another network's.
            self.remove_network(&first).await?;
            tries -= 1;
            match self.make_network(spec, Some(range?)).await {
                // Another network took the range in between.
                Err(EngineError::Refused(reason) | EngineError::Unavailable(reason))
                    if tries > 0 && reason.contains("overlaps") => {}
                made => return made.map(|_| ()),
            }
        }
    }

    async fn network(&self, name: &str) -> Result<Option<NetworkInfo>, EngineError> {
        match self
            .docker
            .inspect_network(name, None::<InspectNetworkOptions>)
            .await
        {
            Ok(found) => Ok(Some(NetworkInfo {
                name: found.name.unwrap_or_default(),
                gateway: gateway(found.ipam),
                labels: ordered(found.labels),
                created_at: time(found.created.as_deref()),
            })),
            Err(e) => none_when_missing(&e),
        }
    }

    async fn networks(&self, key: &str, value: &str) -> Result<Vec<NetworkInfo>, EngineError> {
        let options = ListNetworksOptionsBuilder::new()
            .filters(&label_filter(key, value))
            .build();
        let found = self
            .docker
            .list_networks(Some(options))
            .await
            .map_err(|e| map(&e))?;
        Ok(found
            .into_iter()
            .map(|network| NetworkInfo {
                name: network.name.unwrap_or_default(),
                gateway: gateway(network.ipam),
                labels: ordered(network.labels),
                created_at: time(network.created.as_deref()),
            })
            .collect())
    }

    async fn connect(
        &self,
        network: &str,
        container: &str,
        address: IpAddr,
    ) -> Result<(), EngineError> {
        // For a container that does not run, the engine notes a network that does not exist without a word, and the
        // container then cannot start.
        self.docker
            .inspect_network(network, None::<InspectNetworkOptions>)
            .await
            .map_err(|e| map(&e))?;
        let request = NetworkConnectRequest {
            container: container.to_owned(),
            endpoint_config: Some(EndpointSettings {
                ipam_config: Some(EndpointIpamConfig {
                    ipv4_address: Some(address.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };
        self.docker
            .connect_network(network, request)
            .await
            .map_err(|e| map(&e))
    }

    async fn disconnect(&self, network: &str, container: &str) -> Result<(), EngineError> {
        // To leave a network that is missing or that the container is not in is an error of the engine's own (500), not
        // a "not found". What counts is the name of the network: it is there before the container has an address.
        let found = self
            .docker
            .inspect_container(container, None::<InspectContainerOptions>)
            .await;
        let member = match found {
            Ok(found) => found
                .network_settings
                .and_then(|settings| settings.networks)
                .is_some_and(|networks| networks.contains_key(network)),
            Err(e) => return none_when_missing::<()>(&e).map(|_| ()),
        };
        if !member {
            return Ok(());
        }
        let request = NetworkDisconnectRequest {
            container: container.to_owned(),
            force: Some(true),
        };
        done_when_missing(self.docker.disconnect_network(network, request).await)
    }

    async fn remove_network(&self, name: &str) -> Result<(), EngineError> {
        done_when_missing(self.docker.remove_network(name).await)
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<(), EngineError> {
        let options = CreateContainerOptionsBuilder::new()
            .name(&spec.name)
            .build();
        let body = container_body(spec)?;
        match self.docker.create_container(Some(options), body).await {
            Ok(_) => Ok(()),
            Err(e) => Err(map(&e)),
        }
    }

    async fn start(&self, name: &str) -> Result<(), EngineError> {
        self.docker
            .start_container(name, None::<StartContainerOptions>)
            .await
            .map_err(|e| map(&e))
            .map(|_| ())
    }

    async fn container(&self, name: &str) -> Result<Option<ContainerInfo>, EngineError> {
        match self
            .docker
            .inspect_container(name, None::<InspectContainerOptions>)
            .await
        {
            Ok(found) => inspected(found).map(Some),
            Err(e) => none_when_missing(&e),
        }
    }

    async fn containers(&self, key: &str, value: &str) -> Result<Vec<ContainerInfo>, EngineError> {
        let options = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&label_filter(key, value))
            .build();
        let found = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|e| map(&e))?;
        Ok(found
            .into_iter()
            .map(|container| ContainerInfo {
                name: container
                    .names
                    .unwrap_or_default()
                    .first()
                    .map(|name| name.trim_start_matches('/').to_owned())
                    .unwrap_or_default(),
                labels: ordered(container.labels),
                created_at: container
                    .created
                    .and_then(|seconds| Timestamp::from_second(seconds).ok()),
                status: match container.state {
                    Some(ContainerSummaryStateEnum::CREATED) => ContainerStatus::Created,
                    Some(
                        ContainerSummaryStateEnum::RUNNING
                        | ContainerSummaryStateEnum::PAUSED
                        | ContainerSummaryStateEnum::RESTARTING,
                    ) => ContainerStatus::Running,
                    _ => ContainerStatus::Exited,
                },
                exit_code: None,
                oom_killed: false,
                finished_at: None,
                addresses: BTreeMap::new(),
            })
            .collect())
    }

    async fn kill_container(&self, name: &str) -> Result<(), EngineError> {
        let options = KillContainerOptionsBuilder::new().signal("SIGKILL").build();
        match done_when_missing(self.docker.kill_container(name, Some(options)).await) {
            // It does not run.
            Err(EngineError::Conflict(_)) => Ok(()),
            done => done,
        }
    }

    async fn remove_container(&self, name: &str) -> Result<(), EngineError> {
        let options = RemoveContainerOptionsBuilder::new()
            .force(true)
            .v(true)
            .build();
        done_when_missing(self.docker.remove_container(name, Some(options)).await)
    }

    async fn path(&self, name: &str, path: &str) -> Result<PathKind, EngineError> {
        let options = ContainerArchiveInfoOptionsBuilder::new().path(path).build();
        match self
            .docker
            .get_container_archive_info(name, Some(options))
            .await
        {
            Ok(stat) if stat.file_mode & LINK != 0 || !stat.link_target.is_empty() => {
                Ok(PathKind::Link)
            }
            Ok(_) => Ok(PathKind::Other),
            Err(e) => match map(&e) {
                EngineError::NotFound(_) => Ok(PathKind::Missing),
                other => Err(other),
            },
        }
    }

    async fn upload(&self, name: &str, path: &str, archive: Vec<u8>) -> Result<(), EngineError> {
        let options = UploadToContainerOptionsBuilder::new().path(path).build();
        self.docker
            .upload_to_container(name, Some(options), bollard::body_full(archive.into()))
            .await
            .map_err(|e| map(&e))
    }

    async fn download(
        &self,
        name: &str,
        path: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let options = DownloadFromContainerOptionsBuilder::new()
            .path(path)
            .build();
        read_up_to(
            self.docker.download_from_container(name, Some(options)),
            limit,
        )
        .await
    }

    async fn output(&self, name: &str, limit: usize) -> Result<String, EngineError> {
        let options = LogsOptionsBuilder::new()
            .stdout(true)
            .stderr(true)
            .tail("20")
            .build();
        let mut lines = self.docker.logs(name, Some(options));
        let mut output = Vec::new();
        while let Some(line) = lines.next().await {
            output.extend_from_slice(&line.map_err(|e| map(&e))?.into_bytes());
            let over = output.len().saturating_sub(limit);
            output.drain(..over);
        }
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    async fn log(
        &self,
        name: &str,
        since: i32,
        take: &mut (dyn FnMut(&[u8]) -> ControlFlow<()> + Send),
    ) -> Result<(), EngineError> {
        let options = LogsOptionsBuilder::new()
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .since(since)
            .build();
        let mut entries = self.docker.logs(name, Some(options));
        while let Some(entry) = entries.next().await {
            if take(&entry.map_err(|e| map(&e))?.into_bytes()).is_break() {
                break;
            }
        }
        Ok(())
    }
}

fn container_body(spec: &ContainerSpec) -> Result<ContainerCreateBody, EngineError> {
    let mut argv = spec.argv.iter().cloned();
    let program = argv
        .next()
        .ok_or_else(|| EngineError::Refused("a container without a program".to_owned()))?;
    let memory = whole(spec.memory_bytes)?;
    let (hostname, user, capabilities, restart) = match spec.purpose {
        Purpose::Sandbox => (
            "sandbox",
            "0:0".to_owned(),
            CAPABILITIES.map(str::to_owned).to_vec(),
            RestartPolicyNameEnum::NO,
        ),
        Purpose::Proxy => (
            "proxy",
            format!("{PROXY_USER}:{PROXY_USER}"),
            Vec::new(),
            RestartPolicyNameEnum::UNLESS_STOPPED,
        ),
    };
    Ok(ContainerCreateBody {
        hostname: Some(hostname.to_owned()),
        user: Some(user),
        image: Some(spec.image.clone()),
        entrypoint: Some(vec![program]),
        cmd: Some(argv.collect()),
        working_dir: Some("/".to_owned()),
        labels: Some(unordered(&spec.labels)),
        // A health check of the image would run as root, outside of the agent.
        healthcheck: Some(HealthConfig {
            test: Some(vec!["NONE".to_owned()]),
            ..Default::default()
        }),
        host_config: Some(HostConfig {
            memory: Some(memory),
            // The same value: no swap.
            memory_swap: Some(memory),
            nano_cpus: Some(i64::from(spec.cpu_millis) * 1_000_000),
            pids_limit: Some(PROCESSES),
            network_mode: Some(spec.network.clone().unwrap_or_else(|| "none".to_owned())),
            extra_hosts: Some(
                spec.host_names
                    .iter()
                    .map(|host| match host.address {
                        Some(address) => format!("{}:{address}", host.name),
                        None => format!("{}:host-gateway", host.name),
                    })
                    .collect(),
            ),
            restart_policy: Some(RestartPolicy {
                name: Some(restart),
                ..Default::default()
            }),
            log_config: Some(HostConfigLogConfig {
                typ: Some("local".to_owned()),
                config: Some(HashMap::from([
                    ("max-size".to_owned(), LOG_SIZE.to_owned()),
                    ("max-file".to_owned(), LOG_FILES.to_owned()),
                ])),
            }),
            runtime: spec.runtime.clone(),
            readonly_rootfs: Some(true),
            cap_drop: Some(vec!["ALL".to_owned()]),
            cap_add: Some(capabilities),
            security_opt: Some(vec!["no-new-privileges:true".to_owned()]),
            cgroupns_mode: Some(HostConfigCgroupnsModeEnum::PRIVATE),
            ipc_mode: Some("private".to_owned()),
            // The agent is the first process and collects the ended ones itself.
            init: Some(false),
            tmpfs: Some(HashMap::from([(
                "/tmp".to_owned(),
                format!("rw,nosuid,nodev,mode=1777,size={}", spec.tmp_bytes),
            )])),
            mounts: Some(spec.mounts.iter().map(mount).collect::<Result<_, _>>()?),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn mount(mount: &ContainerMount) -> Result<Mount, EngineError> {
    let (typ, source, volume_options) = match &mount.kind {
        MountKind::Bind(path) => (MountType::BIND, Some(text(path)?), None),
        MountKind::Volume(name) => (MountType::VOLUME, Some(name.clone()), None),
        MountKind::Anonymous { size } => (
            MountType::VOLUME,
            None,
            Some(MountVolumeOptions {
                no_copy: Some(true),
                driver_config: size.map(|bytes| MountVolumeOptionsDriverConfig {
                    name: Some("local".to_owned()),
                    options: Some(HashMap::from([("size".to_owned(), bytes.to_string())])),
                }),
                ..Default::default()
            }),
        ),
    };
    Ok(Mount {
        target: Some(text(&mount.target)?),
        source,
        typ: Some(typ),
        read_only: Some(mount.read_only),
        volume_options,
        ..Default::default()
    })
}

fn text(path: &Path) -> Result<String, EngineError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| EngineError::Refused(format!("{}: not valid text", path.display())))
}

fn whole(bytes: u64) -> Result<i64, EngineError> {
    i64::try_from(bytes).map_err(|_| EngineError::Refused(format!("{bytes} bytes: too much")))
}

fn inspected(found: ContainerInspectResponse) -> Result<ContainerInfo, EngineError> {
    let state = found
        .state
        .ok_or_else(|| EngineError::Unavailable("a container without a state".to_owned()))?;
    let started = time(state.started_at.as_deref()).is_some();
    let status = match state.status {
        Some(ContainerStateStatusEnum::CREATED) => ContainerStatus::Created,
        Some(ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::REMOVING) if !started => {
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
        Some(ContainerStateStatusEnum::EMPTY) | None => {
            return Err(EngineError::Unavailable(
                "a container in no known state".to_owned(),
            ));
        }
    };
    let ended = status == ContainerStatus::Exited;
    Ok(ContainerInfo {
        name: found
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned(),
        labels: ordered(found.config.and_then(|config| config.labels)),
        created_at: time(found.created.as_deref()),
        status,
        exit_code: state.exit_code.filter(|_| ended),
        oom_killed: state.oom_killed.unwrap_or_default(),
        finished_at: time(state.finished_at.as_deref()).filter(|_| ended),
        addresses: found
            .network_settings
            .and_then(|settings| settings.networks)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(network, endpoint)| {
                Some((network, address(endpoint.ip_address.as_deref())?))
            })
            .collect(),
    })
}

/// The range to ask for, out of the one that the engine picked. Some engines leave the gateway out when nobody asked for
/// it; it is the first address then.
fn same_range(ipam: Option<Ipam>) -> Option<IpamConfig> {
    ipam?.config?.into_iter().find_map(|config| {
        let subnet = config.subnet?;
        let IpAddr::V4(start) = address(Some(&subnet))? else {
            return None;
        };
        let gateway = match address(config.gateway.as_deref()) {
            Some(gateway) => gateway,
            None => IpAddr::V4(Ipv4Addr::from(u32::from(start).checked_add(1)?)),
        };
        Some(IpamConfig {
            subnet: Some(subnet),
            gateway: Some(gateway.to_string()),
            ..Default::default()
        })
    })
}

fn gateway(ipam: Option<Ipam>) -> Option<IpAddr> {
    ipam?
        .config?
        .into_iter()
        .find_map(|config| address(config.gateway.as_deref()))
}

/// An address, also one that is written with the size of its network.
fn address(text: Option<&str>) -> Option<IpAddr> {
    text?.split('/').next()?.parse().ok()
}

fn time(text: Option<&str>) -> Option<Timestamp> {
    let time: Timestamp = text?.parse().ok()?;
    // The engine writes the year 1 for "never".
    (time > Timestamp::UNIX_EPOCH).then_some(time)
}

fn label_filter(key: &str, value: &str) -> HashMap<String, Vec<String>> {
    HashMap::from([("label".to_owned(), vec![format!("{key}={value}")])])
}

fn unordered(labels: &BTreeMap<String, String>) -> HashMap<String, String> {
    labels.clone().into_iter().collect()
}

fn ordered(labels: Option<HashMap<String, String>>) -> BTreeMap<String, String> {
    labels.unwrap_or_default().into_iter().collect()
}

/// The whole of an answer, or an error as soon as it is larger than `limit` bytes.
async fn read_up_to(
    parts: impl Stream<Item = Result<impl AsRef<[u8]>, BollardError>>,
    limit: usize,
) -> Result<Option<Vec<u8>>, EngineError> {
    let mut parts = pin!(parts);
    let mut whole = Vec::new();
    while let Some(part) = parts.next().await {
        match part {
            Ok(part) if part.as_ref().len() <= limit.saturating_sub(whole.len()) => {
                whole.extend_from_slice(part.as_ref());
            }
            Ok(_) => return Err(EngineError::TooLarge(limit)),
            Err(e) => return none_when_missing(&e),
        }
    }
    Ok(Some(whole))
}

fn none_when_missing<T>(e: &BollardError) -> Result<Option<T>, EngineError> {
    match map(e) {
        EngineError::NotFound(_) => Ok(None),
        other => Err(other),
    }
}

fn done_when_missing(result: Result<(), BollardError>) -> Result<(), EngineError> {
    match result {
        Ok(()) => Ok(()),
        Err(e) => none_when_missing::<()>(&e).map(|_| ()),
    }
}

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

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use std::cell::Cell;

    use super::*;

    #[tokio::test]
    async fn an_archive_that_never_ends_is_read_up_to_the_limit() {
        let taken = Cell::new(0_usize);
        let endless = std::iter::repeat_with(|| {
            taken.set(taken.get() + 1);
            Ok([0_u8; 512])
        });
        let read = read_up_to(tokio_stream::iter(endless), 2048).await;
        assert!(matches!(read, Err(EngineError::TooLarge(2048))), "{read:?}");
        assert_eq!(taken.get(), 5, "one part past the limit and no more");
    }

    #[test]
    fn a_range_is_asked_for_with_its_gateway() {
        let picked = |gateway: Option<&str>| {
            let config = IpamConfig {
                subnet: Some("172.31.0.0/16".to_owned()),
                gateway: gateway.map(str::to_owned),
                ..Default::default()
            };
            let range = same_range(Some(Ipam {
                config: Some(vec![config]),
                ..Default::default()
            }));
            let range = range.expect("a range");
            assert_eq!(range.subnet.as_deref(), Some("172.31.0.0/16"));
            range.gateway
        };
        assert_eq!(picked(None).as_deref(), Some("172.31.0.1"));
        assert_eq!(picked(Some("172.31.0.9/16")).as_deref(), Some("172.31.0.9"));
        assert!(same_range(None).is_none());
    }

    #[tokio::test]
    async fn an_answer_of_exactly_the_limit_is_whole() {
        let parts = tokio_stream::iter([Ok([1_u8; 512]), Ok([2; 512])]);
        let read = read_up_to(parts, 1024).await.expect("an answer");
        assert_eq!(read, Some([[1; 512], [2; 512]].concat()));
    }
}
