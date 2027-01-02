// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend's decisions, against an engine in memory.
#![expect(clippy::expect_used, reason = "tests")]

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_egress::wanted::{Applied, Policy, Wanted};
use krishiv_platform_sandbox_backend::{
    AllowedHost, BootstrapCredential, Egress, EgressEnforcement, Image, InCellEndpoint,
    IngressRole, InstallId, IpRange, Isolation, Mount, MountSource, ObservedState, Output, Profile,
    SandboxBackend, SandboxError, SandboxSize, SandboxSpec, label,
};
use krishiv_platform_sandbox_docker::engine::{
    ContainerInfo, ContainerMount, ContainerSpec, ContainerStatus, Engine, EngineError, EngineInfo,
    HostName, MountKind, NetworkInfo, NetworkSpec, PathKind, Purpose,
};
use krishiv_platform_sandbox_docker::{
    AgentIdentity, Callers, DockerConfig, DockerSandboxes, EgressProxy, PinnedImage,
};
use krishiv_platform_types::{OrgId, PlatformId as _, SandboxId, WorkspaceId};
use krishiv_sandbox_protocol::{End, EndRecord, Sensitive};
use uuid::Uuid;

#[path = "fake/doctor.rs"]
mod doctor;
#[path = "fake/reach.rs"]
mod reach;

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOST_KERNEL: &str = "7.0.0-host";
const NO_QUOTA: &str = "quota size requested but no quota support";

#[derive(Debug)]
struct Held {
    info: ContainerInfo,
}

#[derive(Debug, Default)]
struct State {
    info: EngineInfo,
    images: BTreeSet<String>,
    containers: BTreeMap<String, Held>,
    networks: BTreeMap<String, NetworkInfo>,
    /// Everything that was ever asked for, also when it is gone again.
    created: Vec<ContainerSpec>,
    uploads: BTreeMap<String, Vec<u8>>,
    /// What the containers wrote, and when.
    logs: BTreeMap<String, Vec<(Timestamp, String)>>,
    links: BTreeSet<String>,
    end_file: Option<Vec<u8>>,
    /// What a container prints that ends at once; `None` for one that stays.
    prints: Option<(i64, String)>,
    /// What the check of the firewall prints; `None` for one that never ends.
    dials: Option<(i64, String)>,
    /// What a container prints that asks for this machine's address.
    host: Option<(i64, String)>,
    pools_used_up: bool,
    /// So many networks there can be; `None` for no limit.
    most_networks: Option<usize>,
    /// Its volumes are on a file system with quotas.
    quota: bool,
    no_gateway: bool,
    /// The removal of a container never ends.
    stuck: bool,
    proxy: Proxy,
    /// The last network of each of these names had no way out; also after its removal.
    internal: BTreeSet<String>,
    /// The networks in which a container can have an address of its choice.
    fixed: BTreeSet<String>,
}

impl State {
    fn printed_by(&self, name: &str) -> Option<(i64, String)> {
        let made = self.created.iter().rev().find(|spec| spec.name == name);
        if made.is_some_and(dials) {
            self.dials.clone()
        } else if made.is_some_and(asks_for_host) {
            self.host.clone()
        } else {
            self.prints.clone()
        }
    }
}

/// It is the check of the firewall.
fn dials(spec: &ContainerSpec) -> bool {
    spec.argv.get(1).is_some_and(|word| word == "dial")
}

/// It asks for this machine's address.
fn asks_for_host(spec: &ContainerSpec) -> bool {
    spec.argv.first().is_some_and(|word| word == "getent")
}

/// What the program in the proxy's container does, without the network.
#[derive(Debug, Default)]
struct Proxy {
    wanted: Option<Wanted>,
    applied: Applied,
    /// The proxy starts anew when it gets its next list, before it reads it.
    ends_at_next_list: bool,
    /// So many more looks still find the answer before the last one.
    late: u32,
    before: Applied,
    /// It runs and does nothing.
    stuck: bool,
    /// How often it got a list.
    lists: u32,
}

impl Proxy {
    /// A new run: nothing is open, and the list of the run before is not taken.
    fn starts(&mut self) {
        self.before = std::mem::take(&mut self.applied);
        self.applied.run = fresh().to_string();
    }

    fn gets(&mut self, wanted: Wanted, member_at: &BTreeMap<String, IpAddr>) {
        self.lists += 1;
        if std::mem::take(&mut self.ends_at_next_list) {
            self.starts();
        } else if !self.stuck && wanted.run == self.applied.run {
            if self.wanted.as_ref() != Some(&wanted) {
                assert!(wanted.version > self.applied.version, "a new list is newer");
            }
            self.before = std::mem::take(&mut self.applied);
            self.applied.run.clone_from(&wanted.run);
            self.applied.version = wanted.version;
            for (id, attachment) in &wanted.sandboxes {
                if member_at.get(&network_of(id)) == Some(&attachment.listen) {
                    self.applied.open.insert(id.clone());
                } else {
                    let reason = "no such address".to_owned();
                    self.applied.failed.insert(id.clone(), reason);
                }
            }
        }
        self.wanted = Some(wanted);
    }

    fn answer(&mut self) -> Applied {
        if self.late > 0 {
            self.late -= 1;
            return self.before.clone();
        }
        self.applied.clone()
    }
}

const PROXY: &str = "krishiv-egress-proxy";
const STATE: &str = "/run/krishiv/state";

fn network_of(id: &str) -> String {
    format!("krishiv-sbx-{id}")
}

fn packed(value: &impl serde::Serialize) -> Vec<u8> {
    let text = serde_json::to_vec(value).expect("json");
    let mut header = tar::Header::new_gnu();
    header.set_size(text.len() as u64);
    let mut archive = tar::Builder::new(Vec::new());
    archive
        .append_data(&mut header, "file", text.as_slice())
        .expect("an archive");
    archive.into_inner().expect("an archive")
}

fn unpacked(archive: &[u8]) -> Wanted {
    let mut archive = tar::Archive::new(archive);
    let mut files = archive.entries().expect("an archive");
    let file = files.next().expect("a file").expect("a file");
    serde_json::from_reader(file).expect("a wanted list")
}

#[derive(Debug, Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change<T>(
        &self,
        name: &str,
        change: impl FnOnce(&mut ContainerInfo) -> T,
    ) -> Result<T, EngineError> {
        let mut state = self.state();
        let held = state
            .containers
            .get_mut(name)
            .ok_or_else(|| EngineError::NotFound(name.to_owned()))?;
        Ok(change(&mut held.info))
    }

    /// Changes the one sandbox container there is.
    fn only(&self, change: impl FnOnce(&mut ContainerInfo)) {
        let mut state = self.state();
        assert_eq!(state.containers.len(), 1);
        if let Some(held) = state.containers.values_mut().next() {
            change(&mut held.info);
        }
    }
    fn is_empty(&self) -> bool {
        let state = self.state();
        state.containers.is_empty() && state.networks.is_empty()
    }
}

fn has(labels: &BTreeMap<String, String>, key: &str, value: &str) -> bool {
    labels.get(key).is_some_and(|found| found == value)
}

impl Engine for Fake {
    async fn info(&self) -> Result<EngineInfo, EngineError> {
        Ok(self.state().info.clone())
    }

    async fn image(&self, reference: &str, digest: &str) -> Result<Option<String>, EngineError> {
        let name = format!("{reference}@{digest}");
        Ok(self.state().images.contains(&name).then_some(name))
    }

    async fn create_network(&self, spec: &NetworkSpec) -> Result<(), EngineError> {
        let mut state = self.state();
        let full = |most| state.networks.len() >= most;
        if state.pools_used_up || state.most_networks.is_some_and(full) {
            return Err(EngineError::PoolsUsedUp(
                "no address pool is left".to_owned(),
            ));
        }
        let gateway = (!state.no_gateway).then_some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(!state.networks.contains_key(&spec.name));
        let network = NetworkInfo {
            name: spec.name.clone(),
            gateway,
            labels: spec.labels.clone(),
            created_at: Some(Timestamp::now()),
        };
        if spec.internal {
            state.internal.insert(spec.name.clone());
        } else {
            state.internal.remove(&spec.name);
        }
        if spec.fixed_addresses {
            state.fixed.insert(spec.name.clone());
        }
        state.networks.insert(spec.name.clone(), network);
        Ok(())
    }

    async fn network(&self, name: &str) -> Result<Option<NetworkInfo>, EngineError> {
        Ok(self.state().networks.get(name).map(copy_network))
    }

    async fn networks(&self, key: &str, value: &str) -> Result<Vec<NetworkInfo>, EngineError> {
        let state = self.state();
        let found = state
            .networks
            .values()
            .filter(|n| has(&n.labels, key, value));
        Ok(found.map(copy_network).collect())
    }

    async fn connect(
        &self,
        network: &str,
        container: &str,
        address: IpAddr,
    ) -> Result<(), EngineError> {
        let state = self.state();
        if !state.networks.contains_key(network) {
            return Err(EngineError::NotFound(network.to_owned()));
        }
        if !state.fixed.contains(network) {
            return Err(EngineError::Refused(format!("{network}: no range")));
        }
        drop(state);
        self.change(container, |info| {
            info.addresses.insert(network.to_owned(), address);
        })
    }

    async fn disconnect(&self, network: &str, container: &str) -> Result<(), EngineError> {
        let gone = self.change(container, |info| {
            info.addresses.remove(network);
        });
        gone.or_else(|error| match error {
            EngineError::NotFound(_) => Ok(()),
            error => Err(error),
        })
    }

    async fn remove_network(&self, name: &str) -> Result<(), EngineError> {
        let mut state = self.state();
        // The next network may get the same addresses.
        if let Some(held) = state.containers.get(PROXY) {
            assert!(!held.info.addresses.contains_key(name), "{name}: a member");
            let open = &state.proxy.applied.open;
            let open = open.iter().any(|id| network_of(id) == name);
            let runs = held.info.status == ContainerStatus::Running;
            assert!(!(runs && open), "{name}: the proxy still serves it");
        }
        state.networks.remove(name);
        state.fixed.remove(name);
        Ok(())
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<(), EngineError> {
        let mut state = self.state();
        if state.containers.contains_key(&spec.name) {
            return Err(EngineError::Conflict(spec.name.clone()));
        }
        let sized =
            |mount: &ContainerMount| matches!(mount.kind, MountKind::Anonymous { size: Some(_) });
        if !state.quota && spec.mounts.iter().any(sized) {
            return Err(EngineError::Refused(NO_QUOTA.to_owned()));
        }
        state.created.push(spec.clone());
        let info = ContainerInfo {
            name: spec.name.clone(),
            labels: spec.labels.clone(),
            created_at: Some(Timestamp::now()),
            status: ContainerStatus::Created,
            exit_code: None,
            oom_killed: false,
            finished_at: None,
            addresses: BTreeMap::new(),
        };
        let held = Held { info };
        state.containers.insert(spec.name.clone(), held);
        Ok(())
    }

    async fn start(&self, name: &str) -> Result<(), EngineError> {
        let mut state = self.state();
        let prints = state.printed_by(name);
        let joined = state.containers.get(name).map(|held| &held.info.addresses);
        let mut joined = joined.into_iter().flat_map(BTreeMap::keys);
        if joined.any(|network| network != name && !state.networks.contains_key(network)) {
            return Err(EngineError::NotFound(name.to_owned()));
        }
        if name == PROXY {
            state.proxy.starts();
        }
        drop(state);
        self.change(name, |info| match prints {
            Some((code, _)) => {
                info.status = ContainerStatus::Exited;
                info.exit_code = Some(code);
            }
            None => {
                info.status = ContainerStatus::Running;
                let address = IpAddr::V4(Ipv4Addr::LOCALHOST);
                info.addresses.insert(name.to_owned(), address);
            }
        })
    }

    async fn container(&self, name: &str) -> Result<Option<ContainerInfo>, EngineError> {
        let state = self.state();
        Ok(state
            .containers
            .get(name)
            .map(|held| copy_container(&held.info)))
    }

    async fn containers(&self, key: &str, value: &str) -> Result<Vec<ContainerInfo>, EngineError> {
        let state = self.state();
        let found = state.containers.values().map(|held| &held.info);
        let found = found.filter(|info| has(&info.labels, key, value));
        Ok(found.map(copy_container).collect())
    }

    async fn kill_container(&self, name: &str) -> Result<(), EngineError> {
        self.change(name, |info| info.status = ContainerStatus::Exited)
    }

    async fn remove_container(&self, name: &str) -> Result<(), EngineError> {
        if self.state().stuck {
            std::future::pending::<()>().await;
        }
        let mut state = self.state();
        state.containers.remove(name);
        if name == PROXY {
            state.proxy = Proxy::default();
        }
        Ok(())
    }

    async fn path(&self, _: &str, path: &str) -> Result<PathKind, EngineError> {
        Ok(if self.state().links.contains(path) {
            PathKind::Link
        } else {
            PathKind::Other
        })
    }

    async fn upload(&self, name: &str, path: &str, archive: Vec<u8>) -> Result<(), EngineError> {
        if path == STATE {
            let mut state = self.state();
            let state = &mut *state;
            let held = state.containers.get(name);
            let held = held.ok_or_else(|| EngineError::NotFound(name.to_owned()))?;
            let addresses = &held.info.addresses;
            state.proxy.gets(unpacked(&archive), addresses);
            return Ok(());
        }
        assert_eq!(path, "/run/krishiv");
        self.change(name, |info| {
            assert_eq!(info.status, ContainerStatus::Created);
        })?;
        self.state().uploads.insert(name.to_owned(), archive);
        Ok(())
    }

    async fn download(
        &self,
        _: &str,
        path: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        if path == format!("{STATE}/wanted.json") {
            return Ok(self.state().proxy.wanted.as_ref().map(packed));
        }
        if path == format!("{STATE}/applied.json") {
            return Ok(Some(packed(&self.state().proxy.answer())));
        }
        assert_eq!(path, "/run/krishiv/agent/end");
        match self.state().end_file.clone() {
            Some(file) if file.len() > limit => Err(EngineError::TooLarge(limit)),
            file => Ok(file),
        }
    }

    async fn output(&self, name: &str, _: usize) -> Result<String, EngineError> {
        Ok(self
            .state()
            .printed_by(name)
            .map_or_else(String::new, |(_, text)| text))
    }

    async fn log(
        &self,
        name: &str,
        since: i32,
        take: &mut (dyn FnMut(&[u8]) -> ControlFlow<()> + Send),
    ) -> Result<(), EngineError> {
        let log = self.state().logs.get(name).cloned().unwrap_or_default();
        for (at, text) in log {
            if at.as_second() >= i64::from(since)
                && take(format!("{at:.9} {text}").as_bytes()).is_break()
            {
                break;
            }
        }
        Ok(())
    }
}

fn copy_network(from: &NetworkInfo) -> NetworkInfo {
    NetworkInfo {
        name: from.name.clone(),
        gateway: from.gateway,
        labels: from.labels.clone(),
        created_at: from.created_at,
    }
}

fn copy_container(from: &ContainerInfo) -> ContainerInfo {
    ContainerInfo {
        name: from.name.clone(),
        labels: from.labels.clone(),
        created_at: from.created_at,
        status: from.status,
        exit_code: from.exit_code,
        oom_killed: from.oom_killed,
        finished_at: from.finished_at,
        addresses: from.addresses.clone(),
    }
}

fn fresh() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    Uuid::from_u128((nanos << 32) ^ u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// An engine that has the image `sandbox`.
fn engine() -> Fake {
    let fake = Fake::default();
    let mut state = fake.state();
    state.info.kernel = HOST_KERNEL.to_owned();
    state.info.runtimes = vec!["runc".to_owned()];
    state.images.insert(format!("sandbox@{DIGEST}"));
    drop(state);
    fake
}

fn config() -> DockerConfig {
    DockerConfig {
        install: InstallId(fresh()),
        agent: PathBuf::from("/opt/krishiv/agent"),
        helper: PathBuf::from("/opt/krishiv/files"),
        callers: Callers {
            ca: "ca".to_owned(),
            control: "spiffe://install/platformd/api".to_owned(),
            data: None,
        },
        keys: Arc::new(|_| {
            Ok(AgentIdentity {
                certificate: "certificate".to_owned(),
                key: Sensitive::new("the-private-key"),
            })
        }),
        probe_image: Some(PinnedImage {
            reference: "sandbox".to_owned(),
            digest: DIGEST.to_owned(),
        }),
        socket: PathBuf::from("/var/run/docker.sock"),
        proxy: None,
        wall_ports: Vec::new(),
        host_ports: None,
    }
}

fn spec(config: &DockerConfig) -> SandboxSpec {
    let hard_limit = (Timestamp::now() + SignedDuration::from_mins(10)).as_second();
    SandboxSpec {
        id: SandboxId::from_uuid(fresh()),
        org: OrgId::from_uuid(fresh()),
        workspace: WorkspaceId::from_uuid(fresh()),
        install: config.install,
        profile: Profile::Session,
        image: Image::Pinned {
            reference: "sandbox".to_owned(),
            digest: DIGEST.to_owned(),
        },
        size: SandboxSize {
            cpu_millis: 1_000,
            memory_bytes: 512 << 20,
            disk_bytes: 1 << 30,
        },
        command: None,
        env: BTreeMap::new(),
        mounts: Vec::new(),
        egress: Egress::DenyAll,
        in_cell_endpoints: Vec::new(),
        ingress_from: Some(IngressRole::KernelRelay),
        manager_files: false,
        bootstrap: BootstrapCredential::new("the-bootstrap-credential".to_owned()),
        idle_limit: Some(Duration::from_secs(3_600)),
        hard_limit_at: Timestamp::from_second(hard_limit).unwrap_or(Timestamp::MAX),
        local_user: None,
    }
}

async fn open(fake: &Fake, config: &DockerConfig) -> DockerSandboxes<Fake> {
    DockerSandboxes::with_engine(fake.clone(), config.clone())
        .await
        .expect("the backend opens")
}

#[track_caller]
fn refused<T: std::fmt::Debug>(got: Result<T, SandboxError>, part: &str) {
    let error = got.expect_err("it is refused").to_string();
    assert!(error.contains(part), "{error:?} does not say {part:?}");
}

#[tokio::test]
async fn an_engine_without_root_is_refused() {
    let fake = engine();
    fake.state().info.rootless = true;
    refused(
        DockerSandboxes::with_engine(fake, config()).await,
        "runs without root",
    );
}

/// Opens on an engine with `runsc` whose check prints `prints`; gives the class, the reason and the sandbox's runtime.
async fn with_runsc(code: i64, prints: &str) -> (Isolation, Option<String>, Option<String>) {
    let fake = engine();
    fake.state().info.runtimes.push("runsc".to_owned());
    fake.state().prints = Some((code, prints.to_owned()));
    let config = config();
    let backend = open(&fake, &config).await;
    assert!(fake.is_empty(), "the check's container is gone");
    fake.state().prints = None;
    backend.create(&spec(&config)).await.expect("a sandbox");
    let caps = backend.capabilities().await;
    let state = fake.state();
    let [probe, sandbox] = state.created.as_slice() else {
        unreachable!("one check and one sandbox")
    };
    assert_eq!(probe.runtime.as_deref(), Some("runsc"));
    assert_eq!(probe.network, None);
    (
        caps.isolation,
        caps.isolation_limit,
        sandbox.runtime.clone(),
    )
}

#[tokio::test]
async fn gvisor_is_used_only_when_the_check_shows_another_kernel() {
    assert_eq!(
        with_runsc(0, "4.19.0-gvisor\n").await,
        (Isolation::Gvisor, None, Some("runsc".to_owned()))
    );
    for (code, prints, reason) in [
        (0, HOST_KERNEL, "gives a sandbox this machine's kernel"),
        (0, "", "did not show which kernel"),
        (1, "no such program", "failed: no such program"),
    ] {
        let (isolation, limit, runtime) = with_runsc(code, prints).await;
        assert_eq!((isolation, runtime), (Isolation::Process, None));
        let limit = limit.expect("a reason");
        assert!(limit.contains(reason), "{limit}");
    }
}

#[tokio::test]
async fn without_a_check_the_class_is_process_and_says_why() {
    let fake = engine();
    let mut config = config();
    let limit = open(&fake, &config).await.capabilities().await;
    assert_eq!(limit.isolation, Isolation::Process);
    assert!(
        limit
            .isolation_limit
            .is_some_and(|l| l.contains("not installed"))
    );

    fake.state().info.runtimes.push("runsc".to_owned());
    config.probe_image = None;
    let limit = open(&fake, &config).await.capabilities().await;
    assert!(
        limit
            .isolation_limit
            .is_some_and(|l| l.contains("no image is set"))
    );

    config.probe_image = Some(PinnedImage {
        reference: "other".to_owned(),
        digest: DIGEST.to_owned(),
    });
    let limit = open(&fake, &config).await.capabilities().await;
    assert!(
        limit
            .isolation_limit
            .is_some_and(|l| l.contains("is missing: other"))
    );
    assert!(fake.state().created.is_empty());
}

#[tokio::test]
async fn a_sandbox_is_one_container_on_a_network_of_its_own() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let mut spec = spec(&config);
    spec.mounts = vec![Mount {
        source: MountSource::Volume("data".to_owned()),
        target: PathBuf::from("/data"),
        read_only: true,
    }];
    let made = backend.create(&spec).await.expect("a sandbox");
    assert_eq!(backend.create(&spec).await.expect("the same"), made);

    let state = fake.state();
    let [container] = state.created.as_slice() else {
        unreachable!("one container")
    };
    assert!(state.networks.contains_key(&container.name));
    assert_eq!(container.network.as_ref(), Some(&container.name));
    assert_eq!(container.memory_bytes, spec.size.memory_bytes);
    let last = container.mounts.last().expect("a mount");
    assert_eq!(last.kind, MountKind::Anonymous { size: None });
    assert_eq!(last.target, PathBuf::from("/run/krishiv"));
    // What the engine shows to everyone who may ask it holds no secret.
    let shown = format!("{container:?}");
    assert!(!shown.contains("the-private-key") && !shown.contains("the-bootstrap-credential"));
    let upload = state.uploads.get(&container.name).expect("an upload");
    let held = String::from_utf8_lossy(upload);
    assert!(held.contains("the-private-key") && held.contains("the-bootstrap-credential"));
}

/// Opens on an engine and makes a sandbox; gives the reason why the limits do not hold, and the size of its folder.
async fn with_disk(
    gvisor: bool,
    quota: bool,
    change: fn(&mut DockerConfig),
) -> (Option<String>, Option<u64>) {
    let fake = engine();
    if gvisor {
        fake.state().info.runtimes.push("runsc".to_owned());
        fake.state().prints = Some((0, "4.19.0-gvisor".to_owned()));
    }
    fake.state().quota = quota;
    let mut config = config();
    change(&mut config);
    let backend = open(&fake, &config).await;
    assert!(fake.is_empty(), "the check's container is gone");
    fake.state().prints = None;
    let spec = spec(&config);
    backend.create(&spec).await.expect("a sandbox");
    let limit = backend.disk_limit();
    let caps = backend.capabilities().await;
    assert_eq!(caps.limits_enforced, limit.is_none());
    let state = fake.state();
    let made = state.created.last().expect("the sandbox");
    assert!(made.name.ends_with(&key(&spec)) && made.memory_bytes == spec.size.memory_bytes);
    let Some(MountKind::Anonymous { size }) = made.mounts.last().map(|mount| &mount.kind) else {
        unreachable!("its own folder comes last")
    };
    (limit, *size)
}

#[tokio::test]
async fn the_limits_hold_with_a_quota_and_gvisor_only() {
    let nothing: fn(&mut DockerConfig) = |_| ();
    let no_image: fn(&mut DockerConfig) = |config| config.probe_image = None;
    let no_such_image: fn(&mut DockerConfig) = |config| {
        config.probe_image = Some(PinnedImage {
            reference: "other".to_owned(),
            digest: DIGEST.to_owned(),
        });
    };
    let size = Some(1 << 30);
    assert_eq!(with_disk(true, true, nothing).await, (None, size));
    for (gvisor, quota, change, reason, sized) in [
        (false, true, nothing, "without gVisor", size),
        (true, false, nothing, NO_QUOTA, None),
        (false, false, nothing, NO_QUOTA, None),
        (true, true, no_image, "no image is set", None),
        (
            true,
            true,
            no_such_image,
            "the image of the check: other",
            None,
        ),
    ] {
        let (limit, got) = with_disk(gvisor, quota, change).await;
        assert_eq!(got, sized, "{reason}");
        let limit = limit.expect("a reason");
        assert!(limit.contains(reason), "{limit}");
    }
}

#[tokio::test]
async fn a_spec_it_cannot_honour_makes_nothing() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let good = || spec(&config);
    let mount = |source: &str, target: &str| Mount {
        source: MountSource::Path(PathBuf::from(source)),
        target: PathBuf::from(target),
        read_only: false,
    };

    let mut other = good();
    other.install = InstallId(fresh());
    refused(backend.create(&other).await, "another install");
    let mut host = good();
    host.image = Image::Host;
    refused(backend.create(&host).await, "a pinned image");
    let mut missing = good();
    missing.image = Image::Pinned {
        reference: "missing".to_owned(),
        digest: DIGEST.to_owned(),
    };
    refused(backend.create(&missing).await, "does not pull it by itself");

    for (mounts, why) in [
        (vec![mount("/srv/a", "/tmp")], "a folder in memory"),
        (vec![mount("/srv/a", "/etc")], "a folder of the system"),
        (vec![mount("/srv/a", "/run/krishiv")], "is not allowed"),
        (vec![mount("/srv/a", "/opt")], "the sandbox's own programs"),
        (
            vec![mount("/srv/a", "/opt/krishiv/agent")],
            "the sandbox's own programs",
        ),
        (
            vec![mount("/srv/a", "/data"), mount("/srv/b", "/data/b")],
            "another mount is above it or inside it",
        ),
        (
            vec![mount("/var/run", "/data")],
            "the socket of the container engine",
        ),
        (
            vec![mount("/", "/data")],
            "the socket of the container engine",
        ),
    ] {
        let mut spec = good();
        spec.mounts = mounts;
        refused(backend.create(&spec).await, why);
    }
    assert!(fake.is_empty());
    assert!(fake.state().created.is_empty());
}

#[tokio::test]
async fn a_link_in_the_image_under_a_mount_or_an_own_path_is_refused() {
    for link in [
        "/data",
        "/data/in",
        "/run",
        "/run/krishiv",
        "/tmp",
        "/opt/krishiv",
    ] {
        let fake = engine();
        let config = config();
        let backend = open(&fake, &config).await;
        fake.state().links.insert(link.to_owned());
        let mut spec = spec(&config);
        spec.mounts = vec![Mount {
            source: MountSource::Volume("data".to_owned()),
            target: PathBuf::from("/data/in"),
            read_only: false,
        }];
        refused(
            backend.create(&spec).await,
            &format!("{link} is a link in the image"),
        );
        assert!(fake.is_empty(), "nothing is left for {link}");
        assert!(fake.state().uploads.is_empty(), "no key reached {link}");
    }
}

/// The manager reaches the data channel of a task whose files it moves, and of no other sandbox.
#[tokio::test]
async fn only_a_task_with_files_lets_the_manager_at_its_data_channel() {
    let fake = engine();
    let mut config = config();
    let relay = "spiffe://install/relay";
    config.callers.data = Some(relay.to_owned());
    let backend = open(&fake, &config).await;
    let manager = config.callers.control.clone();
    for (manager_files, ingress_from, data) in [
        (true, None, Some(manager)),
        (false, None, None),
        (
            false,
            Some(IngressRole::KernelRelay),
            Some(relay.to_owned()),
        ),
    ] {
        let mut spec = spec(&config);
        spec.profile = if ingress_from.is_some() {
            Profile::Session
        } else {
            Profile::Task
        };
        spec.command = ingress_from.is_none().then(|| vec!["true".to_owned()]);
        spec.ingress_from = ingress_from;
        spec.manager_files = manager_files;
        backend.create(&spec).await.expect("a sandbox");
        let name = format!("krishiv-sbx-{}", spec.id.as_uuid().simple());
        let files = fake.state().uploads.get(&name).cloned().expect("an upload");
        let files = String::from_utf8_lossy(&files).into_owned();
        let shown = data.map_or("null".to_owned(), |data| format!("\"{data}\""));
        assert!(
            files.contains(&format!("\"data\":{shown}")),
            "{manager_files}: {files}"
        );
    }
}

/// A session's command is its server: it has a port, is not the work, and leaves no values.
#[tokio::test]
async fn a_sessions_command_is_a_server() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let mut server = spec(&config);
    server.profile = Profile::Session;
    server.command = Some(vec!["serve".to_owned()]);
    server.ingress_from = Some(IngressRole::KernelRelay);
    server.egress = Egress::OpenMinus(vec![IpRange {
        network: Ipv4Addr::new(10, 0, 0, 0).into(),
        prefix: 8,
    }]);
    let mut task = spec(&config);
    task.profile = Profile::Task;
    task.command = Some(vec!["work".to_owned()]);
    task.ingress_from = None;
    for (spec, expected, values) in [
        (
            server,
            r#""command":{"argv":["serve"],"is_work":false,"port":17424}"#,
            false,
        ),
        (task, r#""command":{"argv":["work"],"is_work":true}"#, true),
    ] {
        backend.create(&spec).await.expect("a sandbox");
        let name = format!("krishiv-sbx-{}", spec.id.as_uuid().simple());
        let files = fake.state().uploads.get(&name).cloned().expect("an upload");
        let files = String::from_utf8_lossy(&files).into_owned();
        assert!(files.contains(expected), "{files}");
        assert_eq!(!files.contains(r#""values_file":null"#), values, "{files}");
    }
}

/// The agent tells callers apart by name, so an ingress with the manager's name would control the session.
#[tokio::test]
async fn a_session_whose_ingress_has_the_managers_name_is_refused() {
    let fake = engine();
    let mut config = config();
    config.callers.data = Some(config.callers.control.clone());
    let backend = open(&fake, &config).await;
    let mut spec = spec(&config);
    spec.profile = Profile::Session;
    spec.command = None;
    spec.ingress_from = Some(IngressRole::KernelRelay);
    refused(
        backend.create(&spec).await,
        "has the name of the caller that controls sandboxes",
    );
    assert!(fake.is_empty(), "nothing is left");
    assert!(fake.state().uploads.is_empty(), "no key was handed out");
}

#[tokio::test]
async fn a_failed_create_leaves_nothing() {
    let fake = engine();
    let mut config = config();
    let backend = open(&fake, &config).await;
    fake.state().pools_used_up = true;
    let error = backend
        .create(&spec(&config))
        .await
        .expect_err("no network");
    assert!(
        matches!(&error, SandboxError::LimitReached { setting } if setting.contains("default-address-pools")),
        "{error:?}"
    );
    fake.state().pools_used_up = false;

    fake.state().no_gateway = true;
    refused(backend.create(&spec(&config)).await, "has no gateway");
    assert!(fake.is_empty());
    fake.state().no_gateway = false;

    fake.state().prints = Some((3, "the agent cannot read its configuration".to_owned()));
    refused(
        backend.create(&spec(&config)).await,
        "the agent cannot read its configuration",
    );
    assert!(fake.is_empty());
    fake.state().prints = None;

    config.keys = Arc::new(|_| Err("no control key".to_owned()));
    let backend = open(&fake, &config).await;
    refused(backend.create(&spec(&config)).await, "no control key");
    assert!(fake.is_empty());
}

#[tokio::test]
async fn a_create_that_was_cut_off_is_made_anew() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let spec = spec(&config);
    let made = backend.create(&spec).await.expect("a sandbox");
    fake.only(|info| {
        info.status = ContainerStatus::Created;
        info.addresses.clear();
    });
    let seen = backend.observe(&made).await.expect("a state");
    assert_eq!((seen.state, seen.end), (ObservedState::Ended, None));
    let listed = backend.list(&config.install).await.expect("a list");
    assert!(listed.is_empty());
    assert_eq!(backend.create(&spec).await.expect("again"), made);
    assert_eq!(fake.state().created.len(), 2);
}

#[tokio::test]
async fn opening_removes_only_old_leftovers_of_its_own_install() {
    let fake = engine();
    let config = config();
    let other = self::config();
    let backend = open(&fake, &config).await;
    let foreign = open(&fake, &other).await;
    let mut names = Vec::new();
    for (backend, config, age, status) in [
        (&backend, &config, 60, ContainerStatus::Created),
        (&backend, &config, 1, ContainerStatus::Created),
        (&backend, &config, 60, ContainerStatus::Running),
        (&foreign, &other, 60, ContainerStatus::Created),
    ] {
        let spec = spec(config);
        backend.create(&spec).await.expect("a sandbox");
        let name = format!("krishiv-sbx-{}", spec.id.as_uuid().simple());
        let at = Timestamp::now() - SignedDuration::from_mins(age);
        fake.change(&name, |info| {
            info.status = status;
            info.created_at = Some(at);
        })
        .expect("the container");
        if let Some(network) = fake.state().networks.get_mut(&name) {
            network.created_at = Some(at);
        }
        names.push(name);
    }
    open(&fake, &config).await;
    let state = fake.state();
    let left = |name: &String| {
        (
            state.containers.contains_key(name),
            state.networks.contains_key(name),
        )
    };
    let left: Vec<_> = names.iter().map(left).collect();
    assert_eq!(
        left,
        [(false, false), (true, true), (true, true), (true, true)]
    );
}

/// The archive that the engine gives of the file with the end record.
fn archive(record: &[u8]) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(record.len().try_into().expect("a size"));
    header.set_mode(0o600);
    archive
        .append_data(&mut header, "end", record)
        .expect("an entry");
    archive.into_inner().expect("an archive")
}

#[tokio::test]
async fn the_end_is_the_agents_record_before_the_engines_view() {
    let finished = Timestamp::from_millisecond(1_800_000_000_123).expect("a time");
    let engine_time = Timestamp::from_second(1_800_000_009).expect("a time");
    let record = EndRecord {
        end: End::Exited(7),
        at_ms: finished.as_millisecond(),
    };
    let record = archive(&record.encode());
    for (file, oom, code, end, at) in [
        (Some(record), true, 137, End::Exited(7), finished),
        (
            Some(archive(b"short")),
            true,
            137,
            End::OutOfMemory,
            engine_time,
        ),
        (
            Some(vec![0; 1 << 20]),
            true,
            137,
            End::OutOfMemory,
            engine_time,
        ),
        (None, true, 137, End::OutOfMemory, engine_time),
        (None, false, 124, End::Deadline, engine_time),
        (None, false, 137, End::Unknown, engine_time),
    ] {
        let fake = engine();
        let config = config();
        let backend = open(&fake, &config).await;
        let made = backend.create(&spec(&config)).await.expect("a sandbox");
        fake.state().end_file = file;
        fake.only(|info| {
            info.status = ContainerStatus::Exited;
            info.exit_code = Some(code);
            info.oom_killed = oom;
            info.finished_at = Some(engine_time);
            info.addresses.clear();
        });
        let seen = backend.observe(&made).await.expect("a state");
        assert_eq!(seen.state, ObservedState::Ended);
        assert_eq!((seen.end, seen.finished_at), (Some(end), Some(at)));
    }
}

#[tokio::test]
async fn the_output_goes_on_behind_its_place_and_is_complete_once_the_container_has_ended() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let made = backend.create(&spec(&config)).await.expect("a sandbox");
    let name = {
        let state = fake.state();
        state.containers.keys().next().cloned().expect("a name")
    };
    let print = |ms: i64, text: &str| {
        let at = Timestamp::from_millisecond(1_800_000_000_000 + ms).expect("a time");
        let line = (at, format!("{text}\n"));
        let mut state = fake.state();
        state.logs.entry(name.clone()).or_default().push(line);
    };
    let texts = |output: &Output| -> Vec<String> {
        let lines = output.pieces.iter().flat_map(|piece| &piece.lines);
        lines
            .map(|line| String::from_utf8_lossy(&line.text).into_owned())
            .collect()
    };
    let mark = {
        let state = fake.state();
        let found = state.containers.values().next().expect("a container");
        found.info.labels["krishiv.ai/start-mark"].clone()
    };
    print(0, &format!("krishiv-sandboxd: started {mark}"));
    print(1, "one");
    print(2, "two");
    let first = backend.output(&made, None).await.expect("output");
    assert_eq!(texts(&first), ["one", "two"]);
    assert!(!first.complete && first.pieces.iter().all(|piece| !piece.lost));
    let place = first.pieces.last().map(|piece| piece.next.clone());

    print(3, "three");
    backend.halt(&made).await.expect("halted");
    let rest = backend.output(&made, place.as_ref()).await.expect("output");
    assert_eq!(texts(&rest), ["three"]);
    assert!(rest.complete && rest.pieces.iter().all(|piece| !piece.lost));

    fake.only(|info| info.status = ContainerStatus::Created);
    let none = backend.output(&made, None).await.expect("output");
    assert_eq!(none, Output::default());
    backend.destroy(&made).await.expect("destroyed");
    let gone = backend.output(&made, None).await;
    assert!(matches!(gone, Err(SandboxError::NotFound)), "{gone:?}");
    backend.halt(&made).await.expect("nothing is there");
}

#[tokio::test]
async fn expose_needs_a_network_and_a_free_port() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let closed = backend.create(&spec(&config)).await.expect("a sandbox");
    refused(backend.expose(&closed, 8888).await, "has no network");
    let mut spec = spec(&config);
    spec.egress = Egress::OpenMinus(vec![IpRange {
        network: [10, 0, 0, 0].into(),
        prefix: 8,
    }]);
    let made = backend.create(&spec).await.expect("a sandbox");
    refused(backend.expose(&made, 17_423).await, "the sandbox's own");
    backend.expose(&made, 8888).await.expect("an address");
}

#[tokio::test]
async fn a_container_of_another_install_is_not_touched() {
    let fake = engine();
    let config = config();
    let backend = open(&fake, &config).await;
    let other = open(&fake, &self::config()).await;
    let spec = spec(&config);
    let made = backend.create(&spec).await.expect("a sandbox");
    for got in [
        other.halt(&made).await,
        other.destroy(&made).await,
        other.destroy_id(spec.id).await,
        other.observe(&made).await.map(drop),
    ] {
        assert!(
            matches!(got, Err(SandboxError::ForeignRef { .. })),
            "{got:?}"
        );
    }
    assert!(!fake.is_empty());
    backend.destroy(&made).await.expect("it is gone");
    assert!(fake.is_empty());
}

/// The sandbox in the proxy's list.
fn key(spec: &SandboxSpec) -> String {
    spec.id.as_uuid().simple().to_string()
}

/// An engine with the proxy's image too, and a configuration that uses it.
fn proxied() -> (Fake, DockerConfig) {
    let fake = engine();
    fake.state().images.insert(format!("proxy@{DIGEST}"));
    let mut config = config();
    config.proxy = Some(EgressProxy {
        image: PinnedImage {
            reference: "proxy".to_owned(),
            digest: DIGEST.to_owned(),
        },
        program: PathBuf::from("/krishiv-egress-proxy"),
        closed: vec!["192.0.2.7/32".to_owned()],
    });
    (fake, config)
}

/// A sandbox that may reach one host and one endpoint in the cell.
fn with_way_out(config: &DockerConfig) -> SandboxSpec {
    let mut spec = spec(config);
    spec.egress = Egress::Allowlist(BTreeSet::from([AllowedHost {
        name: "pypi.org".to_owned(),
        port: Some(443),
    }]));
    spec.in_cell_endpoints = vec![InCellEndpoint {
        name: "krishiv-connect".to_owned(),
        host: "host.docker.internal".to_owned(),
        port: 15_002,
    }];
    spec
}

impl Fake {
    fn open_ids(&self) -> Vec<String> {
        self.state().proxy.applied.open.iter().cloned().collect()
    }

    fn proxy_at(&self, spec: &SandboxSpec) -> Option<IpAddr> {
        let state = self.state();
        let proxy = state.containers.get(PROXY)?;
        let network = network_of(&key(spec));
        proxy.info.addresses.get(&network).copied()
    }
}

#[tokio::test]
async fn a_way_out_leads_through_the_proxy_only() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let caps = backend.capabilities().await;
    assert_eq!(caps.egress, EgressEnforcement::Allowlist);
    let closed = spec(&config);
    backend.create(&closed).await.expect("a sandbox");
    assert!(fake.proxy_at(&closed).is_none(), "no way out, no proxy");

    let spec = with_way_out(&config);
    let id = key(&spec);
    backend.create(&spec).await.expect("a sandbox");
    assert_eq!(fake.open_ids(), std::slice::from_ref(&id));
    let listen = fake.proxy_at(&spec).expect("the proxy is a member");

    let state = fake.state();
    let wanted = state.proxy.wanted.as_ref().expect("a list");
    assert_eq!(wanted.closed, ["192.0.2.7/32"]);
    let attachment = wanted.sandboxes.get(&id).expect("the sandbox");
    assert_eq!(attachment.listen, listen);
    assert_eq!(attachment.sandbox, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let Policy::Hosts(hosts) = &attachment.policy else {
        unreachable!("a list of hosts")
    };
    let hosts: Vec<_> = hosts.iter().map(|h| (h.name.as_str(), h.port)).collect();
    assert_eq!(hosts, [("pypi.org", Some(443))]);
    let forward = attachment.forwards.get(&15_002).expect("the endpoint");
    assert_eq!(forward.host, "host.docker.internal");

    let network = network_of(&id);
    let made = |name: &str| state.created.iter().find(|c| c.name == name);
    let sandbox = made(&network).expect("the sandbox");
    let host = |name: &str| HostName {
        name: name.to_owned(),
        address: Some(listen),
    };
    assert_eq!(
        sandbox.host_names.to_vec(),
        [host("krishiv-connect"), host("krishiv-proxy")]
    );
    assert!(state.internal.contains(&network), "no other way out");
    let files = state.uploads.get(&network).expect("the agent's files");
    let files = String::from_utf8_lossy(files);
    assert!(files.contains("http://krishiv-proxy:3128"), "{files}");
    let proxy = made(PROXY).expect("the proxy");
    assert_eq!(proxy.purpose, Purpose::Proxy);
    assert_eq!(proxy.network.as_deref(), Some("krishiv-roles"));
}

/// An ingest names its hosts and no endpoint in the cell. It finds the proxy all the same.
#[tokio::test]
async fn a_way_out_without_an_endpoint_in_the_cell_leads_through_the_proxy_too() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let mut spec = with_way_out(&config);
    spec.in_cell_endpoints.clear();
    backend.create(&spec).await.expect("a sandbox");
    let listen = fake.proxy_at(&spec).expect("the proxy is a member");

    let state = fake.state();
    let wanted = state.proxy.wanted.as_ref().expect("a list");
    let attachment = wanted.sandboxes.get(&key(&spec)).expect("the sandbox");
    assert!(attachment.forwards.is_empty(), "nothing of the cell");
    let network = network_of(&key(&spec));
    let made = state.created.iter().find(|c| c.name == network);
    let proxy = HostName {
        name: "krishiv-proxy".to_owned(),
        address: Some(listen),
    };
    assert_eq!(made.expect("the sandbox").host_names.to_vec(), [proxy]);
    let files = state.uploads.get(&network).expect("the agent's files");
    let files = String::from_utf8_lossy(files);
    assert!(files.contains("http://krishiv-proxy:3128"), "{files}");
}

#[tokio::test]
async fn a_network_goes_after_the_proxy_has_closed_the_sandbox() {
    // The fake refuses to remove a network that the proxy serves or is a member of.
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let (first, second) = (with_way_out(&config), with_way_out(&config));
    let made = backend.create(&first).await.expect("a sandbox");
    backend.create(&second).await.expect("a sandbox");
    fake.state().proxy.late = 3;
    backend.destroy(&made).await.expect("it is gone");
    assert_eq!(fake.open_ids(), [key(&second)]);
    assert!(fake.proxy_at(&first).is_none());
    assert!(fake.proxy_at(&second).is_some());
}

#[tokio::test]
async fn a_proxy_that_starts_anew_in_the_middle_of_a_removal_is_waited_for() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let (first, second) = (with_way_out(&config), with_way_out(&config));
    let made = backend.create(&first).await.expect("a sandbox");
    backend.create(&second).await.expect("a sandbox");
    let run = fake.state().proxy.applied.run.clone();
    let lists = fake.state().proxy.lists;
    // It ends when the list without the sandbox arrives, and for some looks the old answer is still there.
    fake.state().proxy.ends_at_next_list = true;
    fake.state().proxy.late = 3;
    backend.destroy(&made).await.expect("it is gone");
    assert_ne!(fake.state().proxy.applied.run, run);
    assert!(fake.state().proxy.lists >= lists + 2, "one for each run");
    assert_eq!(fake.open_ids(), [key(&second)]);
}

#[tokio::test(start_paused = true)]
async fn a_network_stays_while_the_proxy_does_not_confirm() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let spec = with_way_out(&config);
    let made = backend.create(&spec).await.expect("a sandbox");
    fake.state().proxy.stuck = true;
    refused(backend.destroy(&made).await, "does not confirm");
    let network = network_of(&key(&spec));
    assert!(fake.state().networks.contains_key(&network));
    // A proxy that ended serves nobody.
    let ended = |info: &mut ContainerInfo| info.status = ContainerStatus::Exited;
    fake.change(PROXY, ended).expect("the proxy");
    backend.destroy(&made).await.expect("it is gone");
    assert!(!fake.state().networks.contains_key(&network));
}

#[tokio::test]
async fn a_lost_or_changed_proxy_is_made_anew_at_the_same_addresses() {
    let (fake, mut config) = proxied();
    let backend = open(&fake, &config).await;
    let first = with_way_out(&config);
    backend.create(&first).await.expect("a sandbox");
    let address = fake.proxy_at(&first);
    fake.state().containers.remove(PROXY);
    let second = with_way_out(&config);
    backend.create(&second).await.expect("a sandbox");
    assert_eq!(fake.proxy_at(&first), address);
    assert_eq!(fake.open_ids().len(), 2);

    // A new platformd with another program reads the list from the old container.
    let proxy = config.proxy.as_mut().expect("a proxy");
    proxy.program = PathBuf::from("/another");
    proxy.closed = Vec::new();
    let backend = open(&fake, &config).await;
    let third = with_way_out(&config);
    backend.create(&third).await.expect("a sandbox");
    assert_eq!(fake.proxy_at(&first), address);
    assert_eq!(fake.open_ids().len(), 3);
    let state = fake.state();
    let wanted = state.proxy.wanted.as_ref().expect("a list");
    assert!(wanted.closed.is_empty());
}

#[tokio::test]
async fn a_sandbox_is_made_and_removed_beside_a_running_proxy() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let first = with_way_out(&config);
    backend.create(&first).await.expect("a sandbox");
    backend.create(&spec(&config)).await.expect("no way out");
    let second = with_way_out(&config);
    backend.create(&second).await.expect("a way out");

    // A create that was cut off before the proxy joined its network.
    let cut = with_way_out(&config);
    let made = backend.create(&cut).await.expect("a sandbox");
    let network = network_of(&key(&cut));
    fake.disconnect(&network, PROXY).await.expect("it left");
    backend.destroy(&made).await.expect("it is gone");
    assert!(!fake.state().networks.contains_key(&network));
    assert_eq!(fake.open_ids().len(), 2);
}

#[tokio::test]
async fn a_network_that_is_gone_does_not_keep_the_proxy_from_its_start() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let (first, second) = (with_way_out(&config), with_way_out(&config));
    backend.create(&first).await.expect("a sandbox");
    backend.create(&second).await.expect("a sandbox");
    let network = network_of(&key(&first));
    fake.state().networks.remove(&network);
    let ended = |info: &mut ContainerInfo| info.status = ContainerStatus::Exited;
    fake.change(PROXY, ended).expect("the proxy");
    backend.create(&with_way_out(&config)).await.expect("one");
    assert!(fake.proxy_at(&first).is_none());
    assert!(fake.proxy_at(&second).is_some());
    assert_eq!(fake.open_ids().len(), 2);
}

#[tokio::test]
async fn the_same_create_again_opens_the_way_out_again() {
    let (fake, config) = proxied();
    let spec = with_way_out(&config);
    let made = open(&fake, &config).await.create(&spec).await;
    made.expect("a sandbox");
    // The proxy was lost with its list while no platformd ran.
    fake.remove_container(PROXY).await.expect("it is gone");
    let again = open(&fake, &config).await.create(&spec).await;
    again.expect("the sandbox");
    assert_eq!(fake.open_ids(), [key(&spec)]);
}

#[tokio::test]
async fn a_lost_list_is_written_above_what_the_proxy_applied() {
    let (fake, config) = proxied();
    let spec = with_way_out(&config);
    let made = open(&fake, &config).await.create(&spec).await;
    made.expect("a sandbox");
    // The file is gone, and the proxy still runs with what it read from it.
    let applied = {
        let mut state = fake.state();
        state.proxy.wanted = None;
        state.proxy.applied.version
    };
    let again = open(&fake, &config).await.create(&spec).await;
    again.expect("the sandbox");
    assert_eq!(fake.open_ids(), [key(&spec)]);
    assert!(fake.state().proxy.applied.version > applied);
}

#[tokio::test]
async fn what_the_proxy_cannot_do_is_refused() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    for (name, port, part) in [
        ("other", 15_002, "used twice"),
        ("other", 3_128, "used twice"),
        ("krishiv-proxy", 99, "the egress proxy's"),
    ] {
        let mut spec = with_way_out(&config);
        spec.in_cell_endpoints.push(InCellEndpoint {
            name: name.to_owned(),
            host: "10.0.0.1".to_owned(),
            port,
        });
        refused(backend.create(&spec).await, part);
    }
    assert!(fake.is_empty());
    fake.state().images.remove(&format!("proxy@{DIGEST}"));
    let spec = with_way_out(&config);
    refused(backend.create(&spec).await, "image is not on this machine");
    assert!(fake.is_empty(), "nothing half made is left");
}

#[tokio::test]
async fn the_proxy_of_another_install_is_not_used() {
    let (fake, config) = proxied();
    let backend = open(&fake, &config).await;
    let spec = with_way_out(&config);
    backend.create(&spec).await.expect("a sandbox");
    let mut other = self::config();
    other.proxy.clone_from(&config.proxy);
    let backend = open(&fake, &other).await;
    let got = backend.create(&with_way_out(&other)).await;
    refused(got, "belongs to another install");
    assert_eq!(fake.open_ids(), [key(&spec)]);
}

/// An engine and a config with a check of two ports, which prints `prints`.
fn walled(prints: &str) -> (Fake, DockerConfig) {
    let (fake, mut config) = proxied();
    config.wall_ports = vec![80, 5432];
    fake.state().dials = Some((0, prints.to_owned()));
    (fake, config)
}

const CLOSED: &str = "80=timeout 5432=unreachable\n";

fn checks(fake: &Fake) -> usize {
    fake.state()
        .created
        .iter()
        .filter(|spec| dials(spec))
        .count()
}

async fn separates(backend: &DockerSandboxes<Fake>) -> bool {
    let separates = backend.capabilities().await.separates_customer_code;
    assert_eq!(separates, backend.separation_limit().is_none());
    separates
}

#[tokio::test]
async fn a_machine_closed_to_sandboxes_separates_customer_code() {
    let (fake, config) = walled(CLOSED);
    let backend = open(&fake, &config).await;
    assert!(separates(&backend).await);
    assert!(fake.is_empty(), "the check leaves nothing");
    {
        let state = fake.state();
        let check = state.created.first().expect("the check");
        let gateway = Ipv4Addr::LOCALHOST.to_string();
        let agent = config.agent.display().to_string();
        assert_eq!(check.argv, [&agent, "dial", &gateway, "80", "5432"]);
        assert_eq!(check.network.as_ref(), Some(&check.name));
        assert!(state.internal.contains(&check.name), "no way out");
    }
    backend.create(&spec(&config)).await.expect("a sandbox");
}

#[tokio::test]
async fn without_ports_nothing_is_checked_and_nothing_claimed() {
    let (fake, mut config) = walled(CLOSED);
    config.wall_ports = Vec::new();
    let backend = open(&fake, &config).await;
    assert!(!separates(&backend).await);
    backend.create(&spec(&config)).await.expect("a sandbox");
    assert_eq!(checks(&fake), 0);
}

#[tokio::test]
async fn an_open_machine_gets_no_new_sandbox() {
    for (code, prints, part) in [
        (0, "80=timeout 5432=refused", "port 5432"),
        (0, "80=connected 5432=timeout", "port 80"),
        (0, "80=timeout", "unclear"),
        (3, CLOSED, "failed"),
    ] {
        let (fake, config) = walled(prints);
        fake.state().dials = Some((code, prints.to_owned()));
        let backend = open(&fake, &config).await;
        assert!(!separates(&backend).await, "{prints}");
        refused(backend.create(&spec(&config)).await, part);
        assert!(fake.is_empty(), "{prints}");
    }
}

#[tokio::test]
async fn a_check_that_cannot_be_made_closes_nothing_and_says_why() {
    let (fake, mut config) = walled(CLOSED);
    config.proxy = None;
    let backend = open(&fake, &config).await;
    assert!(!separates(&backend).await);
    refused(backend.create(&spec(&config)).await, "no egress proxy");

    let (fake, mut config) = walled(CLOSED);
    config.probe_image = None;
    let backend = open(&fake, &config).await;
    refused(backend.create(&spec(&config)).await, "no image is set");

    let (fake, config) = walled(CLOSED);
    fake.state().no_gateway = true;
    let backend = open(&fake, &config).await;
    refused(backend.create(&spec(&config)).await, "no gateway");
    assert!(fake.is_empty());

    let (fake, config) = walled(CLOSED);
    fake.state().pools_used_up = true;
    let backend = open(&fake, &config).await;
    let got = backend.create(&spec(&config)).await;
    assert!(
        matches!(got, Err(SandboxError::LimitReached { .. })),
        "{got:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_check_that_never_ends_is_given_up_and_leaves_nothing() {
    let (fake, config) = walled(CLOSED);
    fake.state().dials = None;
    let backend = open(&fake, &config).await;
    assert!(!separates(&backend).await);
    refused(backend.create(&spec(&config)).await, "no answer");
    assert!(fake.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_check_whose_container_cannot_be_removed_still_answers() {
    let (fake, config) = walled(CLOSED);
    fake.state().stuck = true;
    let backend = open(&fake, &config).await;
    assert!(separates(&backend).await);
}

#[tokio::test(start_paused = true)]
async fn sandboxes_made_together_share_a_check_and_later_ones_get_their_own() {
    let (fake, config) = walled(CLOSED);
    let backend = open(&fake, &config).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let (one, two) = (spec(&config), spec(&config));
    let (first, second) = tokio::join!(backend.create(&one), backend.create(&two));
    first.expect("a sandbox");
    second.expect("a sandbox");
    assert_eq!(checks(&fake), 2, "one at opening, one for both");

    // The firewall opens: what runs stays, and nothing new is made.
    fake.state().dials = Some((0, "80=connected 5432=timeout".to_owned()));
    tokio::time::sleep(Duration::from_secs(6)).await;
    backend.create(&one).await.expect("it runs already");
    assert_eq!(checks(&fake), 2, "no check for a sandbox that runs");
    refused(backend.create(&spec(&config)).await, "port 80");
    assert_eq!(checks(&fake), 3);
}

#[tokio::test(start_paused = true)]
async fn the_machine_is_checked_again_without_a_new_sandbox() {
    let (fake, config) = walled(CLOSED);
    let backend = open(&fake, &config).await;
    fake.state().dials = Some((0, "80=refused 5432=timeout".to_owned()));
    tokio::time::sleep(Duration::from_mins(16)).await;
    assert!(!separates(&backend).await);
}

#[tokio::test]
async fn opening_removes_the_old_network_of_a_check() {
    let (fake, config) = walled(CLOSED);
    let at = |age| Some(Timestamp::now() - SignedDuration::from_mins(age));
    for (name, age) in [("krishiv-sbx-probe-old", 60), ("krishiv-sbx-probe-new", 1)] {
        let network = NetworkInfo {
            name: name.to_owned(),
            gateway: None,
            labels: [(label::INSTALL.to_owned(), config.install.0.to_string())].into(),
            created_at: at(age),
        };
        fake.state().networks.insert(name.to_owned(), network);
    }
    open(&fake, &config).await;
    let left: Vec<_> = fake.state().networks.keys().cloned().collect();
    assert_eq!(left, ["krishiv-sbx-probe-new"]);
}
