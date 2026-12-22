// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `docker` backend on a real Docker Engine: the conformance suite with containers of a test engine image
//! (`tests/engine`, built here from a digest-pinned Python image). Where no engine answers on the socket
//! (`DOCKER_HOST` or `/var/run/docker.sock`), or one answers but there is no `docker` command to build the test
//! image with, the tests pass with a note, except under CI (`CI` set), where that is a failure.

mod common;

use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{Files, Scratch, Sleep, TestResult, fresh, spec, trust};
use krishiv_platform_compute_backend::{
    BackendRef, ComputeBackend, InstallId, MemberId, ObservedState,
};
use krishiv_platform_compute_conformance::{Crash, lifecycle, survival};
use krishiv_platform_compute_docker::client::BollardEngine;
use krishiv_platform_compute_docker::engine::Engine;
use krishiv_platform_compute_docker::{
    DockerBackend, DockerConfig, Identity, ReadyProbe, container_name, labels,
};
use uuid::Uuid;

const IMAGE: &str = "krishiv-test-engine:cm-t13";

fn socket() -> String {
    std::env::var("DOCKER_HOST").unwrap_or_else(|_| "unix:///var/run/docker.sock".to_owned())
}

/// `None` and a note, or under CI an error: the engine tests cannot run here.
fn cannot_run(why: &str) -> Result<Option<BollardEngine>, Box<dyn std::error::Error>> {
    if std::env::var_os("CI").is_some() {
        return Err(format!("{why}, and CI needs the engine tests").into());
    }
    eprintln!("note: {why}; the docker backend's engine tests did not run");
    Ok(None)
}

/// The engine, with the test image built; `None` (and a note) where there is no engine outside CI. Whether an
/// engine answers is decided on the socket the tests use, not by the `docker` command.
async fn engine() -> Result<Option<BollardEngine>, Box<dyn std::error::Error>> {
    let engine = match BollardEngine::connect(&socket()).await {
        Ok(engine) => engine,
        Err(e) => return cannot_run(&format!("no Docker Engine answers on {} ({e})", socket())),
    };
    let cli = docker(["--version"])
        .await
        .is_ok_and(|o| o.status.success());
    if !cli {
        return cannot_run(
            "an engine answers but there is no `docker` command to build the test image",
        );
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("engine");
    // nextest runs each test in its own process: one build at a time, or two tag the image at once and the
    // engine refuses one (`AlreadyExists`). One build per nextest run: the first test to take the lock builds and
    // writes the run's id beside the lock; the others find it and go on. Six builds one after another (each test
    // waiting out the ones before it) took a test past its 60 seconds on a loaded runner (vps2, nightly 2026-12-06).
    // The names carry the user id: two CI users on one machine share `/tmp` but not each other's files, and each has
    // a Docker engine of its own (rootless), so neither needs the other's lock or image. The id is the owner of
    // `/proc/self`: the standard library has no call for it, and one test is no reason for a dependency.
    let tmp = std::env::temp_dir();
    let uid = std::fs::metadata("/proc/self")?.uid();
    let lock_path = tmp.join(format!("krishiv-test-engine-cm-t13-{uid}.lock"));
    let marker = tmp.join(format!("krishiv-test-engine-cm-t13-{uid}.built"));
    let run = std::env::var("NEXTEST_RUN_ID").ok();
    let started = Instant::now();
    // On stderr before each wait, with the time spent, so a test ended at its time limit says where it was.
    eprintln!("note: waiting for the test image's build lock");
    // On a thread of its own, so `bounded`'s limit still ends a test that waits here. Not `spawn_blocking`: the
    // runtime's shutdown waits for those, and the test would end only once the lock came. A lock that comes after
    // the test gave up is released at once: the send fails and drops the file.
    let (taken, lock) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let take = || -> std::io::Result<std::fs::File> {
            let lock = std::fs::File::create(lock_path)?;
            lock.lock()?;
            Ok(lock)
        };
        let _ = taken.send(take());
    });
    let lock = lock.await??;
    let built_here = run
        .as_deref()
        .is_some_and(|r| std::fs::read_to_string(&marker).is_ok_and(|m| m == r));
    if built_here {
        eprintln!(
            "note: the test image {IMAGE} is this run's ({:.1?} waited)",
            started.elapsed()
        );
    } else {
        eprintln!(
            "note: building the test image {IMAGE} ({:.1?} waited)",
            started.elapsed()
        );
        let built = docker([
            "build".as_ref(),
            "-q".as_ref(),
            "-t".as_ref(),
            IMAGE.as_ref(),
            dir.as_os_str(),
        ])
        .await?;
        if !built.status.success() {
            lock.unlock()?;
            return Err(format!("docker build: {}", String::from_utf8_lossy(&built.stderr)).into());
        }
        if let Some(r) = &run {
            std::fs::write(&marker, r)?;
        }
    }
    lock.unlock()?;
    eprintln!("note: the test image is ready ({:.1?})", started.elapsed());
    Ok(Some(engine))
}

/// Below nextest's 60 seconds (`.config/nextest.toml`): a test still running then ends here, its locals dropped,
/// so [`Cleanup`] prints its members' last lines and removes them; ended by nextest, it would do neither. Every
/// wait in a test is awaited for this (the image lock on a thread of its own, the `docker` command through
/// [`docker`]); the limit includes the wait for the run's one image build.
const TEST_LIMIT: Duration = Duration::from_secs(50);

/// `docker <args>`, awaited so [`bounded`]'s limit can end a test waiting on it; the command is killed if the test
/// ends first.
async fn docker<I, A>(args: I) -> std::io::Result<std::process::Output>
where
    I: IntoIterator<Item = A>,
    A: AsRef<std::ffi::OsStr>,
{
    tokio::process::Command::new("docker")
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
}

async fn bounded(test: impl Future<Output = TestResult>) -> TestResult {
    tokio::time::timeout(TEST_LIMIT, test)
        .await
        .map_err(|_| format!("the test ran past {TEST_LIMIT:?}"))?
}

/// Reads the member id the test engine answers on its admin port.
#[derive(Clone, Copy)]
struct Probe;

impl ReadyProbe for Probe {
    async fn probe(&self, admin: SocketAddr) -> Option<Identity> {
        tokio::task::spawn_blocking(move || {
            let mut c = TcpStream::connect_timeout(&admin, Duration::from_secs(1)).ok()?;
            c.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
            let mut name = String::new();
            c.read_to_string(&mut name).ok()?;
            let member = Uuid::parse_str(name.trim()).ok()?;
            Some(Identity {
                member: Some(MemberId(member)),
            })
        })
        .await
        .ok()
        .flatten()
    }
}

/// What [`Cleanup`] prints of each container.
const STATE: &str =
    "note: container {{.Name}}: state {{json .State}}, ports {{json .NetworkSettings.Ports}}";

/// Removes every container of the test's install when the test ends, passed or not.
struct Cleanup(InstallId);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let filter = format!("label={}={}", labels::INSTALL, self.0.0);
        if let Ok(o) = Command::new("docker")
            .args(["ps", "-aq", "--filter", &filter])
            .output()
        {
            for id in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                // The container's state and host ports, then the member's last lines, shown with a failed test's
                // output: why a member never ran. Running with no ports is a start that met a taken host port.
                if let Ok(i) = Command::new("docker")
                    .args(["inspect", "-f", STATE, id])
                    .output()
                {
                    eprint!("{}", String::from_utf8_lossy(&i.stdout));
                    eprint!("{}", String::from_utf8_lossy(&i.stderr));
                }
                if let Ok(l) = Command::new("docker")
                    .args(["logs", "--tail", "5", id])
                    .output()
                {
                    eprint!("{}", String::from_utf8_lossy(&l.stdout));
                    eprint!("{}", String::from_utf8_lossy(&l.stderr));
                }
                let _ = Command::new("docker").args(["rm", "-f", id]).output();
            }
        }
    }
}

fn config(scratch: &Scratch, rootless: bool) -> Result<DockerConfig, std::io::Error> {
    // The user that can read the identity files with no capability (`DockerConfig::user`): their owner on a
    // rootful engine; on a rootless one that owner is the container's `0:0`, and its uid inside is another user.
    let meta = std::fs::metadata(&scratch.0)?;
    Ok(DockerConfig {
        root: scratch.0.join("computes"),
        publish_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        advertised_host: Some("localhost".into()),
        user: Some(if rootless {
            "0:0".to_owned()
        } else {
            format!("{}:{}", meta.uid(), meta.gid())
        }),
    })
}

struct Kill(BollardEngine);

impl Crash for Kill {
    async fn crash(&self, r: &BackendRef) {
        let name = container_of(r).ok();
        if let Some(name) = name {
            let _ = self.0.kill(&name, "SIGKILL").await;
        }
    }
}

async fn inspect(id: &str, format: &str) -> Result<String, Box<dyn std::error::Error>> {
    let o = docker(["inspect", "-f", format, id]).await?;
    Ok(String::from_utf8(o.stdout)?.trim().to_owned())
}

/// The name of a member's container: its id changes when a start makes it again after a host port clash.
fn container_of(r: &BackendRef) -> Result<String, Box<dyn std::error::Error>> {
    let m = r
        .get("member")
        .and_then(serde_json::Value::as_str)
        .ok_or("no member")?;
    Ok(container_name(MemberId(Uuid::parse_str(m)?)))
}

/// Wait until the member is seen running (the stand-in answers its admin port).
async fn running<E: Engine, P: ReadyProbe>(b: &DockerBackend<E, P>, r: &BackendRef) -> TestResult {
    let mut seen = None;
    for _ in 0..300 {
        let state = b.observe(r).await?.state;
        if state == ObservedState::Running {
            return Ok(());
        }
        seen = Some(state);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("the member never ran: last seen {seen:?}").into())
}

#[tokio::test(flavor = "multi_thread")]
async fn trust_rotation_reaches_the_engine_process_through_init() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let r = b.create(&spec(IMAGE)).await?;
        b.start(&r).await?;
        running(&b, &r).await?;
        let id = container_of(&r)?;
        b.update_trust(&r, &trust("two")).await?;
        let mut seen = String::new();
        for _ in 0..50 {
            let o = docker(["exec", id.as_str(), "cat", "/tmp/sighup"]).await?;
            seen = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            if seen == "KEY two" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The stand-in reread the key file on `SIGHUP`: the signal passed `init`, and the file was the new one.
        assert_eq!(seen, "KEY two");
        b.delete(&r).await?;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_that_ignores_sigterm_is_killed_after_the_grace() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let mut s = spec(IMAGE);
        s.engine_config
            .push(("test.ignoreTerm".into(), "true".into()));
        let r = b.create(&s).await?;
        b.start(&r).await?;
        running(&b, &r).await?;
        let started = std::time::Instant::now();
        b.stop(&r, Duration::from_secs(2)).await?;
        assert!(started.elapsed() >= Duration::from_secs(2));
        match b.observe(&r).await?.state {
            ObservedState::Exited { code } => assert_eq!(code, Some(137)),
            other => return Err(format!("{other:?}").into()),
        }
        b.delete(&r).await?;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_member_is_stopped() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let r = b.create(&spec(IMAGE)).await?;
        b.start(&r).await?;
        running(&b, &r).await?;
        let id = container_of(&r)?;
        let paused = docker(["pause", id.as_str()]).await?;
        assert!(
            paused.status.success(),
            "{}",
            String::from_utf8_lossy(&paused.stderr)
        );
        b.stop(&r, Duration::from_secs(2)).await?;
        assert!(matches!(
            b.observe(&r).await?.state,
            ObservedState::Exited { .. }
        ));
        b.delete(&r).await?;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn docker_passes_the_lifecycle_on_a_real_engine() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let s = spec(IMAGE);
        lifecycle(
            &b,
            &install,
            &s,
            &trust("two"),
            Duration::from_secs(10),
            &Sleep(Duration::from_millis(100)),
            300,
            &Files(&b),
        )
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn docker_passes_the_survival_steps_on_a_real_engine() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let first =
            DockerBackend::new(config(&scratch, rootless)?, install, engine.clone(), Probe).await?;
        let next =
            DockerBackend::new(config(&scratch, rootless)?, install, engine.clone(), Probe).await?;
        survival(
            first,
            move || next,
            &install,
            &spec(IMAGE),
            &spec(IMAGE),
            Duration::from_secs(10),
            &Sleep(Duration::from_millis(100)),
            300,
            &Kill(engine),
        )
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_real_container_has_the_limits_mount_and_no_restart() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let mut s = spec(IMAGE);
        s.resource_groups = Some("{}".into());
        s.engine_config
            .push(("test.replaceGroups".into(), "true".into()));
        b.validate(&s).await?;
        let r = b.create(&s).await?;
        let id = container_of(&r)?;
        assert_eq!(
            inspect(&id, "{{.HostConfig.RestartPolicy.Name}}").await?,
            "no"
        );
        assert_eq!(
            inspect(
                &id,
                "{{.HostConfig.Memory}} {{.HostConfig.MemorySwap}} {{.HostConfig.NanoCpus}}"
            )
            .await?,
            format!("{0} {0} 500000000", 128 << 20)
        );
        let mounts = inspect(&id, "{{range .Mounts}}{{println .Destination .RW}}{{end}}").await?;
        let mut mounts: Vec<&str> = mounts.lines().filter(|l| !l.is_empty()).collect();
        mounts.sort_unstable();
        assert_eq!(
            mounts,
            [
                "/var/run/krishiv/groups true",
                "/var/run/krishiv/identity false"
            ]
        );
        assert_eq!(
            inspect(
                &id,
                &format!("{{{{index .Config.Labels \"{}\"}}}}", labels::MEMBER)
            )
            .await?,
            s.member_id.to_string()
        );
        assert_eq!(inspect(&id, "{{.HostConfig.CapDrop}}").await?, "[ALL]");
        assert_eq!(
            inspect(
                &id,
                "{{.HostConfig.LogConfig.Type}} {{index .HostConfig.LogConfig.Config \"max-size\"}}"
            )
            .await?,
            "local 10m"
        );
        if b.support().pids {
            assert_eq!(inspect(&id, "{{.HostConfig.PidsLimit}}").await?, "4096");
        }
        b.start(&r).await?;
        for _ in 0..300 {
            if b.observe(&r).await?.state == ObservedState::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let seen = b.observe(&r).await?;
        assert_eq!(seen.state, ObservedState::Running);
        assert_eq!(seen.reported_member, Some(s.member_id));
        // The member replaced its group file as the engine does (a file beside it, a rename), and locked its
        // directory: the delete below removes it all the same.
        let groups = b.dir(s.member_id).join("groups");
        assert_eq!(
            std::fs::metadata(&groups)?.permissions().mode() & 0o7777,
            0o500
        );
        assert_eq!(
            std::fs::read_to_string(groups.join("resource-groups.json"))?,
            "{\"replaced\": true}"
        );
        // The container's environment holds only what the image sets: nothing of `platformd`'s.
        let env = inspect(&id, "{{range .Config.Env}}{{println .}}{{end}}").await?;
        assert!(
            env.lines()
                .all(|l| !l.starts_with("HOME=") && !l.starts_with("CARGO")),
            "{env}"
        );
        b.delete(&r).await?;
        assert!(!b.dir(s.member_id).exists());
        assert_eq!(b.observe(&r).await?.state, ObservedState::Absent);
        Ok(())
    })
    .await
}

// The next host ports are held outside the engine, as another program on the host would. A rootless engine picks
// them all the same: its start fails, and a second start of the same container runs it with no network (29.1.3,
// seen in staging). A rootful engine passes over them, so there this shows only that the member is reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_is_reached_when_the_host_ports_picked_first_were_taken() -> TestResult {
    bounded(async {
        let Some(engine) = engine().await? else {
            return Ok(());
        };
        let rootless = engine.support().await?.rootless;
        let scratch = Scratch::new()?;
        let install = InstallId(fresh());
        let _cleanup = Cleanup(install);
        let b = DockerBackend::new(config(&scratch, rootless)?, install, engine, Probe).await?;
        let first = b.create(&spec(IMAGE)).await?;
        b.start(&first).await?;
        running(&b, &first).await?;
        let seen = b.observe(&first).await?;
        let address: SocketAddr = seen.address.ok_or("no address")?.parse()?;
        // A member takes two ports, one after the other, and a start tries three containers: two clashes, then room.
        let held: Vec<_> = (2..=3)
            .filter_map(|n| {
                let port = address.port().checked_add(n)?;
                std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()
            })
            .collect();
        let second = b.create(&spec(IMAGE)).await?;
        b.start(&second).await?;
        running(&b, &second).await?;
        let made = second
            .get("container")
            .and_then(serde_json::Value::as_str)
            .ok_or("no container")?;
        let now = inspect(&container_of(&second)?, "{{.Id}}").await?;
        eprintln!(
            "first at {address}, held {held:?}, made again: {}",
            now != made
        );
        b.delete(&second).await?;
        b.delete(&first).await?;
        assert_eq!(b.observe(&second).await?.state, ObservedState::Absent);
        Ok(())
    })
    .await
}
