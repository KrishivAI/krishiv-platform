// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `docker` backend against an in-memory Engine API: the conformance suite and the backend's own rules, on any
//! machine (no Docker needed).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Files, Scratch, Sleep, TestResult, fresh, spec, trust};
use jiff::Timestamp;
use krishiv_platform_compute_backend::{
    BackendError, BackendRef, ComputeBackend, EngineArtifact, InstallId, MemberId, ObservedState,
};
use krishiv_platform_compute_conformance::{Crash, lifecycle, survival};
use krishiv_platform_compute_docker::engine::{
    ContainerInfo, ContainerSpec, ContainerStatus, Created, Engine, EngineError, EngineSupport,
    Publish,
};
use krishiv_platform_compute_docker::{
    ADMIN_PORT, CONNECT_PORT, DockerBackend, DockerConfig, GROUPS_DIR, IDENTITY_DIR, Identity,
    PIDS_LIMIT, ReadyProbe, container_name, labels,
};
use uuid::Uuid;

struct Container {
    id: String,
    spec: ContainerSpec,
    status: ContainerStatus,
    pid: Option<i64>,
    exit_code: Option<i64>,
    finished_at: Option<Timestamp>,
    ports: BTreeMap<u16, SocketAddr>,
    /// A start of it failed on a taken host port: the next one runs it without a network, as a rootless engine does.
    no_network: bool,
    signals: Vec<String>,
}

#[derive(Default)]
struct State {
    containers: Vec<Container>,
    images: BTreeSet<String>,
    next: u16,
    /// Every call fails as if the socket were gone.
    down: bool,
    /// The engine inside ignores `SIGTERM`.
    ignores_term: bool,
    /// Not even `SIGKILL` ends it.
    unkillable: bool,
    /// The next create answers `409` although no container had the name, and leaves none.
    conflict_once: bool,
    /// The next create answers `409` because another `platformd` made the name meanwhile, with these labels.
    plant_on_create: Option<BTreeMap<String, String>>,
    /// Running containers have no published ports yet.
    no_ports: bool,
    /// What `/info` says the engine can hold.
    support: Option<EngineSupport>,
    /// The next create succeeds with this warning (a limit the engine discarded).
    warn_on_create: Option<String>,
    /// The next remove fails as if the socket went away, and removes nothing.
    remove_fails_once: bool,
    /// The next remove removes, then fails as if the answer was lost.
    remove_answer_lost_once: bool,
    /// Inspect calls so far.
    inspects: usize,
    /// The next this many starts fail as a rootless engine does when the host port it picked was taken.
    port_taken_starts: usize,
    /// Those failures answer a `4xx` (`EngineError::Refused`) instead of a `500`.
    port_taken_refused: bool,
    /// The next create fails before it makes anything.
    create_fails_once: bool,
    /// Start calls so far.
    starts: usize,
    /// The next create says it has entered (first), then waits to be let through (second) before it makes the
    /// container: a create in flight.
    create_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

const FULL: EngineSupport = EngineSupport {
    memory: true,
    cpu: true,
    pids: true,
    swap: true,
    rootless: false,
};

/// An in-memory engine; clones share one state.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

const IMAGE: &str = "krishiv@sha256:0000";

impl Fake {
    fn new() -> Self {
        let f = Self::default();
        f.with(|s| {
            s.images.insert(IMAGE.to_owned());
        });
        f
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut g = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut g)
    }

    fn check(&self) -> Result<(), EngineError> {
        if self.with(|s| s.down) {
            Err(EngineError::Unavailable("socket gone".into()))
        } else {
            Ok(())
        }
    }

    fn end(c: &mut Container, code: i64) {
        c.status = ContainerStatus::Exited;
        c.pid = None;
        c.ports.clear();
        c.exit_code = Some(code);
        c.finished_at = Some(Timestamp::now());
    }

    fn crash(&self, id: &str) {
        self.with(|s| {
            for c in s.containers.iter_mut().filter(|c| c.id == id) {
                Self::end(c, 137);
            }
        });
    }

    /// The member whose admin port is published at `port`, while it runs.
    fn member_at(&self, port: u16) -> Option<MemberId> {
        self.with(|s| {
            s.containers
                .iter()
                .find(|c| {
                    c.status == ContainerStatus::Running
                        && c.ports.get(&ADMIN_PORT).map(SocketAddr::port) == Some(port)
                })
                .and_then(|c| Uuid::parse_str(&c.spec.hostname).ok())
                .map(MemberId)
        })
    }

    fn signals(&self, id: &str) -> Vec<String> {
        self.with(|s| {
            s.containers
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.signals.clone())
                .unwrap_or_default()
        })
    }

    fn spec_of(&self, id: &str) -> Option<ContainerSpec> {
        self.with(|s| {
            s.containers
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.spec.clone())
        })
    }

    /// Put a container on the engine that no backend made.
    fn plant(&self, name: &str, labels: BTreeMap<String, String>) -> String {
        self.with(|s| {
            s.next += 1;
            let id = format!("planted{}", s.next);
            s.containers.push(Container {
                id: id.clone(),
                spec: ContainerSpec {
                    name: name.to_owned(),
                    hostname: String::new(),
                    image: IMAGE.to_owned(),
                    cmd: Vec::new(),
                    labels,
                    user: None,
                    memory_bytes: 1,
                    nano_cpus: 1,
                    pids_limit: None,
                    ports: Vec::new(),
                    binds: Vec::new(),
                },
                status: ContainerStatus::Created,
                pid: None,
                exit_code: None,
                finished_at: None,
                ports: BTreeMap::new(),
                no_network: false,
                signals: Vec::new(),
            });
            id
        })
    }
}

impl Engine for Fake {
    async fn support(&self) -> Result<EngineSupport, EngineError> {
        self.check()?;
        Ok(self.with(|s| s.support.unwrap_or(FULL)))
    }

    async fn image_present(&self, image: &str) -> Result<bool, EngineError> {
        self.check()?;
        Ok(self.with(|s| s.images.contains(image)))
    }

    async fn create(&self, spec: &ContainerSpec) -> Result<Created, EngineError> {
        self.check()?;
        if let Some((entered, open)) = self.with(|s| s.create_gate.take()) {
            entered.notify_one();
            open.notified().await;
        }
        if let Some(labels) = self.with(|s| s.plant_on_create.take()) {
            self.plant(&spec.name, labels);
            return Err(EngineError::Conflict("name taken".into()));
        }
        self.with(|s| {
            if std::mem::take(&mut s.conflict_once) {
                return Err(EngineError::Conflict("name taken".into()));
            }
            if std::mem::take(&mut s.create_fails_once) {
                return Err(EngineError::Unavailable("socket gone".into()));
            }
            if s.containers.iter().any(|c| c.spec.name == spec.name) {
                return Err(EngineError::Conflict("name taken".into()));
            }
            if !s.images.contains(&spec.image) {
                return Err(EngineError::NotFound(format!(
                    "no such image {}",
                    spec.image
                )));
            }
            s.next += 1;
            let id = format!("c{:04}", s.next);
            s.containers.push(Container {
                id: id.clone(),
                spec: spec.clone(),
                status: ContainerStatus::Created,
                pid: None,
                exit_code: None,
                finished_at: None,
                ports: BTreeMap::new(),
                no_network: false,
                signals: Vec::new(),
            });
            Ok(Created {
                id,
                warnings: s.warn_on_create.take().into_iter().collect(),
            })
        })
    }

    async fn inspect(&self, container: &str) -> Result<Option<ContainerInfo>, EngineError> {
        self.check()?;
        Ok(self.with(|s| {
            s.inspects += 1;
            let no_ports = s.no_ports;
            s.containers
                .iter()
                .find(|c| c.id == container || c.spec.name == container)
                .map(|c| ContainerInfo {
                    id: c.id.clone(),
                    labels: c.spec.labels.clone(),
                    status: c.status.clone(),
                    pid: c.pid,
                    exit_code: c.exit_code,
                    finished_at: c.finished_at,
                    ports: if no_ports {
                        BTreeMap::new()
                    } else {
                        c.ports.clone()
                    },
                })
        }))
    }

    async fn start(&self, container: &str) -> Result<(), EngineError> {
        self.check()?;
        self.with(|s| {
            s.starts += 1;
            if s.port_taken_starts > 0 {
                s.port_taken_starts -= 1;
                s.next += 2;
                if let Some(c) = s.containers.iter_mut().find(|c| c.id == container) {
                    c.no_network = true;
                }
                let reason = "driver failed programming external connectivity: (RootlessKit \
                     PortManager.AddPort(): listen tcp4 127.0.0.1:32872: bind: address already in use)";
                return Err(if s.port_taken_refused {
                    EngineError::Refused(format!("400: {reason}"))
                } else {
                    EngineError::Unavailable(format!("500: {reason}"))
                });
            }
            s.next += 2;
            let base = 40_000 + s.next;
            let c = s
                .containers
                .iter_mut()
                .find(|c| c.id == container)
                .ok_or_else(|| EngineError::NotFound(container.to_owned()))?;
            if c.status != ContainerStatus::Running {
                c.status = ContainerStatus::Running;
                c.pid = Some(i64::from(base));
                c.exit_code = None;
                c.finished_at = None;
                let published = if c.no_network { &[][..] } else { &c.spec.ports };
                for (i, p) in published.iter().enumerate() {
                    let host = base + u16::try_from(i).unwrap_or(0);
                    c.ports.insert(
                        p.port,
                        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host),
                    );
                }
            }
            Ok(())
        })
    }

    async fn kill(&self, container: &str, signal: &str) -> Result<(), EngineError> {
        self.check()?;
        self.with(|s| {
            let (ignores_term, unkillable) = (s.ignores_term, s.unkillable);
            let c = s
                .containers
                .iter_mut()
                .find(|c| c.id == container)
                .ok_or_else(|| EngineError::NotFound(container.to_owned()))?;
            if c.status != ContainerStatus::Running {
                return Err(EngineError::Conflict("not running".into()));
            }
            c.signals.push(signal.to_owned());
            match signal {
                "SIGTERM" if !ignores_term => Self::end(c, 143),
                "SIGKILL" if !unkillable => Self::end(c, 137),
                _ => {}
            }
            Ok(())
        })
    }

    async fn remove(&self, container: &str) -> Result<(), EngineError> {
        self.check()?;
        if self.with(|s| std::mem::take(&mut s.remove_fails_once)) {
            return Err(EngineError::Unavailable("socket gone mid-remove".into()));
        }
        self.with(|s| s.containers.retain(|c| c.id != container));
        if self.with(|s| std::mem::take(&mut s.remove_answer_lost_once)) {
            return Err(EngineError::Unavailable(
                "answer lost after the remove".into(),
            ));
        }
        Ok(())
    }

    async fn list(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<(String, BTreeMap<String, String>)>, EngineError> {
        self.check()?;
        Ok(self.with(|s| {
            s.containers
                .iter()
                .filter(|c| c.spec.labels.get(key).map(String::as_str) == Some(value))
                .map(|c| (c.id.clone(), c.spec.labels.clone()))
                .collect()
        }))
    }
}

/// The engine answers its identity report once its ports are published; `silent` makes every member unready.
#[derive(Clone)]
struct Probe {
    fake: Fake,
    silent: Arc<Mutex<bool>>,
}

impl ReadyProbe for Probe {
    async fn probe(&self, admin: SocketAddr) -> Option<Identity> {
        if self.silent.lock().map(|g| *g).unwrap_or(true) {
            return None;
        }
        let member = self.fake.member_at(admin.port())?;
        Some(Identity {
            member: Some(member),
        })
    }
}

struct Kill(Fake);

impl Crash for Kill {
    async fn crash(&self, r: &BackendRef) {
        if let Some(id) = r.get("container").and_then(serde_json::Value::as_str) {
            self.0.crash(id);
        }
    }
}

type Backend = DockerBackend<Fake, Probe>;

fn config(scratch: &Scratch) -> DockerConfig {
    DockerConfig {
        root: scratch.0.join("computes"),
        publish_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        advertised_host: Some("krishiv.example".into()),
        user: Some("1000:1000".into()),
    }
}

async fn backend(
    scratch: &Scratch,
    install: InstallId,
    fake: &Fake,
) -> Result<Backend, BackendError> {
    backend_with(config(scratch), install, fake).await
}

async fn backend_with(
    config: DockerConfig,
    install: InstallId,
    fake: &Fake,
) -> Result<Backend, BackendError> {
    let probe = Probe {
        fake: fake.clone(),
        silent: Arc::new(Mutex::new(false)),
    };
    DockerBackend::new(config, install, fake.clone(), probe).await
}

fn container_of(r: &BackendRef) -> String {
    r.get("container")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn docker_passes_the_lifecycle_on_a_fake_engine() -> TestResult {
    lifecycle_on(&Fake::new()).await
}

// Four clashes: the first start gives up after three, the next one makes the container a last time. The reference
// `create` gave and the one `list` gives then differ, and both name the member.
#[tokio::test]
async fn docker_passes_the_lifecycle_after_host_port_clashes() -> TestResult {
    let fake = Fake::new();
    fake.with(|s| s.port_taken_starts = 4);
    lifecycle_on(&fake).await?;
    assert_eq!(fake.with(|s| s.port_taken_starts), 0);
    Ok(())
}

async fn lifecycle_on(fake: &Fake) -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let b = backend(&scratch, install, fake).await?;
    let s = spec(IMAGE);
    let caps = lifecycle(
        &b,
        &install,
        &s,
        &trust("two"),
        Duration::from_secs(5),
        &Sleep(Duration::from_millis(5)),
        100,
        &Files(&b),
    )
    .await?;
    assert!(
        caps.survives_platformd_restart && caps.limits_enforced && caps.separates_customer_code
    );
    assert_eq!(b.kind(), "docker");
    Ok(())
}

#[tokio::test]
async fn docker_passes_the_survival_steps_on_a_fake_engine() -> TestResult {
    survival_on(&Fake::new()).await
}

#[tokio::test]
async fn docker_passes_the_survival_steps_after_host_port_clashes() -> TestResult {
    let fake = Fake::new();
    fake.with(|s| s.port_taken_starts = 4);
    survival_on(&fake).await?;
    assert_eq!(fake.with(|s| s.port_taken_starts), 0);
    Ok(())
}

async fn survival_on(fake: &Fake) -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let first = backend(&scratch, install, fake).await?;
    let next = backend(&scratch, install, fake).await?;
    survival(
        first,
        move || next,
        &install,
        &spec(IMAGE),
        &spec(IMAGE),
        Duration::from_secs(5),
        &Sleep(Duration::from_millis(5)),
        100,
        &Kill(fake.clone()),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_container_has_the_labels_limits_ports_mount_and_command() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake)
        .await?
        .with_compute_internal("http://host.docker.internal:7443");
    let mut s = spec(IMAGE);
    s.engine_config
        .push(("krishiv.server.tls.keyFile".into(), "/elsewhere".into()));
    s.engine_config
        .push(("krishiv.auth.clientCa".into(), "file:<client-ca>".into()));
    s.engine_config.push((
        "krishiv.catalog.samples.token".into(),
        "file:<member-token>".into(),
    ));
    s.engine_config.push((
        "krishiv.catalog.samples.uri".into(),
        "<compute-internal-url>/internal/compute/v1/iceberg".into(),
    ));
    let r = b.create(&s).await?;
    let c = fake.spec_of(&container_of(&r)).ok_or("no container")?;
    let m = s.member_id.0.to_string();
    assert_eq!(c.name, container_name(s.member_id));
    assert_eq!(c.hostname, m);
    assert_eq!(c.image, IMAGE);
    assert_eq!(c.user.as_deref(), Some("1000:1000"));
    assert_eq!(c.memory_bytes, 128 << 20);
    assert_eq!(c.nano_cpus, 500_000_000);
    assert_eq!(
        c.ports,
        vec![
            Publish {
                port: CONNECT_PORT,
                host_ip: "127.0.0.1".into()
            },
            Publish {
                port: ADMIN_PORT,
                host_ip: "127.0.0.1".into()
            },
        ]
    );
    assert_eq!(c.pids_limit, Some(PIDS_LIMIT));
    let want = BTreeMap::from([
        (labels::INSTALL.to_owned(), install.0.to_string()),
        (labels::ORG.to_owned(), s.org_id.to_string()),
        (labels::WORKSPACE.to_owned(), s.workspace_id.to_string()),
        (labels::COMPUTE.to_owned(), s.compute_id.to_string()),
        (labels::MEMBER.to_owned(), m.clone()),
    ]);
    assert_eq!(c.labels, want);
    let identity = b.dir(s.member_id).join("identity");
    assert_eq!(c.binds.len(), 1);
    assert_eq!(c.binds[0].source, identity.display().to_string());
    assert_eq!(c.binds[0].target, IDENTITY_DIR);
    assert!(c.binds[0].read_only);
    assert_eq!(
        c.cmd,
        vec![
            "server".to_owned(),
            "--host".into(),
            "0.0.0.0".into(),
            "--port".into(),
            ADMIN_PORT.to_string(),
            "--connect-port".into(),
            CONNECT_PORT.to_string(),
            "--conf".into(),
            format!("krishiv.server.tls.certFile={IDENTITY_DIR}/cert.pem"),
            "--conf".into(),
            format!("krishiv.server.tls.keyFile={IDENTITY_DIR}/key.pem"),
            "--conf".into(),
            "krishiv.server.shutdownTimeout=285s".into(),
            "--conf".into(),
            "krishiv.sql.shuffle.partitions=8".into(),
            "--conf".into(),
            format!("krishiv.auth.clientCa=file:{IDENTITY_DIR}/client-ca.pem"),
            "--conf".into(),
            format!("krishiv.catalog.samples.token=file:{IDENTITY_DIR}/token"),
            "--conf".into(),
            "krishiv.catalog.samples.uri=http://host.docker.internal:7443/internal/compute/v1/iceberg"
                .into(),
        ]
    );
    assert_eq!(fs::read_to_string(identity.join("key.pem"))?, "KEY one");
    assert_eq!(
        fs::read_to_string(identity.join("client-ca.pem"))?,
        "CA one"
    );
    assert_eq!(
        fs::metadata(identity.join("key.pem"))?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::metadata(&identity)?.permissions().mode() & 0o777, 0o700);
    Ok(())
}

#[tokio::test]
async fn running_members_have_client_and_internal_addresses_and_a_kept_ready_time() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    assert_eq!(b.observe(&r).await?.state, ObservedState::Created);
    b.start(&r).await?;
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Running);
    let addr: SocketAddr = seen.address.clone().ok_or("no address")?.parse()?;
    assert!(addr.ip().is_loopback());
    assert_eq!(
        seen.client_endpoints.spark_connect,
        Some(format!("krishiv.example:{}", addr.port()))
    );
    assert_eq!(seen.client_endpoints.flight_sql, None);
    let ready = seen.ready_at.ok_or("no ready time")?;
    // A new `platformd` reads the same ready time.
    let again = backend(&scratch, install, &fake).await?;
    assert_eq!(again.observe(&r).await?.ready_at, Some(ready));
    Ok(())
}

#[tokio::test]
async fn a_member_without_ports_or_an_answer_is_starting() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let silent = Arc::new(Mutex::new(true));
    let probe = Probe {
        fake: fake.clone(),
        silent: Arc::clone(&silent),
    };
    let b = DockerBackend::new(config(&scratch), install, fake.clone(), probe).await?;
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Starting);
    assert_eq!(seen.ready_at, None);
    assert!(seen.address.is_some());
    fake.with(|s| s.no_ports = true);
    if let Ok(mut g) = silent.lock() {
        *g = false;
    }
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Starting);
    assert_eq!(seen.address, None);
    Ok(())
}

#[tokio::test]
async fn create_answers_with_an_existing_container_and_refuses_a_foreign_one() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);

    // Another `platformd` made it between our look and our create.
    let ours = BTreeMap::from([
        (labels::INSTALL.to_owned(), install.0.to_string()),
        (labels::MEMBER.to_owned(), s.member_id.0.to_string()),
    ]);
    fake.with(|st| st.plant_on_create = Some(ours));
    let r = b.create(&s).await?;
    assert!(container_of(&r).starts_with("planted"), "{r:?}");
    assert_eq!(b.create(&s).await?, r);

    // The same race by another install.
    let raced = spec(IMAGE);
    fake.with(|st| {
        st.plant_on_create = Some(BTreeMap::from([
            (labels::INSTALL.to_owned(), fresh().to_string()),
            (labels::MEMBER.to_owned(), raced.member_id.0.to_string()),
        ]));
    });
    assert!(matches!(
        b.create(&raced).await,
        Err(BackendError::ForeignRef { .. })
    ));

    // Another install's container under the member's name.
    let other = spec(IMAGE);
    fake.plant(
        &container_name(other.member_id),
        BTreeMap::from([
            (labels::INSTALL.to_owned(), fresh().to_string()),
            (labels::MEMBER.to_owned(), other.member_id.0.to_string()),
        ]),
    );
    assert!(matches!(
        b.create(&other).await,
        Err(BackendError::ForeignRef { .. })
    ));
    // Our install, another member's labels.
    let third = spec(IMAGE);
    fake.plant(
        &container_name(third.member_id),
        BTreeMap::from([
            (labels::INSTALL.to_owned(), install.0.to_string()),
            (labels::MEMBER.to_owned(), fresh().to_string()),
        ]),
    );
    assert!(matches!(
        b.create(&third).await,
        Err(BackendError::ForeignRef { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn a_raced_name_that_is_free_again_is_retried() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    fake.with(|s| s.conflict_once = true);
    let s = spec(IMAGE);
    let first = b.create(&s).await;
    assert!(matches!(&first, Err(e) if e.is_retryable()), "{first:?}");
    b.create(&s).await?;
    Ok(())
}

#[tokio::test]
async fn a_member_gets_a_writable_group_file_its_spec_cannot_move() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let setting = "krishiv.workload.resourceGroups.file";
    let mut s = spec(IMAGE);
    s.resource_groups = Some("{\"rootGroups\":[]}".into());
    s.engine_config.push((setting.into(), "/elsewhere".into()));
    let groups = b.dir(s.member_id).join("groups");
    let r = b.create(&s).await?;

    let file = groups.join("resource-groups.json");
    assert_eq!(fs::read_to_string(&file)?, "{\"rootGroups\":[]}");
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o7777, 0o600);
    assert_eq!(fs::metadata(&groups)?.permissions().mode() & 0o7777, 0o700);
    assert_eq!(fs::read_dir(&groups)?.count(), 1, "no temporary file left");
    let c = fake.spec_of(&container_of(&r)).ok_or("no container")?;
    assert_eq!(c.binds.len(), 2);
    assert!(
        c.binds[0].read_only,
        "the identity directory stays read-only"
    );
    assert_eq!(c.binds[1].source, groups.display().to_string());
    assert_eq!(c.binds[1].target, GROUPS_DIR);
    assert!(!c.binds[1].read_only);
    let set: Vec<&String> = c.cmd.iter().filter(|a| a.starts_with(setting)).collect();
    assert_eq!(
        set,
        [&format!("{setting}={GROUPS_DIR}/resource-groups.json")]
    );

    // What the member wrote there goes with it, also a directory it locked.
    fs::create_dir(groups.join("locked"))?;
    fs::write(groups.join("locked/f"), "x")?;
    fs::set_permissions(groups.join("locked"), fs::Permissions::from_mode(0o0))?;
    fs::set_permissions(&groups, fs::Permissions::from_mode(0o0))?;
    b.delete(&r).await?;
    assert!(!b.dir(s.member_id).exists());

    // Without a document the member has no such mount, and the spec's own setting stays.
    let mut s = spec(IMAGE);
    s.engine_config.push((setting.into(), "/elsewhere".into()));
    let r = b.create(&s).await?;
    let c = fake.spec_of(&container_of(&r)).ok_or("no container")?;
    assert_eq!(c.binds.len(), 1);
    assert!(c.cmd.contains(&format!("{setting}=/elsewhere")));
    assert!(!b.dir(s.member_id).join("groups").exists());
    Ok(())
}

#[tokio::test]
async fn validate_refuses_what_cannot_run() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    b.validate(&spec(IMAGE)).await?;
    let invalid = |r: Result<(), BackendError>| matches!(r, Err(BackendError::Invalid { .. }));

    let mut s = spec("missing@sha256:1");
    assert!(invalid(b.validate(&s).await));
    s = spec(IMAGE);
    s.engine = EngineArtifact::Binary("/usr/bin/krishiv".into());
    assert!(invalid(b.validate(&s).await));
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Invalid { .. })
    ));
    s = spec(IMAGE);
    s.size.memory_bytes = 1 << 20;
    assert!(invalid(b.validate(&s).await));
    s = spec(IMAGE);
    s.size.memory_bytes = u64::MAX;
    assert!(invalid(b.validate(&s).await));
    s = spec(IMAGE);
    s.size.cpu_millis = 0;
    assert!(invalid(b.validate(&s).await));
    for key in ["", "a=b", "a b"] {
        s = spec(IMAGE);
        s.engine_config = vec![(key.to_owned(), "v".into())];
        assert!(invalid(b.validate(&s).await), "{key:?}");
    }
    // `<client-ca>` named with no client trust anchor.
    s = spec(IMAGE);
    s.trust.client_ca_pem = String::new();
    s.engine_config = vec![("krishiv.auth.clientCa".into(), "file:<client-ca>".into())];
    assert!(invalid(b.validate(&s).await));
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Invalid { .. })
    ));
    // `<compute-internal-url>` named with no compute-internal address given to the backend (J6-E4).
    s = spec(IMAGE);
    s.engine_config = vec![(
        "krishiv.catalog.samples.uri".into(),
        "<compute-internal-url>/internal/compute/v1/iceberg".into(),
    )];
    for refused in [b.validate(&s).await.err(), b.create(&s).await.err()] {
        assert!(
            matches!(&refused, Some(BackendError::Invalid { reason }) if reason.contains("krishiv.catalog.samples.uri")),
            "{refused:?}"
        );
    }
    // An image that went away between validate and create.
    s = spec("gone@sha256:2");
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Invalid { .. })
    ));
    fake.with(|st| st.down = true);
    assert!(matches!(
        b.validate(&spec(IMAGE)).await,
        Err(BackendError::Unavailable { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn a_start_whose_host_port_was_taken_is_tried_again() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    fake.with(|s| s.port_taken_starts = 2);
    b.start(&r).await?;
    assert_eq!(fake.with(|s| s.starts), 3);
    // Each try had a container of its own: the same one started again would run without its ports.
    assert_eq!(fake.with(|s| s.containers.len()), 1);
    let seen = b.observe(&r).await?;
    assert!(
        !matches!(seen.state, ObservedState::Exited { .. }),
        "{:?}",
        seen.state
    );
    // The member is reached at the port the last container got, by the reference `create` gave.
    assert_eq!(seen.state, ObservedState::Running);
    let port = fake
        .with(|s| s.containers[0].ports.get(&CONNECT_PORT).copied())
        .ok_or("no port")?;
    assert_eq!(seen.address, Some(port.to_string()));
    // The stored reference still names the member for every later call.
    b.update_trust(&r, &trust("two")).await?;
    b.stop(&r, Duration::from_secs(1)).await?;
    b.delete(&r).await?;
    assert_eq!(fake.with(|s| s.containers.len()), 0);
    assert!(!b.dir(spec_member(&r)?).exists());
    Ok(())
}

/// The member a reference names.
fn spec_member(r: &BackendRef) -> Result<MemberId, Box<dyn std::error::Error>> {
    let m = r
        .get("member")
        .and_then(serde_json::Value::as_str)
        .ok_or("no member")?;
    Ok(MemberId(Uuid::parse_str(m)?))
}

// Every way a start can end between the clash and the new container: the next start, also another `platformd`'s,
// never starts the old container again.
#[tokio::test]
async fn a_start_after_a_clash_cut_short_makes_the_container_again() -> TestResult {
    for cut in ["remove fails", "remove answer lost", "create fails"] {
        let scratch = Scratch::new()?;
        let fake = Fake::new();
        let install = InstallId(fresh());
        let b = backend(&scratch, install, &fake).await?;
        let r = b.create(&spec(IMAGE)).await?;
        fake.with(|s| {
            s.port_taken_starts = 1;
            match cut {
                "remove fails" => s.remove_fails_once = true,
                "remove answer lost" => s.remove_answer_lost_once = true,
                _ => s.create_fails_once = true,
            }
        });
        let e = b.start(&r).await;
        assert!(matches!(&e, Err(e) if e.is_retryable()), "{cut}: {e:?}");
        let again = backend(&scratch, install, &fake).await?;
        again.start(&r).await?;
        let seen = again.observe(&r).await?;
        assert_eq!(seen.state, ObservedState::Running, "{cut}");
        assert!(seen.address.is_some(), "{cut}");
    }
    Ok(())
}

#[tokio::test]
async fn a_started_member_whose_container_is_gone_is_not_made_again() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    fake.with(|s| s.containers.clear());
    let e = b.start(&r).await;
    assert!(matches!(e, Err(BackendError::NotFound(_))), "{e:?}");
    assert_eq!(fake.with(|s| s.containers.len()), 0);
    Ok(())
}

// A `platformd` that ended between the engine's start and the spec's removal leaves the spec; whoever sees that the
// member ran removes it, so the member is not made again either.
#[tokio::test]
async fn a_member_seen_running_or_ended_is_not_made_again_after_a_crash() -> TestResult {
    for ended in [false, true] {
        let scratch = Scratch::new()?;
        let fake = Fake::new();
        let b = backend(&scratch, InstallId(fresh()), &fake).await?;
        let r = b.create(&spec(IMAGE)).await?;
        let file = b.dir(spec_member(&r)?).join("container.json");
        let kept = fs::read(&file)?;
        b.start(&r).await?;
        if ended {
            b.stop(&r, Duration::ZERO).await?;
        }
        fs::write(&file, &kept)?;
        let seen = b.observe(&r).await?.state;
        assert_eq!(
            matches!(seen, ObservedState::Exited { .. }),
            ended,
            "{seen:?}"
        );
        fake.with(|s| s.containers.clear());
        let e = b.start(&r).await;
        assert!(matches!(e, Err(BackendError::NotFound(_))), "{e:?}");
        assert_eq!(fake.with(|s| s.containers.len()), 0);
        assert!(!file.exists(), "ended: {ended}");
    }
    Ok(())
}

// An observer beside a start that makes the container again reads a container that never ran: the spec stays, so a
// start cut short there still makes it again.
#[tokio::test]
async fn a_member_seen_before_it_ever_ran_keeps_its_spec() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    let file = b.dir(spec_member(&r)?).join("container.json");
    fake.with(|s| s.port_taken_starts = 3);
    let e = b.start(&r).await;
    assert!(matches!(e, Err(BackendError::Unavailable { .. })), "{e:?}");
    assert_eq!(b.observe(&r).await?.state, ObservedState::Created);
    b.signal_stop(&r).await?;
    assert!(file.exists());
    fake.with(|s| s.containers.clear());
    b.start(&r).await?;
    assert_eq!(fake.with(|s| s.containers.len()), 1);
    assert!(!file.exists());
    Ok(())
}

// A container made again is held to the same rule as the first: one the engine took with warnings never runs.
#[tokio::test]
async fn a_warning_on_the_container_made_again_refuses_the_member() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    fake.with(|s| {
        s.port_taken_starts = 1;
        s.warn_on_create = Some("Limitation discarded.".into());
    });
    let e = b.start(&r).await;
    assert!(
        matches!(&e, Err(BackendError::Invalid { reason }) if reason.starts_with("engine_warning")),
        "{e:?}"
    );
    assert_eq!(fake.with(|s| s.containers.len()), 0);
    Ok(())
}

// A container of a `platformd` that kept no spec: its first start runs, a clash ends the member, never the fault.
#[tokio::test]
async fn a_clash_without_the_kept_spec_ends_the_member() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    fs::remove_file(b.dir(spec_member(&r)?).join("container.json"))?;
    fake.with(|s| s.port_taken_starts = 1);
    for _ in 0..2 {
        let e = b.start(&r).await;
        assert!(matches!(&e, Err(e) if !e.is_retryable()), "{e:?}");
    }
    assert_eq!(fake.with(|s| s.starts), 1);
    Ok(())
}

#[tokio::test]
async fn a_host_port_refused_as_taken_on_every_try_is_retryable() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    fake.with(|s| {
        s.port_taken_starts = 3;
        s.port_taken_refused = true;
    });
    let e = b.start(&r).await;
    assert!(
        matches!(&e, Err(e @ BackendError::Unavailable { .. }) if e.is_retryable()),
        "{e:?}"
    );
    assert_eq!(fake.with(|s| s.starts), 3);
    b.start(&r).await?;
    Ok(())
}

#[tokio::test]
async fn a_host_port_taken_on_every_try_is_retryable_and_the_member_starts_later() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    fake.with(|s| s.port_taken_starts = 3);
    let e = b.start(&r).await;
    assert!(matches!(&e, Err(e) if e.is_retryable()), "{e:?}");
    assert_eq!(fake.with(|s| s.starts), 3);
    b.start(&r).await?;
    assert_eq!(fake.with(|s| s.starts), 4);
    Ok(())
}

#[tokio::test]
async fn an_ended_member_is_never_started_again() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    fake.crash(&container_of(&r));
    assert_eq!(
        b.start(&r).await,
        Err(BackendError::Invalid {
            reason: "member_ended".into()
        })
    );
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Exited { code: Some(137) });
    assert!(seen.finished_at.is_some());
    // Signals to an ended member do nothing and succeed.
    b.signal_stop(&r).await?;
    b.update_trust(&r, &trust("three")).await?;
    assert!(fake.signals(&container_of(&r)).is_empty());
    Ok(())
}

#[tokio::test]
async fn stop_drains_then_kills_and_reports_a_container_that_will_not_end() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;

    // A drain the engine obeys: TERM only.
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    b.signal_stop(&r).await?;
    assert_eq!(fake.signals(&container_of(&r)), vec!["SIGTERM"]);

    // A drain the engine ignores: TERM, then KILL at the grace's end.
    fake.with(|s| s.ignores_term = true);
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    b.stop(&r, Duration::from_millis(150)).await?;
    assert_eq!(fake.signals(&container_of(&r)), vec!["SIGTERM", "SIGKILL"]);

    // A grace of zero kills at once.
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    b.stop(&r, Duration::ZERO).await?;
    assert_eq!(fake.signals(&container_of(&r)), vec!["SIGKILL"]);

    // Stop and signal of a created member: nothing to end.
    let r = b.create(&spec(IMAGE)).await?;
    b.stop(&r, Duration::ZERO).await?;
    b.signal_stop(&r).await?;
    assert!(fake.signals(&container_of(&r)).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_container_that_outlives_sigkill_is_reported() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    fake.with(|s| s.unkillable = true);
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    let e = b.stop(&r, Duration::ZERO).await;
    assert!(matches!(&e, Err(e) if e.is_retryable()), "{e:?}");
    Ok(())
}

#[tokio::test]
async fn trust_rotation_rewrites_the_files_and_signals_a_running_member_only() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    b.update_trust(&r, &trust("two")).await?;
    let key = b.dir(s.member_id).join("identity").join("key.pem");
    assert_eq!(fs::read_to_string(&key)?, "KEY two");
    assert!(fake.signals(&container_of(&r)).is_empty());
    b.start(&r).await?;
    b.update_trust(&r, &trust("three")).await?;
    assert_eq!(fs::read_to_string(&key)?, "KEY three");
    assert_eq!(fake.signals(&container_of(&r)), vec!["SIGHUP"]);
    // The token alone: its file only, and no signal.
    let token = b.dir(s.member_id).join("identity").join("token");
    b.renew_token(&r, &trust("four").member_token).await?;
    assert_eq!(fs::read_to_string(&token)?, "TOKEN four");
    assert_eq!(fs::read_to_string(&key)?, "KEY three");
    assert_eq!(fake.signals(&container_of(&r)), vec!["SIGHUP"]);
    Ok(())
}

#[tokio::test]
async fn delete_removes_the_container_and_directory_and_absent_members_are_not_found() -> TestResult
{
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    b.start(&r).await?;
    b.delete(&r).await?;
    assert!(!b.dir(s.member_id).exists());
    assert!(b.list(&install).await?.is_empty());
    assert_eq!(b.observe(&r).await?.state, ObservedState::Absent);
    let nf = |e: Result<(), BackendError>| e == Err(BackendError::NotFound(s.member_id));
    assert!(nf(b.start(&r).await));
    assert!(nf(b.signal_stop(&r).await));
    assert!(nf(b.stop(&r, Duration::ZERO).await));
    assert!(nf(b.update_trust(&r, &trust("x")).await));
    assert!(nf(b.renew_token(&r, &trust("x").member_token).await));
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn delete_member_during_a_create_in_flight_waits_for_it_and_removes_its_container()
-> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    let (entered, open) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    fake.with(|st| st.create_gate = Some((entered.clone(), open.clone())));
    // The create holds the member's lock inside its engine call when `delete_member` is first polled; nothing
    // has made the container yet.
    let (created, deleted) = tokio::join!(b.create(&s), async {
        entered.notified().await;
        let deleting = b.delete_member(&s.member_id);
        open.notify_one();
        deleting.await
    });
    created?;
    deleted?;
    assert!(
        fake.inspect(&container_name(s.member_id)).await?.is_none(),
        "the container made under the lock outlived delete_member"
    );
    assert!(b.list(&install).await?.is_empty());
    assert!(!b.dir(s.member_id).exists());
    Ok(())
}

#[tokio::test]
async fn list_names_only_the_install_s_labelled_members() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    fake.plant(
        "no-member-label",
        BTreeMap::from([(labels::INSTALL.to_owned(), install.0.to_string())]),
    );
    fake.plant(
        "bad-member-label",
        BTreeMap::from([
            (labels::INSTALL.to_owned(), install.0.to_string()),
            (labels::MEMBER.to_owned(), "x".to_owned()),
        ]),
    );
    fake.plant(
        "other-install",
        BTreeMap::from([
            (labels::INSTALL.to_owned(), fresh().to_string()),
            (labels::MEMBER.to_owned(), fresh().to_string()),
        ]),
    );
    assert_eq!(b.list(&install).await?, vec![(s.member_id, r)]);
    fake.with(|st| st.down = true);
    assert!(matches!(
        b.list(&install).await,
        Err(BackendError::Unavailable { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn a_reference_to_another_install_s_container_is_foreign() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let mine = backend(&scratch, InstallId(fresh()), &fake).await?;
    let theirs = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = theirs.create(&spec(IMAGE)).await?;
    for e in [
        mine.observe(&r).await.map(|_| ()),
        mine.start(&r).await,
        mine.delete(&r).await,
    ] {
        assert!(matches!(e, Err(BackendError::ForeignRef { .. })), "{e:?}");
    }
    Ok(())
}

#[tokio::test]
async fn an_engine_that_is_gone_is_retried() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    fake.with(|st| st.down = true);
    for e in [
        b.create(&s).await.map(|_| ()),
        b.start(&r).await,
        b.observe(&r).await.map(|_| ()),
        b.delete(&r).await,
    ] {
        assert!(matches!(&e, Err(e) if e.is_retryable()), "{e:?}");
    }
    Ok(())
}

#[tokio::test]
async fn the_root_must_be_absolute_and_a_named_host_not_empty() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let relative = DockerConfig {
        root: "relative/computes".into(),
        ..config(&scratch)
    };
    let empty = DockerConfig {
        advertised_host: Some(String::new()),
        ..config(&scratch)
    };
    for c in [relative, empty] {
        assert!(matches!(
            backend_with(c, InstallId(Uuid::nil()), &fake).await,
            Err(BackendError::Invalid { .. })
        ));
    }
    Ok(())
}

// Fable bf115bf finding 1: the limits come from the engine's `/info`, and a discarded limit is a refusal.
#[tokio::test]
async fn an_engine_without_the_memory_or_cpu_controller_refuses_members() -> TestResult {
    for (memory, cpu) in [(false, true), (true, false)] {
        let scratch = Scratch::new()?;
        let fake = Fake::new();
        fake.with(|st| {
            st.support = Some(EngineSupport {
                memory,
                cpu,
                pids: false,
                swap: true,
                rootless: true,
            });
        });
        let b = backend(&scratch, InstallId(fresh()), &fake).await?;
        assert!(!b.capabilities().limits_enforced);
        let s = spec(IMAGE);
        for r in [b.validate(&s).await, b.create(&s).await.map(|_| ())] {
            match r {
                Err(BackendError::Invalid { reason }) => {
                    assert!(reason.starts_with("engine_limits_unsupported"), "{reason}");
                    assert!(
                        reason.contains("rootless") && reason.contains("Delegate="),
                        "{reason}"
                    );
                }
                other => return Err(format!("{other:?}").into()),
            }
        }
        assert!(fake.with(|st| st.containers.is_empty()));
        assert!(!b.dir(s.member_id).exists());
    }
    Ok(())
}

#[tokio::test]
async fn the_pids_limit_is_set_only_where_the_engine_holds_it() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    fake.with(|st| {
        st.support = Some(EngineSupport {
            pids: false,
            ..FULL
        });
    });
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    assert!(b.capabilities().limits_enforced);
    assert!(!b.capabilities().logs);
    let r = b.create(&spec(IMAGE)).await?;
    let c = fake.spec_of(&container_of(&r)).ok_or("no container")?;
    assert_eq!(c.pids_limit, None);
    Ok(())
}

#[tokio::test]
async fn a_create_the_engine_answers_with_a_warning_is_removed_and_refused() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    fake.with(|st| {
        st.warn_on_create = Some(
            "Your kernel does not support memory limit capabilities. Limitation discarded.".into(),
        );
    });
    let s = spec(IMAGE);
    match b.create(&s).await {
        Err(BackendError::Invalid { reason }) => {
            assert!(reason.starts_with("engine_warning"), "{reason}");
            assert!(reason.contains("Limitation discarded"), "{reason}");
        }
        other => return Err(format!("{other:?}").into()),
    }
    assert!(fake.with(|st| st.containers.is_empty()));
    assert!(!b.dir(s.member_id).exists());
    // The next create of the same member is clean.
    let r = b.create(&s).await?;
    assert!(fake.spec_of(&container_of(&r)).is_some());
    Ok(())
}

// Finding 3: no private key is left behind by a create that failed, and the start sweep takes old half objects.
#[tokio::test]
async fn a_create_that_fails_for_good_leaves_no_key_and_a_retryable_one_keeps_it() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let gone = spec("gone@sha256:2");
    assert!(matches!(
        b.create(&gone).await,
        Err(BackendError::Invalid { .. })
    ));
    assert!(!b.dir(gone.member_id).exists());

    // The engine went away mid-create: the caller retries create, which rewrites the files; kept until then.
    let s = spec(IMAGE);
    fake.with(|st| st.conflict_once = true);
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Unavailable { .. })
    ));
    assert!(b.dir(s.member_id).join("identity").join("key.pem").exists());
    Ok(())
}

#[tokio::test]
async fn the_start_sweep_removes_old_member_directories_with_no_container() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let live = spec(IMAGE);
    b.create(&live).await?;
    let orphan = MemberId(fresh());
    fs::create_dir_all(b.dir(orphan).join("identity"))?;
    fs::write(b.dir(orphan).join("identity").join("key.pem"), "KEY")?;
    fs::create_dir_all(scratch.0.join("computes").join("not-a-member"))?;

    // Young directories are a create in flight: kept.
    let next = backend(&scratch, install, &fake).await?;
    assert_eq!(next.start_sweep(), &Default::default());
    assert!(b.dir(orphan).exists());

    let swept = next.sweep_half_objects(Duration::ZERO).await?;
    assert_eq!(swept.removed, vec![orphan]);
    assert!(swept.kept.is_empty());
    assert!(!b.dir(orphan).exists());
    assert!(b.dir(live.member_id).join("identity").exists());
    assert!(scratch.0.join("computes").join("not-a-member").exists());
    assert_eq!(next.member_locks(), 0);

    // A container the engine does not answer for is kept with the error; the sweep goes on.
    fake.with(|st| st.down = true);
    fs::create_dir_all(b.dir(orphan))?;
    let swept = next.sweep_half_objects(Duration::ZERO).await?;
    assert!(swept.removed.is_empty());
    assert!(
        swept
            .kept
            .iter()
            .any(|(m, e)| *m == orphan && matches!(e, BackendError::Unavailable { .. }))
    );
    assert!(b.dir(orphan).exists());
    Ok(())
}

// Fable f52dcc6 N1: a refused create whose removal failed is removed by the retry, never adopted.
#[tokio::test]
async fn a_refused_container_whose_removal_failed_is_removed_by_the_retry() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    fake.with(|st| {
        st.warn_on_create = Some("Limitation discarded.".into());
        st.remove_fails_once = true;
    });
    let s = spec(IMAGE);
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Unavailable { .. })
    ));
    assert_eq!(fake.with(|st| st.containers.len()), 1);
    for _ in 0..2 {
        match b.create(&s).await {
            Err(BackendError::Invalid { reason }) => {
                assert!(reason.starts_with("engine_warning"), "{reason}");
            }
            other => return Err(format!("{other:?}").into()),
        }
        assert!(fake.with(|st| st.containers.is_empty()));
        assert!(!b.dir(s.member_id).exists());
        fake.with(|st| st.warn_on_create = Some("Limitation discarded.".into()));
    }
    fake.with(|st| st.warn_on_create = None);
    let r = b.create(&s).await?;
    b.start(&r).await?;
    Ok(())
}

// Fable f52dcc6 N2: an engine that cannot bound swap is refused at validate, naming the fix.
#[tokio::test]
async fn an_engine_without_the_swap_limit_refuses_members_and_names_the_fix() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    fake.with(|st| {
        st.support = Some(EngineSupport {
            swap: false,
            ..FULL
        });
    });
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    assert!(!b.capabilities().limits_enforced);
    match b.validate(&spec(IMAGE)).await {
        Err(BackendError::Invalid { reason }) => {
            assert!(reason.contains("a swap limit"), "{reason}");
            assert!(reason.contains("swapaccount=1"), "{reason}");
            assert!(reason.contains("restart platformd"), "{reason}");
            // Fable 1076fa7 nit 4: only the swap fix is named when only swap is missing.
            assert!(!reason.contains("Delegate="), "{reason}");
        }
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

// Fable 1076fa7 M1: a refused file that outlived its container (the removal's answer was lost) names that
// container only: a later create of the member runs, and a create after it answers the same container, never
// removing it.
#[tokio::test]
async fn a_stale_refused_file_never_removes_a_healthy_member() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    fake.with(|st| {
        st.warn_on_create = Some("Limitation discarded.".into());
        st.remove_answer_lost_once = true;
    });
    let s = spec(IMAGE);
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Unavailable { .. })
    ));
    assert!(fake.with(|st| st.containers.is_empty()));
    assert!(b.dir(s.member_id).join("refused").exists());
    let r = b.create(&s).await?;
    b.start(&r).await?;
    assert_eq!(b.create(&s).await?, r);
    assert_eq!(fake.with(|st| st.containers.len()), 1);
    assert!(!b.dir(s.member_id).join("refused").exists());
    b.start(&r).await?;
    Ok(())
}

// Fable 1076fa7 M2: a warned container is removed even when the refused file cannot be written.
#[tokio::test]
async fn a_warned_container_is_removed_when_its_refused_file_cannot_be_written() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let s = spec(IMAGE);
    // A non-empty directory where the file goes: the rename onto it fails.
    std::fs::create_dir_all(b.dir(s.member_id).join("refused").join("x"))?;
    fake.with(|st| st.warn_on_create = Some("Limitation discarded.".into()));
    match b.create(&s).await {
        Err(BackendError::Invalid { reason }) => {
            assert!(reason.starts_with("engine_warning"), "{reason}");
        }
        other => return Err(format!("{other:?}").into()),
    }
    assert!(fake.with(|st| st.containers.is_empty()));
    Ok(())
}

// Fable f52dcc6 N3 and N4: a retried create renews the member directory's age, so another process's sweep keeps
// it, and a crashed writer's old temporary files go.
#[tokio::test]
async fn a_retried_create_renews_the_directory_and_removes_old_temporary_files() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let b = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    fake.with(|st| st.conflict_once = true);
    assert!(b.create(&s).await.is_err());
    let dir = b.dir(s.member_id);
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    let old_tmp = dir.join("identity").join("key.pem.1.00.0.tmp");
    let new_tmp = dir.join("identity").join("key.pem.2.00.0.tmp");
    for f in [&old_tmp, &new_tmp] {
        fs::write(f, "KEY")?;
    }
    fs::File::options()
        .write(true)
        .open(&old_tmp)?
        .set_modified(hour_ago)?;
    fs::File::open(&dir)?.set_modified(hour_ago)?;

    fake.with(|st| st.conflict_once = true);
    assert!(b.create(&s).await.is_err());
    assert!(!old_tmp.exists());
    assert!(new_tmp.exists());
    let other = backend(&scratch, install, &fake).await?;
    let swept = other.sweep_half_objects(Duration::from_secs(600)).await?;
    assert!(swept.removed.is_empty());
    assert!(dir.join("identity").join("key.pem").exists());
    Ok(())
}

// Finding 4: the ready time is first writer wins, and a member is still seen ready when it cannot be kept.
#[tokio::test]
async fn two_observers_answer_one_ready_time() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let fake = Fake::new();
    let first = backend(&scratch, install, &fake).await?;
    let second = backend(&scratch, install, &fake).await?;
    let s = spec(IMAGE);
    let r = first.create(&s).await?;
    first.start(&r).await?;
    let (a, b) = tokio::join!(first.observe(&r), second.observe(&r));
    let (a, b) = (a?, b?);
    assert_eq!(
        (a.state, b.state),
        (ObservedState::Running, ObservedState::Running)
    );
    assert!(a.ready_at.is_some());
    assert_eq!(a.ready_at, b.ready_at);
    assert_eq!(first.observe(&r).await?.ready_at, a.ready_at);
    let leftovers: Vec<_> = fs::read_dir(first.dir(s.member_id))?
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    Ok(())
}

#[tokio::test]
async fn a_ready_member_whose_directory_is_gone_is_still_running() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    b.start(&r).await?;
    fs::remove_dir_all(b.dir(s.member_id))?;
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Running);
    assert!(seen.ready_at.is_some());
    Ok(())
}

// Finding 5: no client address without a host to name; the admin port stays on loopback for a wildcard.
#[tokio::test]
async fn without_a_host_there_is_no_client_address_and_a_wildcard_keeps_admin_on_loopback()
-> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let wild = DockerConfig {
        publish_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        advertised_host: None,
        ..config(&scratch)
    };
    let b = backend_with(wild, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    let c = fake.spec_of(&container_of(&r)).ok_or("no container")?;
    let at = |port| {
        c.ports
            .iter()
            .find(|p| p.port == port)
            .map(|p| p.host_ip.clone())
    };
    assert_eq!(at(CONNECT_PORT).as_deref(), Some("0.0.0.0"));
    assert_eq!(at(ADMIN_PORT).as_deref(), Some("127.0.0.1"));
    b.start(&r).await?;
    let seen = b.observe(&r).await?;
    assert_eq!(seen.state, ObservedState::Running);
    assert!(seen.address.is_some());
    assert_eq!(seen.client_endpoints.spark_connect, None);

    let wild6 = DockerConfig {
        publish_ip: "::".parse()?,
        ..config(&scratch)
    };
    let b6 = backend_with(wild6, InstallId(fresh()), &fake).await?;
    let r6 = b6.create(&spec(IMAGE)).await?;
    let c6 = fake.spec_of(&container_of(&r6)).ok_or("no container")?;
    assert_eq!(
        c6.ports
            .iter()
            .find(|p| p.port == ADMIN_PORT)
            .map(|p| p.host_ip.as_str()),
        Some("::1")
    );
    Ok(())
}

// Finding 8: a member lock entry lives only while someone holds or waits for it.
#[tokio::test]
async fn member_locks_do_not_outlive_their_calls() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let s = spec(IMAGE);
    let r = b.create(&s).await?;
    assert_eq!(b.member_locks(), 0);
    b.delete(&r).await?;
    assert_eq!(b.member_locks(), 0);
    // Calls on a member that does not exist.
    assert!(matches!(b.start(&r).await, Err(BackendError::NotFound(_))));
    assert!(matches!(
        b.update_trust(&r, &trust("two")).await,
        Err(BackendError::NotFound(_))
    ));
    b.delete(&r).await?;
    assert_eq!(b.member_locks(), 0);
    // Many calls on one member at once share one entry, gone after the last.
    let s2 = spec(IMAGE);
    let (x, y, z) = tokio::join!(b.create(&s2), b.create(&s2), b.create(&s2));
    let (x, y, z) = (x?, y?, z?);
    assert!(x == y && y == z);
    assert_eq!(b.member_locks(), 0);
    Ok(())
}

// Nit: a stop looks at the container a few times a second, not ten.
#[tokio::test]
async fn stop_looks_at_the_container_a_few_times_a_second() -> TestResult {
    let scratch = Scratch::new()?;
    let fake = Fake::new();
    let b = backend(&scratch, InstallId(fresh()), &fake).await?;
    let r = b.create(&spec(IMAGE)).await?;
    b.start(&r).await?;
    fake.with(|st| st.ignores_term = true);
    let before = fake.with(|st| st.inspects);
    b.stop(&r, Duration::from_secs(1)).await?;
    let looks = fake.with(|st| st.inspects) - before;
    assert!(looks <= 8, "{looks} inspect calls in a one-second grace");
    Ok(())
}
