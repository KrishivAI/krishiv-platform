// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local-process` backend: the conformance suite without and with a cgroup, and what only this backend does.
//!
//! The cgroup form needs a delegated cgroup v2 directory, named by `KRISHIV_PLATFORM_TEST_CGROUP`
//! (`.github/scripts/with-test-cgroup.sh` makes one). Without it those tests pass with a note, except where `CI` is
//! set: there they fail, so that a lost setup step cannot turn them off.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_sandbox_backend::{
    BootstrapCredential, CheckState, Egress, Endpoint, Image, IngressRole, InstallId, InstallKind,
    IpRange, Isolation, ObservedState, Profile, SandboxBackend, SandboxError, SandboxRef,
    SandboxSize, SandboxSpec,
};
use krishiv_platform_sandbox_conformance::{self as suite, Caller, Harness, Stream};
use krishiv_platform_sandbox_local::{LocalConfig, LocalSandboxes};
use krishiv_platform_types::{OrgId, PlatformId as _, SandboxId, WorkspaceId};
use rustix::process::{Pid, Signal, kill_process};
use uuid::Uuid;

type Result<T = (), E = Box<dyn Error>> = std::result::Result<T, E>;

/// The longest wait for a process to appear or to end.
const LIMIT: Duration = Duration::from_secs(30);

fn fresh() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
    Uuid::from_u128((nanos << 32) ^ (u128::from(std::process::id()) << 16) ^ n)
}

/// A program of the `examples` folder, which cargo builds beside this test.
fn program(name: &str) -> Result<PathBuf> {
    let test = std::env::current_exe()?;
    // The test is in `deps`, or from Cargo 1.100 in `build/<package>/<hash>/out`; examples are in the profile folder.
    test.ancestors()
        .map(|folder| folder.join("examples").join(name))
        .find(|program| program.is_file())
        .ok_or_else(|| format!("no example program {name} above {}", test.display()).into())
}

/// A delegated subtree of one test, emptied and removed when the test ends.
struct TestCgroup(PathBuf);

impl TestCgroup {
    fn new(test: &str) -> Result<Option<Self>> {
        let Ok(base) = std::env::var("KRISHIV_PLATFORM_TEST_CGROUP") else {
            if std::env::var_os("CI").is_some() {
                return Err(format!(
                    "{test}: CI is set and KRISHIV_PLATFORM_TEST_CGROUP is not: run the cgroup-form tests under \
                     .github/scripts/with-test-cgroup.sh"
                )
                .into());
            }
            eprintln!(
                "{test}: KRISHIV_PLATFORM_TEST_CGROUP is not set, the cgroup form is not tested"
            );
            return Ok(None);
        };
        let dir = Path::new(&base).join(format!("t-{}", fresh()));
        fs::create_dir(&dir)?;
        Ok(Some(Self(dir)))
    }
}

impl Drop for TestCgroup {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("cgroup.kill"), "1");
        wait(|| {
            remove_cgroups(&self.0);
            !self.0.exists()
        });
    }
}

/// Removes `dir` and the cgroups below it, deepest first.
fn remove_cgroups(dir: &Path) {
    for child in fs::read_dir(dir).into_iter().flatten().flatten() {
        if child.file_type().is_ok_and(|t| t.is_dir()) {
            remove_cgroups(&child.path());
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Looks at `done` until it is true; `false` when [`LIMIT`] ended first.
fn wait(mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + LIMIT;
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Whether a process runs with `word` as one of its arguments.
fn runs(word: &str) -> bool {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|p| fs::read(p.path().join("cmdline")).ok())
        .any(|line| line.split(|b| *b == 0).any(|w| w == word.as_bytes()))
}

struct Local {
    cgroup: Option<TestCgroup>,
    root: tempfile::TempDir,
    install: InstallId,
}

impl Local {
    fn new(cgroup: Option<TestCgroup>) -> Result<Self> {
        Ok(Self {
            cgroup,
            root: tempfile::tempdir()?,
            install: InstallId(fresh()),
        })
    }

    fn config(&self) -> Result<LocalConfig> {
        Ok(LocalConfig {
            root: self.root.path().to_owned(),
            install: self.install,
            agent: program("sandbox-test-agent")?,
            helper: program("sandbox-test-files")?,
            log_writer: program("sandbox-test-logwriter")?,
            cgroup: self.cgroup.as_ref().map(|c| c.0.clone()),
            runtimes: Vec::new(),
        })
    }

    fn backend(&self) -> Result<LocalSandboxes> {
        Ok(LocalSandboxes::open(self.config()?)?)
    }

    fn dir(&self, id: SandboxId) -> PathBuf {
        self.root.path().join(id.as_uuid().to_string())
    }

    /// The process id of a sandbox's agent, from its record.
    fn agent(&self, id: SandboxId) -> Result<Pid> {
        let record = fs::read(self.dir(id).join("sandbox.json"))?;
        let record: serde_json::Value = serde_json::from_slice(&record)?;
        let pid = record["process"]["agent"]["pid"]
            .as_i64()
            .ok_or("the record has no agent")?;
        Ok(Pid::from_raw(i32::try_from(pid)?).ok_or("the agent's process id is 0")?)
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
}

impl Harness for Local {
    type Backend = LocalSandboxes;

    async fn open(&self) -> Result<LocalSandboxes, SandboxError> {
        let config = self.config().map_err(|e| SandboxError::Unavailable {
            reason: e.to_string(),
        })?;
        LocalSandboxes::open(config)
    }

    async fn connect(&self, channel: &Endpoint, _: Caller) -> io::Result<Box<dyn Stream>> {
        Ok(match channel {
            Endpoint::Unix(path) => Box::new(tokio::net::UnixStream::connect(path).await?),
            Endpoint::Tcp(address) => Box::new(tokio::net::TcpStream::connect(address).await?),
        })
    }

    fn spec(&self) -> SandboxSpec {
        let id = fresh();
        let hard_limit = (Timestamp::now() + SignedDuration::from_mins(10)).as_second();
        SandboxSpec {
            id: SandboxId::from_uuid(id),
            org: OrgId::from_uuid(fresh()),
            workspace: WorkspaceId::from_uuid(fresh()),
            install: self.install,
            profile: Profile::Session,
            image: Image::Host,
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

    async fn runs(&self, word: &str) -> io::Result<bool> {
        Ok(runs(word))
    }
}

macro_rules! conformance {
    ($($case:ident)*) => {
        mod plain {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $case() -> super::Result {
                Ok(super::suite::$case(&super::Local::new(None)?).await?)
            })*
        }

        mod cgroup {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $case() -> super::Result {
                let Some(cgroup) = super::TestCgroup::new(stringify!($case))? else {
                    return Ok(());
                };
                Ok(super::suite::$case(&super::Local::new(Some(cgroup))?).await?)
            })*
        }
    };
}

conformance! { lifecycle commands files output halted task_end large_values deadline no_leftovers survival confinement }

/// The backend claims no more than it does.
#[tokio::test]
async fn capabilities_say_what_is_enforced() -> Result {
    let caps = Local::new(None)?.backend()?.capabilities().await;
    assert_eq!(caps.isolation, Isolation::None);
    assert!(caps.isolation_limit.is_some());
    assert!(!caps.limits_enforced && !caps.separates_customer_code);
    if let Some(cgroup) = TestCgroup::new("capabilities")? {
        let caps = Local::new(Some(cgroup))?.backend()?.capabilities().await;
        assert!(caps.limits_enforced && !caps.separates_customer_code);
    }
    Ok(())
}

/// What this backend cannot give is refused, and nothing is made.
#[tokio::test]
async fn a_spec_it_cannot_honour_is_refused() -> Result {
    let local = Local::new(None)?;
    let backend = local.backend()?;
    let refused = [
        SandboxSpec {
            install: InstallId(fresh()),
            ..local.spec()
        },
        SandboxSpec {
            image: Image::Pinned {
                reference: "example.com/kernel:1".to_owned(),
                digest: format!("sha256:{}", "0".repeat(64)),
            },
            ..local.spec()
        },
        SandboxSpec {
            local_user: Some(70_000),
            ..local.spec()
        },
    ];
    for spec in refused {
        let answer = backend.create(&spec).await;
        assert!(
            matches!(answer, Err(SandboxError::Invalid { .. })),
            "{answer:?}"
        );
        assert!(!local.dir(spec.id).exists());
    }
    Ok(())
}

/// A port is reached on the loopback address, and only where the sandbox has a network.
#[tokio::test]
async fn a_port_needs_a_network() -> Result {
    let local = Local::new(None)?;
    let backend = local.backend()?;
    let closed = local.spec();
    let open = SandboxSpec {
        egress: Egress::OpenMinus(vec![IpRange {
            network: Ipv4Addr::new(10, 0, 0, 0).into(),
            prefix: 8,
        }]),
        ..local.spec()
    };
    let result = async {
        let r = backend.create(&closed).await?;
        let answer = backend.expose(&r, 8_888).await;
        assert!(
            matches!(answer, Err(SandboxError::Invalid { .. })),
            "{answer:?}"
        );
        let r = backend.create(&open).await?;
        assert_eq!(
            backend.expose(&r, 8_888).await?,
            Endpoint::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 8_888)))
        );
        Ok(())
    };
    let result: Result = result.await;
    backend.destroy_id(closed.id).await?;
    backend.destroy_id(open.id).await?;
    result
}

/// A session's command is a server: it gets a port nobody has, and leaves no values.
#[tokio::test]
async fn a_session_runs_its_server() -> Result {
    let local = Local::new(None)?;
    let backend = local.backend()?;
    let program = r#"
import os, socket, time
server = socket.create_server(("127.0.0.1", int(os.environ["PORT"])))
with open("part", "w") as f:
    f.write(os.environ["PORT"])
os.rename("part", "port")
time.sleep(600)
"#;
    let open = SandboxSpec {
        command: Some(["python3", "-c", program].map(str::to_owned).to_vec()),
        egress: Egress::OpenMinus(vec![IpRange {
            network: Ipv4Addr::new(10, 0, 0, 0).into(),
            prefix: 8,
        }]),
        ..local.spec()
    };
    let other = SandboxSpec {
        id: SandboxId::from_uuid(fresh()),
        ..open.clone()
    };
    let result = async {
        let mut ports = Vec::new();
        for spec in [&open, &other] {
            let r = backend.create(spec).await?;
            suite::claim(&local, &r.channel, spec).await?;
            let file = local.dir(spec.id).join("home/port");
            assert!(wait(|| file.exists()), "the server does not listen");
            let port: u16 = fs::read_to_string(file)?.parse()?;
            tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
            assert!(!local.dir(spec.id).join("values").exists());
            ports.push(port);
        }
        ports.dedup();
        assert_eq!(ports.len(), 2);
        Ok(())
    };
    let result: Result = result.await;
    backend.destroy_id(open.id).await?;
    backend.destroy_id(other.id).await?;
    result
}

/// What a `platformd` that was killed while it made a sandbox left behind is gone when the next one starts. What is
/// not a sandbox's directory stays.
#[test]
fn what_never_became_a_sandbox_is_removed() -> Result {
    let cgroup = TestCgroup::new("what_never_became_a_sandbox_is_removed")?;
    let local = Local::new(cgroup)?;
    let half = local.dir(SandboxId::from_uuid(fresh()));
    fs::create_dir_all(half.join("home"))?;
    fs::write(half.join("agent.json"), "{}")?;
    let other = local.root.path().join("notes");
    fs::create_dir(&other)?;
    local.backend()?;
    assert!(!half.exists());
    assert!(other.exists());
    Ok(())
}

/// A directory of another install is neither used nor removed.
#[tokio::test]
async fn another_installs_sandbox_is_left_alone() -> Result {
    let mut local = Local::new(None)?;
    let first = local.backend()?;
    let spec = local.spec();
    let own = local.install;
    let result = async {
        let r = first.create(&spec).await?;
        local.install = InstallId(fresh());
        let second = local.backend()?;
        assert!(second.list(&local.install).await?.is_empty());
        let answer = second.destroy_id(spec.id).await;
        assert!(
            matches!(answer, Err(SandboxError::ForeignRef { .. })),
            "{answer:?}"
        );
        assert_ne!(first.observe(&r).await?.state, ObservedState::Absent);
        assert_eq!(first.list(&own).await?.len(), 1);
        Ok(())
    };
    let result: Result = result.await;
    first.destroy_id(spec.id).await?;
    result
}

/// A record that cannot be understood does not keep a sandbox.
#[tokio::test]
async fn a_sandbox_with_a_broken_record_is_removed() -> Result {
    let local = Local::new(None)?;
    let backend = local.backend()?;
    let spec = local.spec();
    backend.create(&spec).await?;
    fs::write(local.dir(spec.id).join("sandbox.json"), "{")?;
    backend.destroy_id(spec.id).await?;
    assert!(!local.dir(spec.id).exists());
    Ok(())
}

/// An agent that is killed ends its sandbox: it is not started again, and nothing it started is left once the
/// sandbox is seen as ended.
#[tokio::test]
async fn a_killed_agent_ends_the_sandbox() -> Result {
    killed_agent(None).await
}

#[tokio::test]
async fn a_killed_agent_ends_the_sandbox_in_a_cgroup() -> Result {
    match TestCgroup::new("a_killed_agent_ends_the_sandbox_in_a_cgroup")? {
        Some(cgroup) => killed_agent(Some(cgroup)).await,
        None => Ok(()),
    }
}

async fn killed_agent(cgroup: Option<TestCgroup>) -> Result {
    let local = Local::new(cgroup)?;
    let backend = local.backend()?;
    // An argument no other process has.
    let word = format!("6{:09}", fresh().as_u128() % 1_000_000_000);
    let other = format!("{word}1");
    let spec = SandboxSpec {
        env: BTreeMap::from([("WORD".to_owned(), word.clone())]),
        ..local.task("setsid sleep \"${WORD}1\" & exec sleep \"$WORD\"")
    };
    let result = async {
        let r = backend.create(&spec).await?;
        suite::claim(&local, &r.channel, &spec).await?;
        let started = wait(|| runs(&word) && runs(&other));
        assert!(started, "the command did not start");
        kill_process(local.agent(spec.id)?, Signal::KILL)?;
        ended(&backend, &r).await?;
        let left = runs(&word) || runs(&other);
        assert!(!left, "a process of the ended sandbox is left");
        assert_eq!(backend.create(&spec).await?, r);
        assert_eq!(backend.observe(&r).await?.state, ObservedState::Ended);
        Ok(())
    };
    let result: Result = result.await;
    backend.destroy_id(spec.id).await?;
    result?;
    assert!(!local.dir(spec.id).exists());
    Ok(())
}

async fn ended(backend: &LocalSandboxes, r: &SandboxRef) -> Result {
    let until = Instant::now() + LIMIT;
    while backend.observe(r).await?.state != ObservedState::Ended {
        if Instant::now() >= until {
            return Err("the sandbox did not end in time".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// The checks for `krishiv doctor`: the state of each by its last word.
async fn doctor(config: &LocalConfig, install: InstallKind) -> Vec<(String, CheckState)> {
    let checks = krishiv_platform_sandbox_local::doctor::check(config, install).await;
    let text = format!("{checks:?}");
    assert!(
        !text.contains(&config.root.display().to_string()),
        "no path of the install: {text}"
    );
    checks
        .iter()
        .map(|check| {
            assert_eq!(check.fix.is_none(), check.state == CheckState::Ok);
            let word = check.name.rsplit('.').next().unwrap_or_default();
            (word.to_owned(), check.state)
        })
        .collect()
}

#[tokio::test]
async fn the_checks_for_doctor_say_what_this_machine_lacks_and_change_nothing() -> Result<()> {
    let local = Local::new(None)?;
    let mut config = local.config()?;
    config.root = local.root.path().join("sandboxes");
    for (install, state) in [
        (InstallKind::SinglePerson, CheckState::Warning),
        (InstallKind::MultiPerson, CheckState::Failure),
    ] {
        let want = [
            ("setup", CheckState::Ok),
            ("limits", state),
            ("user", state),
        ]
        .map(|(name, state)| (name.to_owned(), state));
        assert_eq!(doctor(&config, install).await, want);
    }
    assert!(
        !tokio::fs::try_exists(&config.root).await?,
        "the checks make no directory"
    );

    // A missing program, and a directory that is no cgroup: the backend does not open either.
    config.agent = local.root.path().join("no-such-agent");
    config.cgroup = Some(local.root.path().to_owned());
    let want = [
        ("setup", CheckState::Failure),
        ("limits", CheckState::Failure),
        ("user", CheckState::Warning),
    ]
    .map(|(name, state)| (name.to_owned(), state));
    assert_eq!(doctor(&config, InstallKind::SinglePerson).await, want);
    assert!(LocalSandboxes::open(config).is_err());

    // A program that no one may run, and a file where the directory is to be.
    let plain = local.root.path().join("plain");
    tokio::fs::write(&plain, b"").await?;
    let setup = ("setup".to_owned(), CheckState::Failure);
    for broken in [
        |config: &mut LocalConfig, plain: PathBuf| config.agent = plain,
        |config: &mut LocalConfig, plain: PathBuf| config.root = plain,
    ] {
        let mut config = local.config()?;
        broken(&mut config, plain.clone());
        assert!(
            doctor(&config, InstallKind::SinglePerson)
                .await
                .contains(&setup)
        );
    }
    Ok(())
}
