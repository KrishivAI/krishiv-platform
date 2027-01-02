// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend on a real Docker Engine: the suite that every backend passes, and what only this one has.

mod certificates;
mod disk;
mod egress;

use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_sandbox_backend::{
    BootstrapCredential, CheckState, Egress, Endpoint, Image, IngressRole, InstallId, InstallKind,
    Isolation, Mount, MountSource, Observed, ObservedState, Profile, SandboxBackend, SandboxError,
    SandboxRef, SandboxSize, SandboxSpec,
};
use krishiv_platform_sandbox_conformance::{self as suite, Caller, Harness, Stream};
use krishiv_platform_sandbox_docker::{
    AgentIdentity, Callers, DockerConfig, DockerSandboxes, HostPorts, PinnedImage, doctor,
};
use krishiv_platform_sandboxes::credential::ControlKey;
use krishiv_platform_types::{OrgId, PlatformId as _, SandboxId, WorkspaceId};
use krishiv_sandbox_protocol::End;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;
use tokio::process::Command;
use uuid::Uuid;
use zeroize::Zeroizing;

use certificates::{Authority, MANAGER, RELAY, Shown};

type Result<T = (), E = Box<dyn Error>> = std::result::Result<T, E>;
type Verifier = Arc<dyn ServerCertVerifier>;

const IMAGE: &str = "krishiv-test-sandbox";
/// Set by the `sandbox-docker` workflow: every sandbox here runs under gVisor, and the engine limits their disks.
const GVISOR: &str = "KRISHIV_TEST_DOCKER_GVISOR";
/// How long a sandbox may take to answer or to end.
const PATIENCE: Duration = Duration::from_secs(30);

fn fresh() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
    Uuid::from_u128((nanos << 32) ^ (u128::from(std::process::id()) << 16) ^ n)
}

fn socket() -> PathBuf {
    let host = std::env::var("DOCKER_HOST").unwrap_or_default();
    PathBuf::from(
        host.strip_prefix("unix://")
            .unwrap_or("/var/run/docker.sock"),
    )
}

/// An example program of this crate, which Cargo builds next to the tests.
fn program(name: &str) -> Result<PathBuf> {
    let test = std::env::current_exe()?;
    // The test is in `deps`, or from Cargo 1.100 in `build/<package>/<hash>/out`; examples are in the profile folder.
    test.ancestors()
        .map(|folder| folder.join("examples").join(name))
        .find(|program| program.is_file())
        .ok_or_else(|| format!("no example program {name} above {}", test.display()).into())
}

async fn run(command: &mut Command) -> Result<String> {
    let done = command.stdin(Stdio::null()).output().await?;
    if !done.status.success() {
        let said = String::from_utf8_lossy(&done.stderr).into_owned();
        return Err(format!("{command:?}: {}: {said}", done.status).into());
    }
    Ok(String::from_utf8(done.stdout)?.trim().to_owned())
}

/// Builds the image and gives its id, which is its digest.
async fn build() -> Result<String> {
    let folder = tempfile::tempdir()?;
    let dockerfile = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/docker/image/Dockerfile");
    fs::copy(dockerfile, folder.path().join("Dockerfile"))?;
    for (example, name) in [
        ("sandbox-docker-test-agent", "agent"),
        ("sandbox-docker-test-files", "files"),
        ("sandbox-docker-test-proxy", "proxy"),
    ] {
        // Without debug information, as every change of the programs makes a new image.
        let to = folder.path().join(name);
        run(Command::new("strip")
            .arg("-o")
            .arg(&to)
            .arg(program(example)?))
        .await?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755))?;
    }
    run(Command::new("docker")
        .args(["build", "-q", "-t", IMAGE])
        .arg(folder.path()))
    .await
}

/// The image's id. One run of the tests builds it once, whichever of its processes comes first.
async fn image() -> Result<String> {
    let uid = fs::metadata("/proc/self")?.uid();
    let base = std::env::temp_dir().join(format!("krishiv-test-sandbox-{uid}"));
    let (lock_path, marker) = (base.with_extension("lock"), base.with_extension("built"));
    let (send, locked) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let lock = fs::File::create(lock_path).and_then(|file| file.lock().map(|()| file));
        let _ = send.send(lock);
    });
    let lock = locked.await??;
    let run_id = std::env::var("NEXTEST_RUN_ID").unwrap_or_else(|_| fresh().to_string());
    let found = fs::read_to_string(&marker).unwrap_or_default();
    let id = match found.split_once(' ') {
        Some((built_in, id)) if built_in == run_id => id.to_owned(),
        _ => {
            let id = build().await?;
            fs::write(&marker, format!("{run_id} {id}"))?;
            id
        }
    };
    lock.unlock()?;
    Ok(id)
}

/// Accepts an agent that one of the verifiers accepts. The suite does not say whose channel it opens.
#[derive(Debug)]
struct AnyOf(Vec<Verifier>);

impl AnyOf {
    fn first<T>(
        &self,
        ask: impl Fn(&Verifier) -> Result<T, rustls::Error>,
    ) -> Result<T, rustls::Error> {
        let none = Err(rustls::Error::General("no agent has a key yet".to_owned()));
        self.0.iter().map(ask).fold(none, Result::or)
    }
}

impl ServerCertVerifier for AnyOf {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.first(|v| {
            v.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.first(|v| v.verify_tls12_signature(message, cert, dss))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.first(|v| v.verify_tls13_signature(message, cert, dss))
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0
            .first()
            .map_or_else(Vec::new, |v| v.supported_verify_schemes())
    }
}

struct Docker {
    config: DockerConfig,
    image: String,
    gvisor: bool,
    control: Shown,
    data: Shown,
    key: Arc<ControlKey>,
    issued: Arc<Mutex<Vec<Verifier>>>,
}

impl Docker {
    /// `None` on a machine without an engine. CI needs the engine.
    async fn new() -> Result<Option<Self>> {
        let answer = Command::new("docker")
            .args(["version", "-f", "{{.Server.Version}}"])
            .stdin(Stdio::null())
            .output()
            .await;
        if !answer.is_ok_and(|done| done.status.success()) {
            let why = "no Docker Engine answers";
            if std::env::var_os("CI").is_some() {
                return Err(format!("{why}, and CI needs the engine tests").into());
            }
            eprintln!("note: {why}, so this test checks nothing");
            return Ok(None);
        }
        let authority = Authority::new(1);
        let key = Arc::new(ControlKey::new(&Zeroizing::new([7; 32])));
        let issued: Arc<Mutex<Vec<Verifier>>> = Arc::default();
        let keys = {
            let (key, issued) = (Arc::clone(&key), Arc::clone(&issued));
            move |id: SandboxId| {
                let key = key.agent_key(id).map_err(|e| e.to_string())?;
                let mut issued = issued.lock().unwrap_or_else(PoisonError::into_inner);
                issued.push(key.verifier());
                Ok(AgentIdentity {
                    certificate: key.certificate().map_err(|e| e.to_string())?,
                    key: key.private_key().map_err(|e| e.to_string())?,
                })
            }
        };
        let mut docker = Self {
            config: DockerConfig {
                install: InstallId(fresh()),
                agent: PathBuf::from("/opt/krishiv/agent"),
                helper: PathBuf::from("/opt/krishiv/files"),
                callers: Callers {
                    ca: authority.certificate(),
                    control: MANAGER.to_owned(),
                    data: Some(RELAY.to_owned()),
                },
                keys: Arc::new(keys),
                probe_image: None,
                socket: socket(),
                proxy: None,
                wall_ports: Vec::new(),
                host_ports: None,
            },
            image: image().await?,
            gvisor: std::env::var_os(GVISOR).is_some(),
            control: authority.role(MANAGER),
            data: authority.role(RELAY),
            key,
            issued,
        };
        if docker.gvisor {
            docker.config.probe_image = Some(docker.probe_image());
        }
        Ok(Some(docker))
    }

    fn probe_image(&self) -> PinnedImage {
        PinnedImage {
            reference: IMAGE.to_owned(),
            digest: self.image.clone(),
        }
    }

    /// Opens a channel as `caller`, to an agent that `verifier` accepts.
    async fn dial(
        &self,
        at: SocketAddr,
        verifier: Verifier,
        caller: &Shown,
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(
                vec![CertificateDer::from_pem_slice(
                    caller.certificate.as_bytes(),
                )?],
                PrivateKeyDer::from_pem_slice(caller.key.as_bytes())?,
            )?;
        let stream = TcpStream::connect(at).await?;
        Ok(tokio_rustls::TlsConnector::from(Arc::new(client))
            .connect(ServerName::try_from("agent")?, stream)
            .await?)
    }

    /// Sees that the agent lets `caller` in to no channel.
    async fn closed(&self, at: SocketAddr, verifier: Verifier, caller: &Shown) -> Result {
        // In TLS 1.3 the agent's refusal comes with the first read.
        if let Ok(mut stream) = self.dial(at, verifier, caller).await {
            let mut byte = [0];
            let read = tokio::io::AsyncReadExt::read(&mut stream, &mut byte);
            let read = tokio::time::timeout(PATIENCE, read).await?;
            assert!(!matches!(read, Ok(1..)), "the caller is let in");
        }
        Ok(())
    }

    fn task(&self, script: &str) -> SandboxSpec {
        SandboxSpec {
            profile: Profile::Task,
            command: Some(["sh", "-c", script].map(str::to_owned).to_vec()),
            ingress_from: None,
            manager_files: false,
            ..self.spec()
        }
    }

    /// Removes the sandboxes that a failed case left.
    async fn clear(&self) -> Result {
        let backend = self.open().await?;
        for left in backend.list(&self.config.install).await? {
            backend.destroy_id(left.id).await?;
        }
        Ok(())
    }
}

impl Harness for Docker {
    type Backend = DockerSandboxes;

    async fn open(&self) -> Result<DockerSandboxes, SandboxError> {
        DockerSandboxes::open(self.config.clone()).await
    }

    async fn connect(&self, channel: &Endpoint, caller: Caller) -> io::Result<Box<dyn Stream>> {
        let Endpoint::Tcp(at) = channel else {
            return Err(io::Error::other("the channel is not an address"));
        };
        let caller = match caller {
            Caller::Control => &self.control,
            Caller::Data => &self.data,
        };
        let issued = self
            .issued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let stream = self
            .dial(*at, Arc::new(AnyOf(issued)), caller)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Box::new(stream))
    }

    fn spec(&self) -> SandboxSpec {
        let id = fresh();
        let hard_limit = (Timestamp::now() + SignedDuration::from_mins(10)).as_second();
        SandboxSpec {
            id: SandboxId::from_uuid(id),
            org: OrgId::from_uuid(fresh()),
            workspace: WorkspaceId::from_uuid(fresh()),
            install: self.config.install,
            profile: Profile::Session,
            image: Image::Pinned {
                reference: IMAGE.to_owned(),
                digest: self.image.clone(),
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
            bootstrap: BootstrapCredential::new(format!("conformance-bootstrap-{id}")),
            idle_limit: Some(Duration::from_secs(3_600)),
            hard_limit_at: Timestamp::from_second(hard_limit).unwrap_or(Timestamp::MAX),
            local_user: None,
        }
    }

    /// The processes of a container are processes of this machine too, but not under gVisor.
    async fn runs(&self, word: &str) -> io::Result<bool> {
        if self.gvisor {
            return runs_inside(word).await;
        }
        for entry in fs::read_dir("/proc")? {
            let line = fs::read(entry?.path().join("cmdline")).unwrap_or_default();
            if line
                .split(|byte| *byte == 0)
                .any(|part| part == word.as_bytes())
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Looks for the word among the processes of every sandbox. One that ends meanwhile has none.
async fn runs_inside(word: &str) -> io::Result<bool> {
    let running = Command::new("docker")
        .args(["ps", "-q", "--filter", "name=krishiv-sbx-"])
        .output()
        .await?;
    for id in String::from_utf8_lossy(&running.stdout).split_whitespace() {
        let lines = Command::new("docker")
            .args(["exec", id, "sh", "-c", "cat /proc/[0-9]*/cmdline"])
            .output()
            .await?;
        if lines
            .stdout
            .split(|byte| *byte == 0)
            .any(|part| part == word.as_bytes())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Waits until the sandbox has ended.
async fn ended(backend: &DockerSandboxes, sandbox: &SandboxRef) -> Result<Observed> {
    let start = Instant::now();
    loop {
        let seen = backend.observe(sandbox).await?;
        if seen.state == ObservedState::Ended {
            return Ok(seen);
        }
        if start.elapsed() > PATIENCE {
            return Err(format!("it has not ended: {seen:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until the sandbox runs.
async fn running(backend: &DockerSandboxes, sandbox: &SandboxRef) -> Result<SocketAddr> {
    let start = Instant::now();
    while backend.observe(sandbox).await?.state != ObservedState::Running {
        if start.elapsed() > PATIENCE {
            return Err("it does not run".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match &sandbox.channel {
        Endpoint::Tcp(at) => Ok(*at),
        Endpoint::Unix(_) => Err("the channel is not an address".into()),
    }
}

macro_rules! conformance {
    ($($case:ident)*) => {
        mod conformance {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
                async fn $case() -> super::Result {
                    let Some(docker) = super::Docker::new().await? else {
                        return Ok(());
                    };
                    let got = super::suite::$case(&docker).await;
                    docker.clear().await?;
                    Ok(got?)
                }
            )*
        }
    };
}

conformance! {
    lifecycle commands files output halted task_end large_values deadline no_leftovers survival confinement
}

#[tokio::test]
async fn capabilities_say_what_is_enforced() -> Result {
    let Some(docker) = Docker::new().await? else {
        return Ok(());
    };
    let backend = docker.open().await?;
    let caps = backend.capabilities().await;
    let class = if docker.gvisor {
        Isolation::Gvisor
    } else {
        Isolation::Process
    };
    assert_eq!(caps.isolation, class, "{:?}", caps.isolation_limit);
    assert_eq!(caps.isolation_limit.is_none(), docker.gvisor);
    // Without the image to check with, the backend does not know that the disk is limited, and says so.
    assert_eq!(
        caps.limits_enforced,
        docker.gvisor,
        "{:?}",
        backend.disk_limit()
    );
    assert!(!caps.separates_customer_code);
    Ok(())
}

/// What this machine lacks is not known here, but every check gets an answer, and none is left open.
#[tokio::test]
async fn the_checks_for_doctor_are_completed() -> Result {
    let Some(mut docker) = Docker::new().await? else {
        return Ok(());
    };
    docker.config.probe_image = Some(docker.probe_image());
    docker.config.wall_ports = vec![1];
    let checks = doctor::check(&docker.config, InstallKind::MultiPerson).await;
    for check in &checks {
        eprintln!("note: {check:?}");
    }
    let state = |name: &str| {
        let full = format!("sandbox.docker.{name}");
        let check = checks.iter().find(|check| check.name == full);
        check.map(|check| check.state)
    };
    assert_eq!(state("engine"), Some(CheckState::Ok));
    // The check reports what the engine has, whichever runtime this run of the tests asked for.
    let runtimes = Command::new("docker")
        .args(["info", "-f", "{{json .Runtimes}}"])
        .stdin(Stdio::null())
        .output()
        .await?;
    assert!(runtimes.status.success(), "docker info failed");
    let installed = String::from_utf8(runtimes.stdout)?.contains("\"runsc\"");
    assert!(installed || !docker.gvisor, "this run needs gVisor");
    let gvisor = if installed {
        CheckState::Ok
    } else {
        CheckState::Failure
    };
    assert_eq!(state("gvisor"), Some(gvisor));
    assert!(matches!(
        state("disk_limit"),
        Some(CheckState::Ok | CheckState::Failure)
    ));
    assert_eq!(state("wall"), Some(CheckState::Failure), "no proxy is set");
    assert!(state("listeners").is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_sandboxs_own_key_and_the_managers_certificate_open_the_channel() -> Result {
    let Some(docker) = Docker::new().await? else {
        return Ok(());
    };
    let got = channel(&docker).await;
    docker.clear().await?;
    got
}

async fn channel(docker: &Docker) -> Result {
    let backend = docker.open().await?;
    let spec = docker.spec();
    let sandbox = backend.create(&spec).await?;
    let at = running(&backend, &sandbox).await?;
    let own = docker.key.agent_key(spec.id)?.verifier();
    let other = docker
        .key
        .agent_key(SandboxId::from_uuid(fresh()))?
        .verifier();
    docker.dial(at, Arc::clone(&own), &docker.control).await?;
    let refused = docker.dial(at, other, &docker.control).await;
    assert!(refused.is_err(), "another sandbox's key is refused");
    let stranger = Authority::new(2).role(MANAGER);
    docker.closed(at, own, &stranger).await?;

    let task = docker.task("sleep 600");
    let sandbox = backend.create(&task).await?;
    let at = running(&backend, &sandbox).await?;
    let own = docker.key.agent_key(task.id)?.verifier();
    // Nobody may come in to a task.
    docker.closed(at, own, &docker.data).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_that_ends_while_nobody_looks_keeps_its_end() -> Result {
    let Some(docker) = Docker::new().await? else {
        return Ok(());
    };
    let got = end_kept(&docker).await;
    docker.clear().await?;
    got
}

async fn end_kept(docker: &Docker) -> Result {
    let before = Timestamp::now();
    let (spec, sandbox) = {
        let backend = docker.open().await?;
        let spec = docker.task("sleep 2; exit 7");
        let sandbox = backend.create(&spec).await?;
        suite::claim(docker, &sandbox.channel, &spec).await?;
        (spec, sandbox)
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    let reopened = Timestamp::now();
    let backend = docker.open().await?;
    // The agent waits with the task's values until it is told to stop.
    suite::finish(docker, &sandbox.channel, &spec).await?;
    let seen = ended(&backend, &sandbox).await?;
    assert_eq!(seen.end, Some(End::Exited(7)));
    let finished = seen.finished_at.ok_or("no time")?;
    assert!(before < finished && finished < reopened, "{finished}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_is_where_it_says_and_never_behind_a_link() -> Result {
    let Some(docker) = Docker::new().await? else {
        return Ok(());
    };
    let got = mounted(&docker).await;
    docker.clear().await?;
    got
}

async fn mounted(docker: &Docker) -> Result {
    let folder = tempfile::tempdir()?;
    fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o777))?;
    fs::write(folder.path().join("word"), "right")?;
    let mount = |target: &str| Mount {
        source: MountSource::Path(folder.path().to_owned()),
        target: PathBuf::from(target),
        read_only: true,
    };
    let backend = docker.open().await?;
    let mut spec = docker.task(
        "[ \"$(cat /data/word)\" = right ] || exit 3; (echo x > /data/new) 2>/dev/null && exit 4; exit 0",
    );
    spec.mounts = vec![mount("/data")];
    let sandbox = backend.create(&spec).await?;
    suite::claim(docker, &sandbox.channel, &spec).await?;
    suite::finish(docker, &sandbox.channel, &spec).await?;
    let seen = ended(&backend, &sandbox).await?;
    assert_eq!(seen.end, Some(End::Exited(0)));

    let mut linked = docker.task("exit 0");
    linked.mounts = vec![mount("/srv/link/in")];
    let refused = backend.create(&linked).await;
    assert!(
        matches!(&refused, Err(SandboxError::Invalid { reason }) if reason.contains("/srv/link is a link")),
        "{refused:?}"
    );
    Ok(())
}

/// Whether the firewall of the machine under test lets sandboxes in is not known here, so both answers are right, but
/// a check that was not completed is not.
#[tokio::test]
async fn the_check_of_this_machines_listeners_is_completed() -> Result {
    let Some(mut docker) = Docker::new().await? else {
        return Ok(());
    };
    let free = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = free.local_addr()?.port();
    drop(free);
    let listening = Arc::new(Mutex::new(None));
    docker.config.probe_image = Some(docker.probe_image());
    docker.config.host_ports = Some(HostPorts {
        ports: vec![port],
        open: {
            let listening = Arc::clone(&listening);
            Arc::new(move |address| {
                let listening = Arc::clone(&listening);
                Box::pin(async move {
                    let opened = tokio::net::TcpListener::bind((address, port)).await;
                    let opened = opened.map_err(|error| error.to_string())?;
                    let mut now = listening.lock().unwrap_or_else(PoisonError::into_inner);
                    *now = Some(opened);
                    Ok(())
                })
            })
        },
    });
    let backend = docker.open().await?;
    let opened = listening.lock().unwrap_or_else(PoisonError::into_inner);
    let address = opened
        .as_ref()
        .ok_or("no listener was opened")?
        .local_addr()?;
    assert!(!address.ip().is_unspecified());
    if let Some(limit) = backend.host_limit() {
        let dropped = format!("port {port} of {} (timeout)", address.ip());
        let rejected = format!("port {port} of {} (refused)", address.ip());
        let unreachable = format!("port {port} of {} (unreachable)", address.ip());
        let said = [dropped, rejected, unreachable];
        assert!(said.iter().any(|said| limit.contains(said)), "{limit}");
        eprintln!("note: {limit}");
    }
    Ok(())
}
