// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend against the conformance suite, with real processes: a shell script stands in for
//! `krishiv server` (it ends on `SIGTERM`, keeps running on `SIGHUP`), and the readiness probe answers for the
//! admin ports the test registered.

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krishiv_platform_computes::backend::{
    BackendError, BackendRef, ClientEndpoints, ComputeBackend, DRAIN_KEY, EngineArtifact,
    InstallId, MemberId, MemberSize, MemberSpec, MemberToken, ObservedState, TrustMaterial,
    WriterLost,
};
use krishiv_platform_computes::conformance::{Crash, Inspect, Pause, lifecycle, survival};
use krishiv_platform_computes::local::{
    HELPER_BOUND, Identity, LocalBackend, LocalConfig, LocalUsers, ReadyProbe,
};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use uuid::Uuid;

/// A new id: the time, the pid and a counter (the crate's `uuid` has no random generator).
fn fresh() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
    Uuid::from_u128((nanos << 32) ^ (u128::from(std::process::id()) << 16) ^ n)
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A ready engine answers for its member once its script wrote `work/ready` (after its traps, so a `SIGHUP` never
/// meets a script that has none); the test registers each member's admin port after `create`.
#[derive(Clone, Default)]
struct Probe(Arc<Mutex<HashMap<u16, (MemberId, PathBuf)>>>);

impl Probe {
    fn expect(&self, r: &BackendRef, m: MemberId, ready: PathBuf) {
        let port = r
            .get("admin_port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok());
        if let (Some(port), Ok(mut g)) = (port, self.0.lock()) {
            g.insert(port, (m, ready));
        }
    }
}

impl ReadyProbe for Probe {
    async fn probe(&self, admin: SocketAddr, _member: MemberId) -> Option<Identity> {
        let (member, ready) = self.0.lock().ok()?.get(&admin.port()).cloned()?;
        ready.exists().then_some(Identity {
            member: Some(member),
        })
    }
}

struct Sleep;

impl Pause for Sleep {
    async fn pause(&self) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    fn start_refused(&self, step: &'static str, error: &BackendError) {
        eprintln!("{step}: refused, tried again: {error}");
    }
}

/// A test's own directory, removed when it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-local-{}", fresh()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    /// Under the target directory, on the disk file system rather than a `tmpfs` `/tmp`.
    fn on_disk() -> Result<Self, std::io::Error> {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("krishiv-local-{}", fresh()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn engine(dir: &Path, script: &str) -> Result<PathBuf, std::io::Error> {
    let path = dir.join("krishiv");
    fs::write(&path, script)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

/// Ends on TERM, ignores HUP; `$PWD` must be the member's `work/`.
const ENGINE: &str =
    "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\n: > ready\nwhile :; do sleep 0.05; done\n";

fn trust(tag: &str) -> TrustMaterial {
    TrustMaterial {
        verification_keys: format!("{{\"keys\":\"{tag}\"}}"),
        certificate_pem: format!("CERT {tag}"),
        private_key_pem: format!("KEY {tag}"),
        client_ca_pem: format!("CA {tag}"),
        member_token: MemberToken::new(format!("TOKEN {tag}")),
    }
}

fn spec(binary: &Path) -> MemberSpec {
    MemberSpec {
        member_id: MemberId(fresh()),
        org_id: fresh(),
        workspace_id: fresh(),
        compute_id: fresh(),
        owner_id: Uuid::from_u128(9),
        size: MemberSize {
            name: "small".into(),
            cpu_millis: 1000,
            memory_bytes: 1 << 30,
        },
        engine_version: "0.3.1".into(),
        engine: EngineArtifact::Binary(binary.to_path_buf()),
        spark_version: "4.2".into(),
        engine_config: vec![("krishiv.sql.shuffle.partitions".into(), "8".into())],
        resource_groups: None,
        environment_ref: None,
        run_as: None,
        trust: trust("one"),
    }
}

/// A port range of its own per test: `slot` (0 to 29) separates the tests of one run, which nextest runs as
/// processes side by side; the run's id (the pid outside nextest) separates two runs. All below 32768, Linux's
/// ephemeral range, so an outgoing connection elsewhere on the machine never takes a port a test counts on.
fn ports(slot: u16) -> std::ops::RangeInclusive<u16> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::env::var("NEXTEST_RUN_ID")
        .unwrap_or_else(|_| std::process::id().to_string())
        .hash(&mut h);
    // 39 runs of 320 ports (32 slots of 10) from 20,000: the highest ends at 32,479, below Linux's ephemeral
    // range (32,768 up).
    let run = u16::try_from(h.finish() % 39).unwrap_or(0);
    let base = 20_000 + run * 320 + slot * 10;
    base..=base + 9
}

fn config(root: &Path, slot: u16) -> LocalConfig {
    LocalConfig {
        root: root.join("computes"),
        ports: ports(slot),
        host: IpAddr::V4(Ipv4Addr::LOCALHOST),
        advertised_host: Some("localhost".into()),
        cgroup: None,
        local_users: None,
        log_writer: None,
    }
}

fn backend(
    root: &Path,
    slot: u16,
    install: InstallId,
    probe: &Probe,
) -> Result<LocalBackend<Probe>, BackendError> {
    LocalBackend::new(config(root, slot), install, probe.clone())
}

/// A backend whose `create` registers the probe's answer first: the suite calls `create` itself.
async fn created(
    b: &LocalBackend<Probe>,
    probe: &Probe,
    s: &MemberSpec,
) -> Result<BackendRef, BackendError> {
    let r = b.create(s).await?;
    let ready = b
        .config()
        .root
        .join(s.member_id.to_string())
        .join("work")
        .join("ready");
    probe.expect(&r, s.member_id, ready);
    Ok(r)
}

/// Waits until the member is ready (its script set its traps).
async fn running(b: &LocalBackend<Probe>, r: &BackendRef) -> TestResult {
    for _ in 0..200 {
        if b.observe(r).await?.state == ObservedState::Running {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("the member never became ready".into())
}

#[tokio::test]
async fn local_passes_the_lifecycle() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 0, install, &probe)?;
    let s = spec(&bin);
    created(&b, &probe, &s).await?;
    let caps = lifecycle(
        &b,
        &install,
        &s,
        &trust("two"),
        Duration::from_secs(5),
        &Sleep,
        100,
        &Files(&b),
    )
    .await?;
    // No wall between a member's code and `platformd` in this form, and the capabilities say so.
    assert!(!caps.separates_customer_code && !caps.limits_enforced);
    Ok(())
}

/// Reads the member's identity directory and pid from outside the backend's calls.
struct Files<'a>(&'a LocalBackend<Probe>);

impl Inspect for Files<'_> {
    async fn trust(&self, r: &BackendRef) -> Option<TrustMaterial> {
        let member = r.get("member").and_then(Value::as_str)?;
        let dir = self.0.config().root.join(member).join("identity");
        let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
        Some(TrustMaterial {
            verification_keys: read("verification-keys.json")?,
            certificate_pem: read("cert.pem")?,
            private_key_pem: read("key.pem")?,
            client_ca_pem: read("client-ca.pem")?,
            member_token: MemberToken::new(read("token")?),
        })
    }

    async fn process(&self, r: &BackendRef) -> Option<String> {
        self.0.pid(r).await.ok().flatten().map(|p| p.to_string())
    }
}

struct Kill<'a>(&'a LocalBackend<Probe>);

impl Crash for Kill<'_> {
    async fn crash(&self, r: &BackendRef) {
        if let Ok(Some(pid)) = self.0.pid(r).await
            && let Some(pid) = Pid::from_raw(pid)
        {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

#[tokio::test]
async fn local_passes_the_survival_steps() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = backend(&scratch.0, 1, install, &probe)?;
    let (one, two) = (spec(&bin), spec(&bin));
    created(&first, &probe, &one).await?;
    // The crasher needs a backend of its own over the same directory: the suite moves `first` and makes `next`.
    let watcher = backend(&scratch.0, 1, install, &probe)?;
    let next = backend(&scratch.0, 1, install, &probe)?;
    // The second member's ports are picked by `next`; register them when it creates (the suite creates it).
    let r2 = created(&watcher, &probe, &two).await?;
    survival(
        first,
        move || next,
        &install,
        &one,
        &two,
        Duration::from_secs(5),
        &Sleep,
        100,
        &Kill(&watcher),
    )
    .await?;
    assert_eq!(watcher.observe(&r2).await?.state, ObservedState::Absent);
    Ok(())
}

#[tokio::test]
async fn a_member_clients_cannot_reach_has_no_client_address() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let mut c = config(&scratch.0, 2);
    c.advertised_host = None;
    let b = LocalBackend::new(c, InstallId(fresh()), probe.clone())?;
    let r = created(&b, &probe, &spec(&bin)).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let seen = b.observe(&r).await?;
    assert!(seen.address.is_some());
    assert_eq!(seen.client_endpoints, ClientEndpoints::default());
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn a_member_starts_with_its_ports_trust_files_and_no_inherited_environment() -> TestResult {
    let scratch = Scratch::new()?;
    // Prints its arguments and environment, then waits.
    let bin = engine(
        &scratch.0,
        "#!/bin/sh\necho \"$@\" > args.txt\nenv > env.txt\ntrap 'exit 0' TERM\ntrap ':' HUP\n: > ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 2, install, &probe)?.with_compute_internal("http://127.0.0.1:7443");
    let mut s = spec(&bin);
    // The compute-internal address's stand-in resolves to the backend's (J6-E4).
    s.engine_config.push((
        "krishiv.catalog.samples.uri".into(),
        "<compute-internal-url>/internal/compute/v1/iceberg".into(),
    ));
    // The client trust anchor's stand-in resolves to the file the backend writes (HQ1-2's `MemberTrust`).
    s.engine_config
        .push(("krishiv.auth.clientCa".into(), "file:<client-ca>".into()));
    // So does the member token's (an Iceberg REST catalog reads it per request).
    s.engine_config.push((
        "krishiv.catalog.samples.token".into(),
        "file:<member-token>".into(),
    ));
    let r = created(&b, &probe, &s).await?;
    let connect = r.get("connect_port").and_then(Value::as_u64).unwrap_or(0);
    let admin = r.get("admin_port").and_then(Value::as_u64).unwrap_or(0);
    assert!(connect > 0 && admin > 0 && connect != admin, "{r:?}");

    let dir = scratch.0.join("computes").join(s.member_id.to_string());
    let identity = dir.join("identity");
    assert_eq!(fs::read_to_string(identity.join("key.pem"))?, "KEY one");
    assert_eq!(
        fs::metadata(identity.join("key.pem"))?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::metadata(&identity)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::read_to_string(identity.join("client-ca.pem"))?,
        "CA one"
    );
    assert_eq!(
        fs::metadata(identity.join("client-ca.pem"))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    b.start(&r).await?;
    let work = dir.join("work");
    let mut tries = 0;
    while !(work.join("args.txt").exists() && work.join("env.txt").exists()) && tries < 200 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        tries += 1;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let args = fs::read_to_string(work.join("args.txt"))?;
    assert!(
        args.starts_with(&format!(
            "server --host 127.0.0.1 --port {admin} --connect-port {connect} "
        )),
        "{args}"
    );
    assert!(
        args.contains(&format!(
            "krishiv.server.tls.keyFile={}",
            identity.join("key.pem").display()
        )),
        "{args}"
    );
    assert!(
        args.contains("--conf krishiv.sql.shuffle.partitions=8"),
        "{args}"
    );
    // No cgroup tells the engine its size (1 GiB): 80% of it is its pool, not 80% of the machine.
    assert_eq!(args.matches("krishiv.memory.limit=").count(), 1, "{args}");
    assert!(
        args.contains("--conf krishiv.memory.limit=858993456 "),
        "{args}"
    );
    assert!(
        args.contains(&format!(
            "--conf krishiv.auth.clientCa=file:{}",
            identity.join("client-ca.pem").display()
        )),
        "{args}"
    );
    assert!(
        args.contains(&format!(
            "--conf krishiv.catalog.samples.token=file:{}",
            identity.join("token").display()
        )),
        "{args}"
    );
    assert!(
        args.contains(
            "--conf krishiv.catalog.samples.uri=http://127.0.0.1:7443/internal/compute/v1/iceberg"
        ),
        "{args}"
    );
    let env = fs::read_to_string(work.join("env.txt"))?;
    for line in env.lines() {
        let name = line.split('=').next().unwrap_or("");
        assert!(
            ["PATH", "HOME", "PWD", "SHLVL", "_", "OLDPWD"].contains(&name),
            "inherited {line}"
        );
    }

    running(&b, &r).await?;
    // A second start of a running member is a no-op; a rotation rewrites the files and keeps it running.
    b.start(&r).await?;
    b.update_trust(&r, &trust("two")).await?;
    assert_eq!(fs::read_to_string(identity.join("key.pem"))?, "KEY two");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.observe(&r).await?.state, ObservedState::Running);

    b.stop(&r, Duration::from_secs(5)).await?;
    let ended = b.observe(&r).await?;
    assert_eq!(ended.state, ObservedState::Exited { code: Some(0) });
    // One member is one process lifetime.
    assert!(matches!(
        b.start(&r).await,
        Err(BackendError::Invalid { .. })
    ));
    b.delete(&r).await?;
    assert!(!dir.exists());
    Ok(())
}

/// An engine that refuses a setting ends at once: the observation carries what it wrote. One that was ready and
/// then ended does not: customer code may have written that.
#[tokio::test]
async fn a_member_that_ends_before_it_is_ready_reports_its_last_output() -> TestResult {
    let scratch = Scratch::new()?;
    let refuses = engine(
        &scratch.0,
        "#!/bin/sh\necho 'krishiv server: no such config' >&2\nexit 1\n",
    )?;
    // Nothing ever listens, so the range only has to be outside every slot's.
    let config = LocalConfig {
        ports: 19_990..=19_999,
        ..config(&scratch.0, 0)
    };
    let b = LocalBackend::new(config, InstallId(fresh()), Probe::default())?;
    let r = b.create(&spec(&refuses)).await?;
    b.start(&r).await?;
    let mut seen = b.observe(&r).await?;
    for _ in 0..100 {
        if !seen.state.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen = b.observe(&r).await?;
    }
    assert_eq!(seen.state, ObservedState::Exited { code: Some(1) });
    assert_eq!(
        seen.last_output.as_deref(),
        Some("krishiv server: no such config")
    );
    b.delete(&r).await?;
    Ok(())
}

/// With a log writer, the same: the last lines come from the member's log ring, read once the writer drained it.
#[tokio::test]
async fn a_member_that_ends_before_it_is_ready_reports_its_last_output_from_its_log_ring()
-> TestResult {
    let scratch = Scratch::new()?;
    let refuses = engine(
        &scratch.0,
        "#!/bin/sh\necho 'starting'\necho 'krishiv server: no such config' >&2\nexit 1\n",
    )?;
    let config = LocalConfig {
        ports: 19_980..=19_989,
        ..writer_config(&scratch.0, 0)
    };
    let b = LocalBackend::new(config, InstallId(fresh()), Probe::default())?;
    let r = b.create(&spec(&refuses)).await?;
    b.start(&r).await?;
    let mut seen = b.observe(&r).await?;
    for _ in 0..100 {
        if !seen.state.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen = b.observe(&r).await?;
    }
    assert_eq!(seen.state, ObservedState::Exited { code: Some(1) });
    // The first observation of the end already has them: that is the one a failure keeps.
    assert_eq!(
        seen.last_output.as_deref(),
        Some("starting; krishiv server: no such config")
    );
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn signal_stop_delivers_term_and_does_not_wait_for_the_end() -> TestResult {
    let scratch = Scratch::new()?;
    // Drains for 0.5 s on TERM, then ends by itself.
    let bin = engine(
        &scratch.0,
        "#!/bin/sh\ntrap ': > got_term; sleep 0.5; exit 0' TERM\n: > ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 11, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let work = b.config().root.join(s.member_id.to_string()).join("work");
    let asked = std::time::Instant::now();
    b.signal_stop(&r).await?;
    assert!(
        asked.elapsed() < Duration::from_millis(400),
        "{:?}",
        asked.elapsed()
    );
    assert!(
        b.observe(&r).await?.state.is_alive(),
        "it drains, nothing waited for its end"
    );
    let mut ended = None;
    for _ in 0..300 {
        let o = b.observe(&r).await?;
        if !o.state.is_alive() {
            ended = Some(o.state);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        ended,
        Some(ObservedState::Exited { code: Some(0) }),
        "it ended by itself"
    );
    assert!(work.join("got_term").exists(), "the engine saw TERM");
    // Nothing runs any more: a second signal is a no-op.
    b.signal_stop(&r).await?;
    b.delete(&r).await?;
    assert!(matches!(
        b.signal_stop(&r).await,
        Err(BackendError::NotFound(_))
    ));
    Ok(())
}

#[tokio::test]
async fn stop_kills_after_the_grace_and_records_the_signal() -> TestResult {
    let scratch = Scratch::new()?;
    // Ignores TERM.
    let bin = engine(
        &scratch.0,
        "#!/bin/sh\ntrap '' TERM\n: > ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 3, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    b.stop(&r, Duration::from_millis(200)).await?;
    let ended = b.observe(&r).await?;
    // Killed by a signal: no exit code.
    assert_eq!(ended.state, ObservedState::Exited { code: None });
    assert!(ended.finished_at.is_some());
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn refusals() -> TestResult {
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 4, install, &probe)?;

    let mut image = spec(&scratch.0);
    image.engine = EngineArtifact::Image("sha256:abc".into());
    assert!(matches!(
        b.validate(&image).await,
        Err(BackendError::Invalid { .. })
    ));
    let missing = spec(&scratch.0.join("no-such-binary"));
    assert!(matches!(
        b.validate(&missing).await,
        Err(BackendError::Invalid { .. })
    ));
    let plain = scratch.0.join("plain");
    fs::write(&plain, "x")?;
    assert!(matches!(
        b.validate(&spec(&plain)).await,
        Err(BackendError::Invalid { .. })
    ));

    // Five members fill a range of ten ports; the sixth is refused, retryably.
    let bin = engine(&scratch.0, ENGINE)?;
    for _ in 0..5 {
        b.create(&spec(&bin)).await?;
    }
    match b.create(&spec(&bin)).await {
        Err(e @ BackendError::Unavailable { .. }) => {
            assert!(e.to_string().contains("port_range_exhausted"))
        }
        other => return Err(format!("a full range answered {other:?}").into()),
    }

    // Another install's backend over the same directory neither lists nor touches these members.
    let other = backend(&scratch.0, 4, InstallId(fresh()), &probe)?;
    assert!(other.list(&InstallId(fresh())).await?.is_empty());
    let (_, r) = b
        .list(&install)
        .await?
        .into_iter()
        .next()
        .ok_or("no member")?;
    assert!(matches!(
        other.observe(&r).await,
        Err(BackendError::ForeignRef { .. })
    ));

    // A reference whose ports were changed is not this member's.
    let mut forged = r.as_object().clone();
    forged.insert("admin_port".into(), Value::from(1));
    assert!(matches!(
        b.observe(&BackendRef::from_object(forged)).await,
        Err(BackendError::ForeignRef { .. })
    ));
    Ok(())
}

/// Whether a process runs (a zombie does not), from `/proc`.
fn runs(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|t| {
        t.rfind(')')
            .and_then(|i| t[i + 1..].split_ascii_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X")
    })
}

/// The pid a member's script wrote to `work/<name>`, once it is there.
async fn written_pid(work: &Path, name: &str) -> Result<i32, Box<dyn std::error::Error>> {
    for _ in 0..200 {
        if let Ok(text) = fs::read_to_string(work.join(name))
            && let Ok(pid) = text.trim().parse()
        {
            return Ok(pid);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("no {name}").into())
}

/// Waits up to 2 s for a process to be gone.
async fn gone(pid: i32) -> bool {
    for _ in 0..200 {
        if !runs(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

fn work_dir(b: &LocalBackend<Probe>, s: &MemberSpec) -> PathBuf {
    b.config().root.join(s.member_id.to_string()).join("work")
}

#[tokio::test]
async fn a_trust_renewal_signals_the_engine_alone() -> TestResult {
    let scratch = Scratch::new()?;
    // A child with no handler, started before `ready`: `SIGHUP` would end it.
    let bin = engine(
        &scratch.0,
        "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\nsleep 1000 &\necho $! > child.pid\n: > ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 5, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let child = written_pid(&work_dir(&b, &s), "child.pid").await?;
    b.update_trust(&r, &trust("two")).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(runs(child), "the renewal ended the engine's child");
    let identity = b
        .config()
        .root
        .join(s.member_id.to_string())
        .join("identity");
    b.renew_token(&r, &trust("three").member_token).await?;
    assert_eq!(fs::read_to_string(identity.join("token"))?, "TOKEN three");
    assert_eq!(fs::read_to_string(identity.join("key.pem"))?, "KEY two");
    assert_eq!(b.observe(&r).await?.state, ObservedState::Running);
    b.stop(&r, Duration::from_secs(5)).await?;
    assert!(gone(child).await, "the stop left the engine's child");
    b.delete(&r).await?;
    Ok(())
}

/// The engine ends on `TERM`; its child ignores `TERM` and outlives it unless the group is killed.
const STUBBORN_CHILD: &str = "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\nsh -c \"trap '' TERM; exec sleep 1000\" &\necho $! > child.pid\n: > ready\nwhile :; do sleep 0.05; done\n";

#[tokio::test]
async fn stop_ends_a_child_that_ignores_term() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, STUBBORN_CHILD)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 6, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let child = written_pid(&work_dir(&b, &s), "child.pid").await?;
    b.stop(&r, Duration::from_secs(5)).await?;
    assert_eq!(
        b.observe(&r).await?.state,
        ObservedState::Exited { code: Some(0) }
    );
    assert!(
        gone(child).await,
        "a child that ignores TERM outlived the stop"
    );
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn a_crash_and_delete_end_the_engines_children() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, STUBBORN_CHILD)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 7, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let child = written_pid(&work_dir(&b, &s), "child.pid").await?;
    Kill(&b).crash(&r).await;
    let mut seen = b.observe(&r).await?;
    for _ in 0..200 {
        if !seen.state.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        seen = b.observe(&r).await?;
    }
    assert_eq!(seen.state, ObservedState::Exited { code: None });
    b.delete(&r).await?;
    assert!(
        gone(child).await,
        "the engine's child outlived its crash and delete"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_leave_one_process() -> TestResult {
    let scratch = Scratch::new()?;
    // Each process of the member appends its pid.
    let bin = engine(
        &scratch.0,
        "#!/bin/sh\necho $$ >> starts.txt\ntrap 'exit 0' TERM\ntrap ':' HUP\n: > ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = Arc::new(backend(&scratch.0, 8, install, &probe)?);
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (b, r) = (Arc::clone(&b), r.clone());
        tasks.push(tokio::spawn(async move { b.start(&r).await }));
    }
    for t in tasks {
        t.await??;
    }
    running(&b, &r).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let starts = fs::read_to_string(work_dir(&b, &s).join("starts.txt"))?;
    let pid = b.pid(&r).await?.ok_or("no pid")?;
    assert_eq!(starts.lines().collect::<Vec<_>>(), vec![pid.to_string()]);
    b.stop(&r, Duration::from_secs(5)).await?;
    b.delete(&r).await?;
    Ok(())
}

/// Opus review 6749c958e, finding 1: a create whose answer was lost left the object with no user; the retry
/// after the install set `compute.local_users` asks for one. It is refused, not answered with the object's
/// reference, and the object is left as it was.
#[tokio::test]
async fn a_create_with_another_user_than_the_objects_is_refused_and_leaves_it() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 4, install, &probe)?;
    let mut s = spec(&bin);
    let r = b.create(&s).await?;
    let file = b
        .config()
        .root
        .join(s.member_id.to_string())
        .join("member.json");
    let before = fs::read(&file)?;
    assert_eq!(
        b.create(&s).await?,
        r,
        "a retry with the same spec is the same object"
    );
    s.run_as = Some(61_000);
    let refused = b.create(&s).await;
    assert!(
        matches!(&refused, Err(BackendError::Invalid { reason }) if reason.contains("a new start is a new member")),
        "{refused:?}"
    );
    assert_eq!(fs::read(&file)?, before);
    Ok(())
}

/// A group document, as the backend sees it: text it writes whole.
const GROUPS: &str = r#"{"rootGroups":[]}"#;

#[tokio::test]
async fn a_member_gets_a_group_file_of_its_own_that_its_spec_cannot_move() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let b = LocalBackend::new(config(&scratch.0, 4), InstallId(fresh()), Probe::default())?;
    let setting = "krishiv.workload.resourceGroups.file";
    let mut s = spec(&bin);
    s.resource_groups = Some(GROUPS.into());
    s.engine_config.push((setting.into(), "/elsewhere".into()));
    let r = b.create(&s).await?;

    let dir = b.config().root.join(s.member_id.to_string());
    let file = dir.join("resource-groups.json");
    assert_eq!(fs::read_to_string(&file)?, GROUPS);
    assert_eq!(
        fs::metadata(&file)?.permissions().mode() & 0o7777,
        0o600,
        "the engine replaces it, and nobody else reads it"
    );
    let member: Value = serde_json::from_slice(&fs::read(dir.join("member.json"))?)?;
    let text = member.to_string();
    assert_eq!(text.matches(setting).count(), 1, "{text}");
    assert!(
        text.contains(&format!("{setting}={}", file.display())),
        "{text}"
    );
    b.delete(&r).await?;
    assert!(!dir.exists());

    // Without a document the engine has no group file, and the spec's own setting stays.
    let mut s = spec(&bin);
    s.engine_config.push((setting.into(), "/elsewhere".into()));
    let r = b.create(&s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    assert!(!dir.join("resource-groups.json").exists());
    let text = fs::read_to_string(dir.join("member.json"))?;
    assert!(text.contains(&format!("{setting}=/elsewhere")), "{text}");
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn half_objects_are_deleted_and_swept() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 9, install, &probe)?;

    // A delete cut short after `member.json`: the retry removes the rest.
    let s = spec(&bin);
    let r = b.create(&s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    fs::remove_file(dir.join("member.json"))?;
    assert!(b.list(&install).await?.is_empty());
    b.delete(&r).await?;
    assert!(!dir.exists(), "a half object outlived its delete");

    // A member file that no longer parses does not block the delete.
    let s = spec(&bin);
    let r = b.create(&s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    fs::write(dir.join("member.json"), "{not json")?;
    b.delete(&r).await?;
    assert!(!dir.exists());

    // A state file that does not read: the object is removed, and the error says the process was unknown.
    let s = spec(&bin);
    let r = b.create(&s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    fs::write(dir.join("state.json"), "[]")?;
    match b.delete(&r).await {
        Err(e @ BackendError::Unavailable { .. }) => {
            assert!(e.to_string().contains("unknown"), "{e}");
        }
        other => return Err(format!("an unreadable state answered {other:?}").into()),
    }
    assert!(!dir.exists());
    b.delete(&r).await?;

    // A create cut short before `member.json`: kept while young, swept once past the grace.
    let half = fresh();
    fs::create_dir_all(b.config().root.join(half.to_string()).join("identity"))?;
    let again = backend(&scratch.0, 9, install, &probe)?;
    assert!(b.config().root.join(half.to_string()).exists());
    assert_eq!(
        again.sweep_half_objects(Duration::ZERO)?.removed,
        vec![MemberId(half)]
    );
    assert!(!b.config().root.join(half.to_string()).exists());
    Ok(())
}

/// A setting naming `<client-ca>` without a client trust anchor is refused by name.
#[tokio::test]
async fn a_client_ca_setting_without_an_anchor_is_refused() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = backend(&scratch.0, 10, InstallId(fresh()), &probe)?;
    let mut s = spec(&bin);
    s.trust.client_ca_pem = String::new();
    s.engine_config
        .push(("krishiv.auth.clientCa".into(), "file:<client-ca>".into()));
    for refused in [b.validate(&s).await.err(), b.create(&s).await.err()] {
        assert!(
            matches!(&refused, Some(BackendError::Invalid { reason }) if reason.contains("krishiv.auth.clientCa")),
            "{refused:?}"
        );
    }
    s.engine_config.clear();
    b.validate(&s).await?;
    Ok(())
}

/// J6-E4: a setting naming `<compute-internal-url>` on a backend given no compute-internal address is refused by
/// name; with one it is valid.
#[tokio::test]
async fn a_compute_internal_setting_without_an_address_is_refused() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = backend(&scratch.0, 14, InstallId(fresh()), &probe)?;
    let mut s = spec(&bin);
    s.engine_config.push((
        "krishiv.catalog.samples.uri".into(),
        "<compute-internal-url>/internal/compute/v1/iceberg".into(),
    ));
    for refused in [b.validate(&s).await.err(), b.create(&s).await.err()] {
        assert!(
            matches!(&refused, Some(BackendError::Invalid { reason }) if reason.contains("krishiv.catalog.samples.uri")),
            "{refused:?}"
        );
    }
    let b = b.with_compute_internal("http://127.0.0.1:7443");
    b.validate(&s).await?;
    Ok(())
}

#[tokio::test]
async fn an_engine_setting_key_with_an_equals_sign_is_refused() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = backend(&scratch.0, 10, InstallId(fresh()), &probe)?;
    for key in ["krishiv.server.tls.certFile=/x", "a b", ""] {
        let mut s = spec(&bin);
        s.engine_config.push((key.into(), "v".into()));
        assert!(
            matches!(b.validate(&s).await, Err(BackendError::Invalid { .. })),
            "{key:?}"
        );
        assert!(
            matches!(b.create(&s).await, Err(BackendError::Invalid { .. })),
            "{key:?}"
        );
    }
    Ok(())
}

/// Directories customer code made unremovable for `platformd`'s user (a `0500` and a `0000` directory holding a
/// file), and a symlink to a directory outside the member that the permission walk must not follow.
fn booby_trap(work: &Path, outside: &Path) -> TestResult {
    for (name, mode) in [("ro", 0o500), ("none", 0o000)] {
        let d = work.join(name);
        fs::create_dir_all(d.join("deeper"))?;
        fs::write(d.join("f"), "x")?;
        fs::write(d.join("deeper").join("g"), "y")?;
        fs::set_permissions(d.join("deeper"), fs::Permissions::from_mode(0o500))?;
        fs::set_permissions(&d, fs::Permissions::from_mode(mode))?;
    }
    std::os::unix::fs::symlink(outside, work.join("link"))?;
    Ok(())
}

/// Root ignores the modes these tests rely on.
fn as_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[tokio::test]
async fn delete_removes_what_customer_code_made_unremovable() -> TestResult {
    if as_root() {
        return Ok(());
    }
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 0, install, &probe)?;
    let s = spec(&bin);
    let r = b.create(&s).await?;
    let outside = scratch.0.join("outside");
    fs::create_dir_all(&outside)?;
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o500))?;
    booby_trap(&work_dir(&b, &s), &outside)?;
    b.delete(&r).await?;
    assert!(!b.config().root.join(s.member_id.to_string()).exists());
    assert_eq!(
        fs::metadata(&outside)?.permissions().mode() & 0o777,
        0o500,
        "the walk followed the symlink"
    );
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[tokio::test]
async fn a_half_object_customer_code_made_unremovable_is_swept_and_new_starts() -> TestResult {
    if as_root() {
        return Ok(());
    }
    let scratch = Scratch::new()?;
    let probe = Probe::default();
    let install = InstallId(fresh());
    let b = backend(&scratch.0, 1, install, &probe)?;
    let half = fresh();
    let work = b.config().root.join(half.to_string()).join("work");
    fs::create_dir_all(&work)?;
    let outside = scratch.0.join("outside");
    fs::create_dir_all(&outside)?;
    booby_trap(&work, &outside)?;
    let sweep = b.sweep_half_objects(Duration::ZERO)?;
    assert_eq!(
        (sweep.removed, sweep.kept),
        (vec![MemberId(half)], Vec::new())
    );
    let again = backend(&scratch.0, 1, install, &probe)?;
    assert!(again.start_sweep().kept.is_empty());
    Ok(())
}

/// The processes running `bin` (the shell that reads the script names it; its `sleep`s do not).
fn engine_processes(bin: &Path) -> usize {
    let want = bin.as_os_str().as_encoded_bytes();
    fs::read_dir("/proc").map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.parse::<u32>().is_ok())
            })
            .filter(|e| {
                fs::read(e.path().join("cmdline"))
                    .is_ok_and(|c| c.split(|b| *b == 0).any(|arg| arg == want))
                    && fs::read_to_string(e.path().join("stat")).is_ok_and(|t| {
                        t.rfind(')')
                            .and_then(|i| t[i + 1..].split_ascii_whitespace().next())
                            .is_some_and(|st| st != "Z")
                    })
            })
            .count()
    })
}

async fn engine_processes_become(bin: &Path, n: usize) -> bool {
    for _ in 0..200 {
        if engine_processes(bin) == n {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn a_start_whose_state_cannot_be_written_leaves_no_process() -> TestResult {
    if as_root() {
        return Ok(());
    }
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = backend(&scratch.0, 2, install, &probe)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    // `state.json` is written in the member directory: make that fail after the spawn.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))?;
    let failed = b.start(&r).await;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    assert!(
        matches!(failed, Err(BackendError::Unavailable { .. })),
        "{failed:?}"
    );
    assert!(
        engine_processes_become(&bin, 0).await,
        "the unrecorded process outlived the failed start"
    );
    // The retry starts exactly one.
    b.start(&r).await?;
    running(&b, &r).await?;
    assert!(engine_processes_become(&bin, 1).await);
    b.stop(&r, Duration::from_secs(5)).await?;
    b.delete(&r).await?;
    Ok(())
}

/// Fable review 7b1607ffc, finding 2: a start that fails after its engine was spawned (here `state.json` cannot be
/// written) keeps the writer's ring, which holds the output of an engine that ran as the member, and the retry is
/// refused as started before instead of removing that ring and starting again.
#[tokio::test]
async fn a_start_that_fails_after_its_engine_spawned_keeps_the_ring_and_its_retry_is_refused()
-> TestResult {
    if as_root() {
        return Ok(());
    }
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = LocalBackend::new(
        writer_config(&scratch.0, 31),
        InstallId(fresh()),
        probe.clone(),
    )?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    // `state.json` is written through `.state.json.<pid>.<n>.tmp`, `n` a count of this process's writes (nextest
    // runs each test in a process of its own): with each such name a directory, the write fails after the spawn.
    let blocked: Vec<PathBuf> = (0..2000)
        .map(|n| dir.join(format!(".state.json.{}.{n}.tmp", std::process::id())))
        .collect();
    for p in &blocked {
        fs::create_dir(p)?;
    }
    let failed = b.start(&r).await;
    for p in &blocked {
        fs::remove_dir(p)?;
    }
    assert!(
        matches!(&failed, Err(BackendError::Unavailable { reason }) if reason.contains("write state")),
        "{failed:?}"
    );
    assert!(
        engine_processes_become(&bin, 0).await,
        "the unrecorded process outlived the failed start"
    );
    assert!(
        dir.join("logs").is_dir(),
        "the ring of an engine that ran is kept"
    );

    let retried = b.start(&r).await;
    assert!(
        matches!(&retried, Err(BackendError::Invalid { reason }) if reason.contains("started before")),
        "{retried:?}"
    );
    assert!(dir.join("logs").is_dir());
    assert_eq!(engine_processes(&bin), 0);
    b.delete(&r).await?;
    assert!(!dir.exists());
    Ok(())
}

// The cgroup form. These need a cgroup v2 directory this user owns with the `memory` and `pids` controllers
// enabled for its children, named by `KRISHIV_PLATFORM_TEST_CGROUP` (on a systemd machine: `mkdir
// /sys/fs/cgroup/user.slice/user-$UID.slice/user@$UID.service/krishiv-test` and `echo '+memory +pids +cpu' >
// .../krishiv-test/cgroup.subtree_control`, or run them under `.github/scripts/with-test-cgroup.sh`, as CI does);
// without it they pass with a note, except where `CI` is set: there a missing subtree fails them, so a lost setup
// step cannot turn them off. Each test makes a cgroup of its own below it, the backend's subtree, removed when
// the test ends.

/// A test's delegated subtree, removed (after `cgroup.kill`) when it ends.
struct TestCgroup(PathBuf);

impl TestCgroup {
    fn new(test: &str) -> Result<Option<Self>, std::io::Error> {
        let Ok(base) = std::env::var("KRISHIV_PLATFORM_TEST_CGROUP") else {
            if std::env::var_os("CI").is_some() {
                return Err(std::io::Error::other(format!(
                    "{test}: CI is set and KRISHIV_PLATFORM_TEST_CGROUP is not: run the cgroup-form tests under \
                     .github/scripts/with-test-cgroup.sh"
                )));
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

fn cgroup_populated(dir: &Path) -> bool {
    fs::read_to_string(dir.join("cgroup.events"))
        .is_ok_and(|e| e.lines().any(|l| l == "populated 1"))
}

/// Removes `dir` and the cgroups below it, deepest first.
fn remove_cgroups(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                remove_cgroups(&entry.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

impl Drop for TestCgroup {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("cgroup.kill"), "1");
        for _ in 0..200 {
            if !cgroup_populated(&self.0) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        remove_cgroups(&self.0);
    }
}

fn cgroup_backend(
    root: &Path,
    slot: u16,
    install: InstallId,
    probe: &Probe,
    cgroup: &TestCgroup,
) -> Result<LocalBackend<Probe>, BackendError> {
    let mut c = config(root, slot);
    c.cgroup = Some(cgroup.0.clone());
    LocalBackend::new(c, install, probe.clone())
}

/// The member's cgroup, below its install's level (`i-<install>`).
fn member_cgroup(cgroup: &TestCgroup, install: InstallId, s: &MemberSpec) -> PathBuf {
    cgroup
        .0
        .join(format!("i-{}", install.0))
        .join(format!("m-{}", s.member_id))
}

fn in_cgroup(dir: &Path, pid: i32) -> bool {
    fs::read_to_string(dir.join("cgroup.procs"))
        .is_ok_and(|p| p.lines().any(|l| l.trim().parse() == Ok(pid)))
}

#[tokio::test]
async fn a_subtree_that_is_not_a_cgroup_is_refused() -> TestResult {
    let scratch = Scratch::new()?;
    let mut c = config(&scratch.0, 12);
    c.cgroup = Some(scratch.0.clone());
    let refused = LocalBackend::new(c, InstallId(fresh()), Probe::default()).err();
    assert!(
        matches!(&refused, Some(BackendError::Invalid { .. })),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn cgroup_form_passes_the_lifecycle() -> TestResult {
    let Some(cg) = TestCgroup::new("cgroup_form_passes_the_lifecycle")? else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = cgroup_backend(&scratch.0, 12, install, &probe, &cg)?;
    let s = spec(&bin);
    created(&b, &probe, &s).await?;
    let caps = lifecycle(
        &b,
        &install,
        &s,
        &trust("two"),
        Duration::from_secs(5),
        &Sleep,
        100,
        &Files(&b),
    )
    .await?;
    assert!(caps.limits_enforced && caps.survives_platformd_restart);
    assert!(!caps.separates_customer_code, "no user range yet");
    assert!(
        !member_cgroup(&cg, install, &s).exists(),
        "delete left the cgroup"
    );
    Ok(())
}

#[tokio::test]
async fn a_member_runs_in_its_cgroup_with_the_sizes_limits() -> TestResult {
    let Some(cg) = TestCgroup::new("a_member_runs_in_its_cgroup_with_the_sizes_limits")? else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = cgroup_backend(&scratch.0, 13, install, &probe, &cg)?;
    let mut s = spec(&bin);
    s.size.memory_bytes = 256 << 20;
    s.size.cpu_millis = 1500;
    let r = created(&b, &probe, &s).await?;
    assert!(
        !member_cgroup(&cg, install, &s).exists(),
        "the cgroup is made at start, not at create"
    );
    b.start(&r).await?;
    running(&b, &r).await?;
    let dir = member_cgroup(&cg, install, &s);
    let read = |name: &str| fs::read_to_string(dir.join(name)).map(|v| v.trim().to_owned());
    assert_eq!(read("memory.max")?, (256u64 << 20).to_string());
    assert_eq!(read("memory.oom.group")?, "1");
    if dir.join("memory.swap.max").exists() {
        assert_eq!(read("memory.swap.max")?, "0");
    }
    if dir.join("cpu.max").exists() {
        assert_eq!(read("cpu.max")?, "150000 100000");
    }
    let pid = b.pid(&r).await?.ok_or("no pid")?;
    assert!(in_cgroup(&dir, pid), "the engine is not in its cgroup");
    // The trampoline `exec`s the engine: the pid in the cgroup runs the engine script, not the shell.
    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))?;
    assert!(
        String::from_utf8_lossy(&cmdline).contains(&bin.display().to_string())
            && !String::from_utf8_lossy(&cmdline).contains("cgroup.procs"),
        "{cmdline:?}"
    );
    b.stop(&r, Duration::from_secs(5)).await?;
    b.delete(&r).await?;
    assert!(!dir.exists());
    Ok(())
}

#[tokio::test]
async fn cgroup_form_passes_the_survival_steps() -> TestResult {
    cgroup_survival("cgroup_form_passes_the_survival_steps", false).await
}

/// The survival steps with log writers: the adopted member's writer is ended through its own cgroup.
#[tokio::test]
async fn cgroup_form_passes_the_survival_steps_with_the_log_writer() -> TestResult {
    cgroup_survival(
        "cgroup_form_passes_the_survival_steps_with_the_log_writer",
        true,
    )
    .await
}

async fn cgroup_survival(test: &str, log_writer: bool) -> TestResult {
    let Some(cg) = TestCgroup::new(test)? else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let slot = if log_writer { 15 } else { 14 };
    let backend = || {
        let mut c = config(&scratch.0, slot);
        c.cgroup = Some(cg.0.clone());
        if log_writer {
            c.log_writer = Some(PathBuf::from(LOG_WRITER));
        }
        LocalBackend::new(c, install, probe.clone())
    };
    let first = backend()?;
    let (one, two) = (spec(&bin), spec(&bin));
    created(&first, &probe, &one).await?;
    let watcher = backend()?;
    let next = backend()?;
    let r2 = created(&watcher, &probe, &two).await?;
    // `survives_platformd_restart`: the suite checks the member still runs, adopted, after `first` is dropped.
    survival(
        first,
        move || next,
        &install,
        &one,
        &two,
        Duration::from_secs(5),
        &Sleep,
        100,
        &Kill(&watcher),
    )
    .await?;
    assert_eq!(watcher.observe(&r2).await?.state, ObservedState::Absent);
    let level = cg.0.join(format!("i-{}", install.0));
    let left: Vec<_> = fs::read_dir(&level)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name())
        .collect();
    assert!(
        left.is_empty(),
        "cgroups left at the install's level: {left:?}"
    );
    Ok(())
}

/// The engine's child leaves the process group (`setsid`) and ignores `SIGTERM`: only the cgroup reaches it.
const ESCAPING_CHILD: &str = "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\nsetsid sh -c \"trap '' TERM; exec sleep 1000\" &\necho $! > child.pid\n: > ready\nwhile :; do sleep 0.05; done\n";

#[tokio::test]
async fn stop_ends_a_child_that_left_the_group() -> TestResult {
    let Some(cg) = TestCgroup::new("stop_ends_a_child_that_left_the_group")? else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ESCAPING_CHILD)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = cgroup_backend(&scratch.0, 15, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let child = written_pid(&work_dir(&b, &s), "child.pid").await?;
    b.stop(&r, Duration::from_secs(5)).await?;
    assert!(
        gone(child).await,
        "a child outside the group outlived the stop"
    );
    assert!(!cgroup_populated(&member_cgroup(&cg, install, &s)));
    b.delete(&r).await?;
    Ok(())
}

#[tokio::test]
async fn an_adopted_members_crash_ends_its_leftover_children() -> TestResult {
    let Some(cg) = TestCgroup::new("an_adopted_members_crash_ends_its_leftover_children")? else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, STUBBORN_CHILD)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = cgroup_backend(&scratch.0, 16, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&first, &probe, &s).await?;
    first.start(&r).await?;
    running(&first, &r).await?;
    let child = written_pid(&work_dir(&first, &s), "child.pid").await?;
    drop(first);
    // A `platformd` restart: the member is not this backend's child.
    let next = cgroup_backend(&scratch.0, 16, install, &probe, &cg)?;
    assert_eq!(next.observe(&r).await?.state, ObservedState::Running);
    Kill(&next).crash(&r).await;
    let mut seen = next.observe(&r).await?;
    for _ in 0..200 {
        if !seen.state.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        seen = next.observe(&r).await?;
    }
    assert_eq!(seen.state, ObservedState::Exited { code: None });
    assert!(
        gone(child).await,
        "an adopted member's child outlived the engine's end (CS11's gap)"
    );
    next.delete(&r).await?;
    assert!(!member_cgroup(&cg, install, &s).exists());
    Ok(())
}

#[tokio::test]
async fn an_engine_outside_its_cgroup_is_not_adopted_nor_signalled() -> TestResult {
    let Some(cg) = TestCgroup::new("an_engine_outside_its_cgroup_is_not_adopted_nor_signalled")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = cgroup_backend(&scratch.0, 17, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&first, &probe, &s).await?;
    first.start(&r).await?;
    running(&first, &r).await?;
    let pid = first.pid(&r).await?.ok_or("no pid")?;
    drop(first);
    // Customer code runs as `platformd`'s user and can move itself to another cgroup of the subtree.
    let elsewhere = cg.0.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    fs::write(elsewhere.join("cgroup.procs"), pid.to_string())?;
    let next = cgroup_backend(&scratch.0, 17, install, &probe, &cg)?;
    assert_eq!(
        next.observe(&r).await?.state,
        ObservedState::Exited { code: None },
        "an engine outside its member's cgroup is not the member"
    );
    assert!(runs(pid), "a process that is not proven ours was signalled");
    if let Some(p) = Pid::from_raw(pid) {
        kill_process(p, Signal::KILL)?;
    }
    next.delete(&r).await?;
    Ok(())
}

/// Fable review 7b87c17, finding 1: the half-object sweep in the cgroup form signals nothing by pid; removing
/// the member's cgroup ends what is in it, and a process outside it is never ours (CS15).
#[tokio::test]
async fn the_half_object_sweep_does_not_signal_an_engine_outside_its_cgroup() -> TestResult {
    let Some(cg) =
        TestCgroup::new("the_half_object_sweep_does_not_signal_an_engine_outside_its_cgroup")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = cgroup_backend(&scratch.0, 20, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&first, &probe, &s).await?;
    first.start(&r).await?;
    running(&first, &r).await?;
    let pid = first.pid(&r).await?.ok_or("no pid")?;
    let dir = first.config().root.join(s.member_id.to_string());
    drop(first);
    // The engine moved itself out, and the member's `member.json` is gone: a half object with a `state.json`
    // whose pid and start time still match a live process.
    let elsewhere = cg.0.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    fs::write(elsewhere.join("cgroup.procs"), pid.to_string())?;
    fs::remove_file(dir.join("member.json"))?;
    let next = cgroup_backend(&scratch.0, 20, install, &probe, &cg)?;
    let sweep = next.sweep_half_objects(Duration::ZERO)?;
    let alive = runs(pid);
    if let Some(p) = Pid::from_raw(pid) {
        kill_process(p, Signal::KILL)?;
    }
    assert_eq!(sweep.removed, vec![s.member_id]);
    assert!(!dir.exists());
    assert!(!member_cgroup(&cg, install, &s).exists());
    assert!(
        alive,
        "the sweep signalled a process outside the member's cgroup"
    );
    Ok(())
}

#[tokio::test]
async fn the_start_sweep_removes_a_member_cgroup_without_its_directory() -> TestResult {
    let Some(cg) =
        TestCgroup::new("the_start_sweep_removes_a_member_cgroup_without_its_directory")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    // The first backend enables the controllers; the leftover cgroup is made by hand, as a directory removed by
    // hand would leave it.
    drop(cgroup_backend(&scratch.0, 18, install, &probe, &cg)?);
    let m = MemberId(fresh());
    let left = cg.0.join(format!("i-{}", install.0)).join(format!("m-{m}"));
    fs::create_dir(&left)?;
    let mut sleeper = std::process::Command::new("sleep").arg("1000").spawn()?;
    let pid = i32::try_from(sleeper.id())?;
    fs::write(left.join("cgroup.procs"), pid.to_string())?;
    let b = cgroup_backend(&scratch.0, 18, install, &probe, &cg)?;
    let _ = sleeper.wait();
    assert_eq!(b.start_sweep().removed, vec![m]);
    assert!(
        b.start_sweep().kept.is_empty(),
        "{:?}",
        b.start_sweep().kept
    );
    assert!(!left.exists());
    Ok(())
}

/// An engine that exits at once (its port taken, bad arguments).
const EXITS_AT_ONCE: &str = "#!/bin/sh\nexit 3\n";

#[tokio::test]
async fn an_engine_that_ends_at_once_is_an_ordinary_end_not_a_failed_move() -> TestResult {
    let Some(cg) =
        TestCgroup::new("an_engine_that_ends_at_once_is_an_ordinary_end_not_a_failed_move")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, EXITS_AT_ONCE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = cgroup_backend(&scratch.0, 19, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    // Fable review df8f8e4, finding 1: the exited task leaves `cgroup.procs` before the move is seen.
    b.start(&r).await?;
    let mut seen = b.observe(&r).await?.state;
    for _ in 0..100 {
        if seen != ObservedState::Running && seen != ObservedState::Starting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        seen = b.observe(&r).await?.state;
    }
    assert_eq!(seen, ObservedState::Exited { code: Some(3) });
    b.delete(&r).await?;
    assert!(!member_cgroup(&cg, install, &s).exists());
    Ok(())
}

#[tokio::test]
async fn a_second_install_on_the_same_subtree_leaves_the_first_ones_members() -> TestResult {
    let Some(cg) =
        TestCgroup::new("a_second_install_on_the_same_subtree_leaves_the_first_ones_members")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let other_root = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = cgroup_backend(&scratch.0, 21, install, &probe, &cg)?;
    let s = spec(&bin);
    let r = created(&first, &probe, &s).await?;
    first.start(&r).await?;
    running(&first, &r).await?;
    // Fable review df8f8e4, finding 3: another install with another root on the same subtree sweeps only its own
    // level, so it neither kills nor removes this install's member.
    let second = cgroup_backend(&other_root.0, 21, InstallId(fresh()), &probe, &cg)?;
    assert!(
        second.start_sweep().removed.is_empty() && second.start_sweep().kept.is_empty(),
        "{:?}",
        second.start_sweep()
    );
    assert_eq!(first.observe(&r).await?.state, ObservedState::Running);
    first.stop(&r, Duration::from_secs(5)).await?;
    first.delete(&r).await?;
    Ok(())
}

/// The launch helper built with this crate (`krishiv-launch`).
const LAUNCH: &str = env!("CARGO_BIN_EXE_krishiv-launch");

/// The lines a test helper starts with: `key --uid <uid> --dir <dir>` writes stdin as `<dir>/key.pem`, `0600`, and
/// `groups` as `<dir>/resource-groups.json`, as the real helper does as the member's user (`local/own_file.rs`;
/// here as the test's own user).
const KEY_LINES: &str = "if [ \"$1\" = key ] && [ \"$4\" = --dir ]; then umask 077; exec /bin/cat > \"$5/key.pem\"; fi\n\
if [ \"$1\" = groups ] && [ \"$4\" = --dir ]; then umask 077; exec /bin/cat > \"$5/resource-groups.json\"; fi\n";

/// `script` with [`KEY_LINES`] after its first line, so `create` and `update_trust` write the key.
fn with_key(script: &str) -> String {
    let (first, rest) = script.split_once('\n').unwrap_or((script, ""));
    format!("{first}\n{KEY_LINES}{rest}")
}

/// Writes `script` (with [`with_key`]) as the executable helper `path`.
fn write_helper(path: &Path, script: &str) -> Result<(), std::io::Error> {
    fs::write(path, with_key(script))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

/// A launch helper that refuses every call as the real one does (its line, exit 126), whatever the host's range
/// file says: for the tests whose point is a refusal (the real helper's `clean` would succeed).
const REFUSING_HELPER: &str = "#!/bin/sh\necho 'krishiv-launch: refused: a test fixture that refuses every call' >&2\nexit 126\n";

/// [`users_config`] with [`REFUSING_HELPER`] written under `root`.
fn refusing_users_config(root: &Path, slot: u16) -> Result<LocalConfig, std::io::Error> {
    let helper = root.join("refusing-launch");
    write_helper(&helper, REFUSING_HELPER)?;
    let mut c = users_config(root, slot)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper;
    }
    Ok(c)
}

/// [`config`] with `compute.local_users`: the helper built with the tests (its `key` written by [`KEY_LINES`]:
/// the real one needs the change of user), members' directories in the scratch.
fn users_config(root: &Path, slot: u16) -> Result<LocalConfig, std::io::Error> {
    let launch = root.join("launch");
    write_helper(&launch, &format!("#!/bin/sh\nexec '{LAUNCH}' \"$@\"\n"))?;
    Ok(LocalConfig {
        local_users: Some(LocalUsers {
            launch,
            members: root.join("members"),
            helper_bound: HELPER_BOUND,
        }),
        ..config(root, slot)
    })
}

fn member_dir(b: &LocalBackend<Probe>, s: &MemberSpec) -> PathBuf {
    b.config()
        .local_users
        .as_ref()
        .map(|u| u.members.join(s.member_id.to_string()))
        .unwrap_or_default()
}

/// The `system.posix_acl_access` attribute: version 2, then (tag, perm, id) for owner `rwx`, `uid` named
/// `named`, group none, mask `named`, other none.
fn acl(uid: u32, named: u16) -> Vec<u8> {
    let mut out = 2_u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (1_u16, 7_u16, u32::MAX),
        (2, named, uid),
        (4, 0, u32::MAX),
        (0x10, named, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&perm.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

fn read_acl(path: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut buf = vec![0_u8; 256];
    let n = rustix::fs::getxattr(path, "system.posix_acl_access", &mut buf[..])?;
    buf.truncate(n);
    Ok(buf)
}

fn mode(path: &Path) -> Result<u32, std::io::Error> {
    Ok(fs::symlink_metadata(path)?.permissions().mode() & 0o7777)
}

#[tokio::test]
async fn a_member_with_a_user_has_its_own_directory_and_an_identity_directory_it_can_only_read()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = LocalBackend::new(
        refusing_users_config(&scratch.0, 4)?,
        InstallId(fresh()),
        probe.clone(),
    )?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    s.resource_groups = Some(GROUPS.into());
    let r = b.create(&s).await?;

    // Others may pass through the members' root to their own directory, and no further.
    let members = scratch.0.join("members");
    assert_eq!(mode(&members)?, 0o711);
    // The member's directory: owner `rwx`, the member named `rwx` (the group bits show the mask), nothing else.
    let dir = member_dir(&b, &s);
    assert_eq!(mode(&dir)?, 0o770);
    assert_eq!(read_acl(&dir)?, acl(61_000, 0o7));
    // Until the member runs it holds its key and its group file alone, `0600`, written by the helper as its user
    // (HQ1-2 4b: the engine refuses a key group or others may read; K2.1: and a group file of another user's).
    let names = |d: &Path| -> Result<Vec<String>, std::io::Error> {
        let mut out = fs::read_dir(d)?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        out.sort();
        Ok(out)
    };
    assert_eq!(names(&dir)?, ["key.pem", "resource-groups.json"]);
    assert_eq!(mode(&dir.join("resource-groups.json"))?, 0o600);
    assert_eq!(
        fs::read_to_string(dir.join("resource-groups.json"))?,
        GROUPS
    );
    assert_eq!(mode(&dir.join("key.pem"))?, 0o600);
    assert_eq!(fs::read_to_string(dir.join("key.pem"))?, "KEY one");
    // The identity directory: the member named `r-x`, its files `0644` (readable through that entry alone), and
    // no key.
    let identity = members.join(format!("{}.identity", s.member_id));
    assert_eq!(mode(&identity)?, 0o750);
    assert_eq!(read_acl(&identity)?, acl(61_000, 0o5));
    assert_eq!(
        names(&identity)?,
        [
            "cert.pem",
            "client-ca.pem",
            "token",
            "verification-keys.json"
        ]
    );
    for name in names(&identity)? {
        assert_eq!(mode(&identity.join(&name))?, 0o644, "{name}");
    }
    // The engine is pointed at both, and the data directory holds no `identity/`, `work/` or `home/`.
    let data = b.config().root.join(s.member_id.to_string());
    let member: Value = serde_json::from_slice(&fs::read(data.join("member.json"))?)?;
    for setting in [
        format!(
            "krishiv.server.tls.certFile={}",
            identity.join("cert.pem").display()
        ),
        format!(
            "krishiv.server.tls.keyFile={}",
            dir.join("key.pem").display()
        ),
        format!(
            "krishiv.workload.resourceGroups.file={}",
            dir.join("resource-groups.json").display()
        ),
    ] {
        assert!(
            member["args"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(setting.as_str()))),
            "{setting}: {member}"
        );
    }
    for sub in ["identity", "work", "home"] {
        assert!(!data.join(sub).exists(), "{sub}");
    }
    // A renewal writes into the same directory, with the same mode; a retried `create` keeps the lists.
    b.renew_token(&r, &MemberToken::new("TOKEN two".into()))
        .await?;
    assert_eq!(fs::read_to_string(identity.join("token"))?, "TOKEN two");
    assert_eq!(mode(&identity.join("token"))?, 0o644);
    assert_eq!(b.create(&s).await?, r);
    assert_eq!(read_acl(&dir)?, acl(61_000, 0o7));
    // A trust renewal writes the key again through the helper, `0600`, and none into the identity directory,
    // whose `0644` key of a member made before the key moved it removes.
    fs::write(identity.join("key.pem"), "OLD KEY")?;
    b.update_trust(&r, &trust("two")).await?;
    assert_eq!(fs::read_to_string(dir.join("key.pem"))?, "KEY two");
    assert_eq!(mode(&dir.join("key.pem"))?, 0o600);
    assert!(!identity.join("key.pem").exists());

    // A member that never ran: its user's `clean` is refused here (the refusing helper), and the delete with it.
    assert!(b.delete(&r).await.is_err());
    assert!(dir.exists() && identity.exists() && data.exists());
    Ok(())
}

/// HQ1-2 4b: a `create` whose key the helper refuses to write fails whole and leaves no `member.json`, so a
/// retry writes everything again rather than answering an object whose engine has no key.
#[tokio::test]
async fn a_create_whose_key_helper_refuses_records_no_member() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let helper = scratch.0.join("key-refusing-launch");
    fs::write(&helper, REFUSING_HELPER)?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))?;
    let mut c = users_config(&scratch.0, 4)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper.clone();
    }
    let b = LocalBackend::new(c, InstallId(fresh()), Probe::default())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    let refused = b.create(&s).await;
    assert!(
        matches!(&refused, Err(BackendError::Unavailable { reason }) if reason.contains("refused")),
        "{refused:?}"
    );
    let data = b.config().root.join(s.member_id.to_string());
    assert!(!data.join("member.json").exists());
    assert!(!member_dir(&b, &s).join("key.pem").exists());
    // The helper fixed, the retry goes through and writes the key.
    write_helper(&helper, REFUSING_HELPER)?;
    b.create(&s).await?;
    assert!(data.join("member.json").exists());
    assert_eq!(
        fs::read_to_string(member_dir(&b, &s).join("key.pem"))?,
        "KEY one"
    );
    Ok(())
}

/// Whether this process is the child [`in_child`] started for `test`.
const CHILD: &str = "KRISHIV_TEST_CHILD";

/// For a test that changes something process-wide (the umask): `true` in the child process of this test binary that
/// runs `test` alone (`--exact`), where the test goes on; elsewhere it runs that child, fails unless the child
/// reports one test passed, and answers `false`, so the test ends there. No sibling test that `cargo test` runs on
/// another thread sees the change.
fn in_child(test: &str) -> Result<bool, Box<dyn std::error::Error>> {
    if std::env::var_os(CHILD).is_some_and(|v| v == test) {
        return Ok(true);
    }
    // The test binary runs itself again to set a process-wide limit in a child; no path from input.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let out = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture", "--test-threads", "1"])
        .env(CHILD, test)
        .output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !stdout.contains(" 1 passed;") {
        return Err(format!(
            "{test} in a child process: {}\n{stdout}{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(false)
}

#[tokio::test]
async fn the_members_root_is_made_passable_under_any_umask_and_an_existing_one_is_only_checked()
-> TestResult {
    use rustix::fs::Mode;
    // The umask is the whole process's: set in a child of its own.
    if !in_child(
        "the_members_root_is_made_passable_under_any_umask_and_an_existing_one_is_only_checked",
    )? {
        return Ok(());
    }
    rustix::process::umask(Mode::from_raw_mode(0o077));
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = LocalBackend::new(
        users_config(&scratch.0, 23)?,
        InstallId(fresh()),
        probe.clone(),
    )?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    b.create(&s).await?;
    let members = scratch.0.join("members");
    assert_eq!(mode(&members)?, 0o711);

    // An existing root others cannot pass through is refused with the reason, and left as it was.
    let other = Scratch::new()?;
    let closed = other.0.join("members");
    fs::create_dir(&closed)?;
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700))?;
    let b = LocalBackend::new(
        users_config(&other.0, 24)?,
        InstallId(fresh()),
        probe.clone(),
    )?;
    let mut s = spec(&bin);
    s.run_as = Some(61_001);
    let refused = b.create(&s).await;
    assert!(
        matches!(&refused, Err(BackendError::Invalid { reason }) if reason.contains("o+x")),
        "{refused:?}"
    );
    assert_eq!(mode(&closed)?, 0o700);

    // An existing root others may write to is refused as well, and left as it was.
    let open = Scratch::new()?;
    let writable = open.0.join("members");
    fs::create_dir(&writable)?;
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o731))?;
    let b = LocalBackend::new(users_config(&open.0, 24)?, InstallId(fresh()), probe)?;
    let mut s = spec(&bin);
    s.run_as = Some(61_001);
    let refused = b.create(&s).await;
    assert!(
        matches!(&refused, Err(BackendError::Invalid { reason }) if reason.contains("writable by no one else")),
        "{refused:?}"
    );
    assert_eq!(mode(&writable)?, 0o731);
    Ok(())
}

#[tokio::test]
async fn a_member_whose_member_file_is_damaged_is_cleaned_as_its_recorded_user_only_when_its_directory_names_it()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let b = LocalBackend::new(
        refusing_users_config(&scratch.0, 25)?,
        InstallId(fresh()),
        probe.clone(),
    )?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    b.create(&s).await?;
    let data = b.config().root.join(s.member_id.to_string());
    let dir = member_dir(&b, &s);
    // As if it ran: a file of its own in its directory, then its member file damaged.
    fs::write(dir.join("spill"), "x")?;
    fs::write(data.join("member.json"), "{ not json")?;

    // The marker names another user than the directory's access list: refused, nothing removed.
    fs::write(data.join("user"), "61001")?;
    let refused = b.delete_member(&s.member_id).await;
    assert!(
        matches!(&refused, Err(BackendError::Invalid { reason }) if reason.contains("access list does not")),
        "{refused:?}"
    );
    assert!(dir.join("spill").exists() && data.exists());

    // The marker's user is the directory's: the delete goes to `clean` as that user (refused by the fixture),
    // never to an `rmdir` of a directory that is not empty.
    fs::write(data.join("user"), "61000")?;
    let cleaned = b.delete_member(&s.member_id).await;
    assert!(
        matches!(&cleaned, Err(BackendError::Unavailable { reason }) if reason.contains("a test fixture")),
        "{cleaned:?}"
    );
    assert!(dir.join("spill").exists());
    Ok(())
}

/// A helper that hangs until `<root>/helper-release` exists, counting its starts and ends in `<root>/helper-started`
/// and `<root>/helper-done` (the helper runs with an empty environment, so every path is absolute). Its pid goes to
/// `<root>/helper-pid`; a helper that starts while the previous one still runs notes it in `<root>/helper-overlap`.
fn hanging_helper(root: &Path) -> String {
    let r = root.display();
    format!(
        "#!/bin/sh
if [ -e {r}/helper-pid ] && kill -0 \"$(cat {r}/helper-pid)\" 2>/dev/null; then \
         echo x >> {r}/helper-overlap; fi
echo $$ > {r}/helper-pid
echo x >> {r}/helper-started
\
         while [ ! -e {r}/helper-release ]; do /bin/sleep 0.02; done
echo x >> {r}/helper-done
exit 0
"
    )
}

fn lines(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |t| t.lines().count())
}

/// A stuck `clean` returns the delete as unavailable within the helper bound, so the pass
/// reaches its holdback rule; the helper is ended at its bound, which frees the user's helper lock, and no two
/// helpers of the user ever run side by side, so no delete succeeds while an earlier `clean` of the user still
/// runs.
#[tokio::test]
async fn a_stuck_cleanup_helper_fails_the_delete_in_bounded_time_and_is_ended_at_its_bound()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let helper = scratch.0.join("hanging-launch");
    write_helper(&helper, &hanging_helper(&scratch.0))?;
    let mut c = users_config(&scratch.0, 4)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper;
    }
    // Only the stuck deletes run under the short bound: the create and the last delete, whose helpers end, run on
    // backends of the same install with the ordinary bound, so a loaded host's slow shell start cannot fail them.
    let install = InstallId(fresh());
    let ordinary = c.clone();
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    LocalBackend::new(ordinary.clone(), install, Probe::default())?
        .create(&s)
        .await?;
    if let Some(users) = &mut c.local_users {
        users.helper_bound = Duration::from_millis(200);
    }
    let b = LocalBackend::new(c, install, Probe::default())?;
    let dir = member_dir(&b, &s);
    fs::write(dir.join("spill"), "x")?;
    let root = &scratch.0;

    for _ in 0..2 {
        let stuck = b.delete_member(&s.member_id).await;
        assert!(
            matches!(&stuck, Err(BackendError::Unavailable { reason }) if reason.contains("did not finish")),
            "{stuck:?}"
        );
        assert!(dir.join("spill").exists());
    }
    // The last stuck helper is ended at its bound, without the release (the hang guard is 10 s).
    let pid: i32 = fs::read_to_string(root.join("helper-pid"))?
        .trim()
        .parse()?;
    let mut ended = false;
    for _ in 0..500 {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ended, "the stuck helper {pid} still runs past its bound");
    assert_eq!(lines(&root.join("helper-done")), 0);
    // The two stuck deletes share `b`'s helper lock: neither helper ran beside the other. The last delete below runs
    // on another backend, whose helper lock table is its own, so no overlap claim is made across it.
    assert_eq!(lines(&root.join("helper-overlap")), 0);

    // The next delete runs its own helper, which ends (as if its `clean` emptied the directory), and succeeds.
    fs::remove_file(dir.join("spill"))?;
    fs::write(root.join("helper-release"), "")?;
    LocalBackend::new(ordinary, install, Probe::default())?
        .delete_member(&s.member_id)
        .await?;
    // The stuck helpers were ended, never left to finish later (before the bound kill each one finished after
    // the release, so every start had its end); this delete's own helpers all finished.
    let killed = lines(&root.join("helper-started")) - lines(&root.join("helper-done"));
    assert!(
        (1..=2).contains(&killed),
        "{killed} helpers ended unfinished"
    );
    assert!(!dir.exists());
    Ok(())
}

/// Fable review 7b1607ffc, finding 1: without a cgroup, the delete of a running member with a user whose
/// `member.json` is damaged ends it as the user its marker and its directory name (the helper's `clean`, while the
/// engine still runs), not by a signal from `platformd`, which the kernel refuses for another user's process.
#[tokio::test]
async fn a_running_member_whose_member_file_is_damaged_is_ended_as_its_recorded_user() -> TestResult
{
    let scratch = Scratch::new()?;
    let pidfile = scratch.0.join("engine.pid");
    let bin = engine(
        &scratch.0,
        &format!(
            "#!/bin/sh\necho $$ > '{}'\ntrap 'exit 0' TERM\n: > ready\nwhile :; do sleep 0.05; done\n",
            pidfile.display()
        ),
    )?;
    // A helper that runs the program as this user, empties a `clean --dir`, and for a `clean` of the user notes
    // whether the engine still ran, then ends it.
    let calls = scratch.0.join("helper-calls");
    let helper = scratch.0.join("recording-launch");
    write_helper(
        &helper,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\nrun) while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\" ;;\n\
             clean) dir=; while [ $# -gt 0 ]; do [ \"$1\" = --dir ] && dir=$2; shift; done\n\
             if [ -n \"$dir\" ]; then find \"$dir\" -mindepth 1 -delete; exit 0; fi\n\
             p=$(cat '{pid}'); if kill -0 \"$p\" 2>/dev/null; then echo 'clean: alive' >> '{calls}'; \
             kill -KILL \"$p\"; else echo 'clean: ended' >> '{calls}'; fi ;;\n\
             *) echo \"$1\" >> '{calls}' ;;\nesac\nexit 0\n",
            pid = pidfile.display(),
            calls = calls.display(),
        ),
    )?;
    let mut c = users_config(&scratch.0, 30)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper;
    }
    let probe = Probe::default();
    let b = LocalBackend::new(c, InstallId(fresh()), probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    let r = b.create(&s).await?;
    // A member with a user works in its own directory under the members' root.
    probe.expect(&r, s.member_id, member_dir(&b, &s).join("ready"));
    b.start(&r).await?;
    running(&b, &r).await?;
    assert!(engine_processes_become(&bin, 1).await);
    let data = b.config().root.join(s.member_id.to_string());
    fs::write(data.join("member.json"), "{ not json")?;

    b.delete_member(&s.member_id).await?;
    let calls = fs::read_to_string(&calls)?;
    assert_eq!(
        calls.lines().find(|l| l.starts_with("clean")),
        Some("clean: alive"),
        "the engine was ended before its user's clean: {calls}"
    );
    assert!(engine_processes_become(&bin, 0).await);
    assert!(!data.exists() && !member_dir(&b, &s).exists());
    Ok(())
}

/// Fable review 77e389e, finding 3: an install that lost `compute.local_users` (or its helper path) while a member
/// with a user still has its object refuses the delete as `Invalid` and removes nothing, so the object is orphaned
/// and its user held back rather than freed with its directory and strays still there.
#[tokio::test]
async fn a_delete_without_a_helper_refuses_a_member_with_a_user_and_keeps_its_directories()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let install = InstallId(fresh());
    let with = LocalBackend::new(users_config(&scratch.0, 5)?, install, probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    let r = with.create(&s).await?;
    let dir = member_dir(&with, &s);
    let identity = scratch
        .0
        .join("members")
        .join(format!("{}.identity", s.member_id));
    let data = with.config().root.join(s.member_id.to_string());
    let without = LocalBackend::new(config(&scratch.0, 5), install, probe.clone())?;
    let refused = without.delete(&r).await;
    assert!(
        matches!(refused, Err(BackendError::Invalid { .. })),
        "{refused:?}"
    );
    assert!(dir.exists() && identity.exists() && data.exists());
    Ok(())
}

#[tokio::test]
async fn a_half_object_sweep_removes_the_empty_directories_of_a_member_with_a_user() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let install = InstallId(fresh());
    let b = LocalBackend::new(users_config(&scratch.0, 4)?, install, probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    s.resource_groups = Some(GROUPS.into());
    b.create(&s).await?;
    // A `create` cut short before `member.json`: the member never ran, so its directory holds only what the helper
    // wrote, or the temporary file of a helper ended in between.
    assert!(member_dir(&b, &s).join("resource-groups.json").exists());
    fs::write(member_dir(&b, &s).join(".resource-groups.json.new"), "{")?;
    let data = b.config().root.join(s.member_id.to_string());
    fs::remove_file(data.join("member.json"))?;
    let sweep = b.sweep_half_objects(Duration::ZERO)?;
    assert_eq!(sweep.removed, vec![s.member_id], "{sweep:?}");
    assert!(!member_dir(&b, &s).exists());
    assert!(
        !scratch
            .0
            .join("members")
            .join(format!("{}.identity", s.member_id))
            .exists()
    );
    assert!(!data.exists());

    // One that holds something is not a create cut short: `rmdir` refuses it and the sweep keeps it.
    let mut s = spec(&bin);
    s.run_as = Some(61_001);
    b.create(&s).await?;
    fs::remove_file(
        b.config()
            .root
            .join(s.member_id.to_string())
            .join("member.json"),
    )?;
    fs::write(member_dir(&b, &s).join("left"), "x")?;
    let sweep = b.sweep_half_objects(Duration::ZERO)?;
    assert_eq!(sweep.kept.len(), 1, "{sweep:?}");
    assert!(member_dir(&b, &s).join("left").exists());
    Ok(())
}

/// Waits until the member is no longer starting or running.
async fn ended(b: &LocalBackend<Probe>, r: &BackendRef) -> Result<ObservedState, BackendError> {
    let mut seen = b.observe(r).await?.state;
    for _ in 0..250 {
        if seen != ObservedState::Running && seen != ObservedState::Starting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        seen = b.observe(r).await?.state;
    }
    Ok(seen)
}

#[tokio::test]
async fn a_member_with_a_user_runs_through_the_launch_helper_or_not_at_all() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let mut s = spec(&bin);
    s.run_as = Some(61_000);

    // No helper configured: the member is refused at `create`, and nothing is made. (Slot 4: neither member binds
    // a port.)
    let b = backend(&scratch.0, 4, install, &probe)?;
    assert!(matches!(
        b.create(&s).await,
        Err(BackendError::Invalid { .. })
    ));
    assert!(!b.config().root.join(s.member_id.to_string()).exists());

    // With the helper, the member is its process: here it refuses (the fixture refuses every call; the real
    // helper's refusal is checked in the privileged test), so the engine never runs and the member ends with
    // the helper's code.
    let b = LocalBackend::new(
        refusing_users_config(&scratch.0, 4)?,
        install,
        probe.clone(),
    )?;
    let s = MemberSpec {
        member_id: MemberId(fresh()),
        ..s
    };
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    assert_eq!(
        ended(&b, &r).await?,
        ObservedState::Exited { code: Some(126) }
    );
    assert_eq!(engine_processes(&bin), 0);
    let log = fs::read_to_string(
        b.config()
            .root
            .join(s.member_id.to_string())
            .join("logs")
            .join("stderr.log"),
    )?;
    assert!(log.starts_with("krishiv-launch: refused: "), "{log}");
    assert!(
        !b.capabilities().separates_customer_code,
        "not without the log writer"
    );
    // A refused `clean` keeps the member's directory and so its user: the delete fails and keeps the data
    // directory (the store holds the user back after its tries).
    let refused = b.delete(&r).await;
    assert!(
        matches!(&refused, Err(BackendError::Unavailable { reason }) if reason.contains("a test fixture")),
        "{refused:?}"
    );
    assert!(member_dir(&b, &s).exists());
    assert!(b.config().root.join(s.member_id.to_string()).exists());
    Ok(())
}

#[tokio::test]
async fn in_the_cgroup_form_the_helper_moves_itself_in_before_it_refuses() -> TestResult {
    let Some(cg) =
        TestCgroup::new("in_the_cgroup_form_the_helper_moves_itself_in_before_it_refuses")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    // The fixture refuses every call; the trampoline moves it into the member's cgroup before it runs, as it
    // would the real helper.
    let mut c = refusing_users_config(&scratch.0, 4)?;
    c.cgroup = Some(cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    let r = created(&b, &probe, &s).await?;
    // `start` answers `Ok` only once the helper's pid was seen in the member's cgroup or it ended; a refusal after
    // the move is an ordinary end, not a failed move (125).
    b.start(&r).await?;
    assert_eq!(
        ended(&b, &r).await?,
        ObservedState::Exited { code: Some(126) }
    );
    // The cgroup goes before the member's directory, whose `clean` the fixture refuses.
    let refused = b.delete(&r).await;
    assert!(
        matches!(&refused, Err(BackendError::Unavailable { reason }) if reason.contains("a test fixture")),
        "{refused:?}"
    );
    assert!(!member_cgroup(&cg, install, &s).exists());
    Ok(())
}

/// A launch helper that runs the engine as the caller's own user (moving itself into the cgroup first, as the
/// real one does) but refuses `signal` and `clean`, as a helper the member's code stopped or killed would fail.
const SIGNAL_REFUSING_HELPER: &str = "#!/bin/sh
if [ \"$1\" = run ]; then
  shift
  while [ \"$1\" != -- ]; do
    if [ \"$1\" = --cgroup-procs ]; then echo $$ > \"$2\" || exit 125; shift; fi
    shift
  done
  shift
  exec \"$@\"
fi
echo 'krishiv-launch: refused: a test fixture that refuses signal and clean' >&2
exit 126
";

/// Fable review 11fded480, finding 1: a `stop` whose graceful-stop helper fails is the hard stop at once
/// (`cgroup.kill`), never an error before it, so a member that stops its own signal helper is still stopped.
#[tokio::test]
async fn a_stop_whose_signal_helper_fails_ends_the_member_with_cgroup_kill() -> TestResult {
    let Some(cg) =
        TestCgroup::new("a_stop_whose_signal_helper_fails_ends_the_member_with_cgroup_kill")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let helper = scratch.0.join("signal-refusing-launch");
    write_helper(&helper, SIGNAL_REFUSING_HELPER)?;
    let mut c = users_config(&scratch.0, 4)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper;
    }
    c.cgroup = Some(cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    let r = b.create(&s).await?;
    // A member with a user works in its own directory under the members' root.
    probe.expect(&r, s.member_id, member_dir(&b, &s).join("ready"));
    b.start(&r).await?;
    running(&b, &r).await?;
    b.stop(&r, Duration::from_secs(30)).await?;
    assert_eq!(engine_processes(&bin), 0);
    assert!(matches!(
        b.observe(&r).await?.state,
        ObservedState::Exited { .. }
    ));
    Ok(())
}

/// A launch helper that answers `read` as the real one would for a member's event file, and records its
/// arguments in `calls` beside it: for the plumbing of `event_segments` and `read_events` (the real `read` runs
/// as another user only in the privileged test).
const READ_HELPER: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/calls\"\n\
case \"$*\" in *--segment*) printf '{\"event\":1}\\n' ;; *) printf '1 9\\n2 0\\n' ;; esac\n";

/// Fable 11fded480, finding 2: a backend that declares the wall refuses a member without a user, and declares
/// it only once no member made before the settings (here: without a user) is left.
#[tokio::test]
async fn the_wall_is_declared_only_while_every_member_has_a_user() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let c = users_config(&scratch.0, 4)?;
    let walled_config = LocalConfig {
        log_writer: Some(PathBuf::from(LOG_WRITER)),
        ..c.clone()
    };
    let walled = LocalBackend::new(walled_config.clone(), install, probe.clone())?;
    assert!(walled.capabilities().separates_customer_code);
    let s = spec(&bin);
    assert_eq!(s.run_as, None);
    match walled.create(&s).await {
        Err(BackendError::Invalid { reason }) => {
            assert!(reason.contains("compute.local_users"), "{reason}");
        }
        other => return Err(format!("{other:?}").into()),
    }
    // Made before the log writer was set: no user. A backend started over it with the wall does not declare it.
    let r = LocalBackend::new(c, install, probe.clone())?
        .create(&s)
        .await?;
    let walled = LocalBackend::new(walled_config.clone(), install, probe.clone())?;
    assert!(!walled.capabilities().separates_customer_code);
    walled.delete(&r).await?;
    assert!(walled.capabilities().separates_customer_code);

    // A member with a user, but started without a writer (its `state.json` names no writer): outside the wall
    // (Fable 0d526a8dc, nit 2).
    let mut s = spec(&bin);
    s.run_as = Some(61_001);
    walled.create(&s).await?;
    let dir = walled.config().root.join(s.member_id.to_string());
    fs::write(
        dir.join("state.json"),
        r#"{"pid": 1, "start_ticks": 1, "started_at": "2026-12-08T00:00:00Z"}"#,
    )?;
    let declared = |b: LocalBackend<_>| b.capabilities().separates_customer_code;
    assert!(!declared(LocalBackend::new(
        walled_config.clone(),
        install,
        probe.clone()
    )?));
    // Never started (no `state.json`): no process yet, inside the wall.
    fs::remove_file(dir.join("state.json"))?;
    assert!(declared(LocalBackend::new(
        walled_config.clone(),
        install,
        probe.clone()
    )?));
    // Fails closed (nit 1): a `state.json` or a `member.json` that does not read is outside the wall.
    fs::write(dir.join("state.json"), "[]")?;
    assert!(!declared(LocalBackend::new(
        walled_config.clone(),
        install,
        probe.clone()
    )?));
    fs::remove_file(dir.join("state.json"))?;
    fs::write(dir.join("member.json"), "{not json")?;
    assert!(!declared(LocalBackend::new(
        walled_config.clone(),
        install,
        probe.clone()
    )?));
    // A directory with neither file (a `create` cut short, kept by the sweep's grace) is skipped (Fable a79c142af).
    fs::remove_file(dir.join("member.json"))?;
    assert!(declared(LocalBackend::new(walled_config, install, probe)?));
    Ok(())
}

#[tokio::test]
async fn a_member_with_a_user_has_its_event_file_in_its_own_directory_read_through_the_helper()
-> TestResult {
    use krishiv_platform_computes::local::events::{self, Segment};
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let helper = scratch.0.join("read-launch");
    write_helper(&helper, READ_HELPER)?;
    let mut c = users_config(&scratch.0, 4)?;
    if let Some(users) = &mut c.local_users {
        users.launch = helper;
    }
    let b = LocalBackend::new(c.clone(), install, probe.clone())?;
    // Separation needs the log writer too: without it the member holds descriptors of its log files.
    assert!(!b.capabilities().separates_customer_code);
    let separated = LocalBackend::new(
        LocalConfig {
            log_writer: Some(PathBuf::from(LOG_WRITER)),
            ..c
        },
        install,
        probe.clone(),
    )?;
    assert!(separated.capabilities().separates_customer_code);

    let mut s = spec(&bin);
    s.run_as = Some(61_001);
    // The spec cannot move the event file out of the member's directory or lift its bound.
    s.engine_config
        .push((events::PATH_KEY.into(), "/etc/krishiv/ev".into()));
    s.engine_config
        .push((events::MAX_FILES_KEY.into(), "1000".into()));
    // Nor shorten the time its queries get when it stops.
    s.engine_config.push((DRAIN_KEY.into(), "1000".into()));
    let r = b.create(&s).await?;
    let file: Value = serde_json::from_str(&fs::read_to_string(
        b.config()
            .root
            .join(s.member_id.to_string())
            .join("member.json"),
    )?)?;
    let args: Vec<&str> = file["args"]
        .as_array()
        .ok_or("args")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let dir = member_dir(&b, &s).join(events::DIR);
    let path = format!("{}={}", events::PATH_KEY, dir.join(events::STEM).display());
    for want in [
        path.as_str(),
        &format!("{}={}", events::MAX_BYTES_KEY, 16 << 20),
        &format!("{}={}", events::MAX_FILES_KEY, 2),
        "krishiv.server.shutdownTimeout=285s",
    ] {
        assert!(args.contains(&want), "{want} not in {args:?}");
    }
    assert!(
        !args
            .iter()
            .any(|a| a.contains("/etc/krishiv/ev") || a.ends_with("=1000"))
    );
    assert!(args.contains(&"krishiv.sql.shuffle.partitions=8"));

    assert_eq!(
        b.event_segments(&r).await?,
        Some(vec![
            Segment {
                number: 1,
                bytes: 9
            },
            Segment {
                number: 2,
                bytes: 0
            },
        ])
    );
    assert_eq!(b.read_events(&r, 1, 4, 100).await?, b"{\"event\":1}\n");
    assert!(matches!(
        b.read_events(&r, 1, 0, events::READ_MAX + 1).await,
        Err(BackendError::Invalid { .. })
    ));
    let uid = s.run_as.ok_or("uid")?.to_string();
    let d = dir.display().to_string();
    assert_eq!(
        fs::read_to_string(scratch.0.join("calls"))?,
        format!(
            "read --uid {uid} --dir {d}\nread --uid {uid} --dir {d} --segment 1 --from 4 --max 100\n"
        )
    );

    // A member without a user writes its event file in its data directory, which the collector reads itself:
    // none is read through the helper.
    let plain = backend(&scratch.0, 4, install, &probe)?;
    let other = spec(&bin);
    let r2 = plain.create(&other).await?;
    assert_eq!(plain.event_segments(&r2).await?, None);
    assert!(matches!(
        plain.read_events(&r2, 1, 0, 1).await,
        Err(BackendError::Invalid { .. })
    ));
    let file: Value = serde_json::from_str(&fs::read_to_string(
        plain
            .config()
            .root
            .join(other.member_id.to_string())
            .join("member.json"),
    )?)?;
    let ours = plain
        .config()
        .root
        .join(other.member_id.to_string())
        .join(events::DIR);
    assert!(ours.is_dir());
    let args = file["args"].to_string();
    assert!(
        args.contains(&format!(
            "{}={}",
            events::PATH_KEY,
            ours.join(events::STEM).display()
        )),
        "{args}"
    );
    // A refusing helper's line is the error.
    let refusing = LocalBackend::new(
        refusing_users_config(&scratch.0, 4)?,
        install,
        probe.clone(),
    )?;
    match refusing.event_segments(&r).await {
        Err(BackendError::Unavailable { reason }) => {
            assert!(reason.contains("krishiv-launch: refused: "), "{reason}");
        }
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

/// The helper as a real other user: `KRISHIV_PLATFORM_TEST_LOCAL_USERS=<uid>` on a host where this test runs with
/// the ambient `CAP_SETUID CAP_SETGID` and `/etc/krishiv/compute-users` names a range holding `<uid>`. Ignored in
/// an ordinary run, so it is never reported as passed unchecked; run it with `cargo nextest run -p
/// krishiv-platform-computes --test local --run-ignored only privileged`, where a missing variable fails it. One
/// test, so nothing else runs as that uid meanwhile: `clean` ends every process of the user, and two tests side
/// by side would end each other's.
#[test]
#[ignore = "needs KRISHIV_PLATFORM_TEST_LOCAL_USERS, CAP_SETUID CAP_SETGID and a range file"]
fn privileged_the_helper_runs_signals_and_cleans_as_a_real_user() -> TestResult {
    let uid = std::env::var("KRISHIV_PLATFORM_TEST_LOCAL_USERS").map_err(
        |_| "KRISHIV_PLATFORM_TEST_LOCAL_USERS is not set: the privileged helper test cannot run",
    )?;
    helper_refuses_an_engine_others_may_replace(&uid)?;
    helper_changes_to_the_user_and_leaves_no_capability(&uid)?;
    helper_signals_and_cleans_as_the_user(&uid)?;
    helper_outlasts_a_member_that_stops_its_whole_user(&uid)?;
    one_clean_ends_more_forking_processes_than_it_holds_pidfds_for(&uid)?;
    helper_reads_events_as_the_user(&uid)?;
    helper_writes_an_own_file_as_the_user(&uid, "key", "key.pem")?;
    helper_writes_an_own_file_as_the_user(&uid, "groups", "resource-groups.json")
}

/// `key` (HQ1-2 4b) and `groups` (K2.1) as the user: what stdin holds is the user's own file, `0600`, as the engine
/// needs both;
/// a link the member planted at the name is replaced, never followed, so `platformd`'s file stays as it was.
fn helper_writes_an_own_file_as_the_user(uid: &str, call: &str, name: &str) -> TestResult {
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt as _;
    let scratch = Scratch::new()?;
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o711))?;
    let dir = scratch.0.join("member");
    fs::create_dir(&dir)?;
    let n: u32 = uid.parse()?;
    rustix::fs::setxattr(
        &dir,
        "system.posix_acl_access",
        &acl(n, 0o7),
        rustix::fs::XattrFlags::empty(),
    )?;
    let secret = scratch.0.join("platformd-secret");
    fs::write(&secret, "platformd's key")?;
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
    let plant = format!("ln -s {} {}/{name}", secret.display(), dir.display());
    let out = std::process::Command::new(LAUNCH)
        .args(["run", "--uid", uid, "--", "/bin/sh", "-c", &plant])
        .env_clear()
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut helper = std::process::Command::new(LAUNCH)
        .args([call, "--uid", uid, "--dir", &dir.display().to_string()])
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    helper
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(b"KEY of the member")?;
    let out = helper.wait_with_output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta = fs::symlink_metadata(dir.join(name))?;
    assert!(meta.is_file());
    assert_eq!((meta.uid(), meta.mode() & 0o7777), (n, 0o600));
    assert_eq!(fs::read_to_string(&secret)?, "platformd's key");
    assert!(!dir.join(format!(".{name}.new")).exists());
    Ok(())
}

/// `read` as the user: the member's own segment is listed and read; a link it planted to a file of `platformd`'s
/// and a FIFO are left out of the listing and refused, and nothing of the file is read.
fn helper_reads_events_as_the_user(uid: &str) -> TestResult {
    let scratch = Scratch::new()?;
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o711))?;
    let dir = scratch.0.join("member");
    fs::create_dir(&dir)?;
    let n: u32 = uid.parse()?;
    rustix::fs::setxattr(
        &dir,
        "system.posix_acl_access",
        &acl(n, 0o7),
        rustix::fs::XattrFlags::empty(),
    )?;
    let secret = scratch.0.join("platformd-secret");
    fs::write(&secret, "platformd's key")?;
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600))?;
    let events = dir.join("events");
    let e = events.display();
    let plant = format!(
        "mkdir {e} && printf '{{\"event\":1}}\\n' > {e}/ev.000001.jsonl && ln -s {} {e}/ev.000002.jsonl && \
         mkfifo {e}/ev.000003.jsonl",
        secret.display()
    );
    let out = std::process::Command::new(LAUNCH)
        .args(["run", "--uid", uid, "--", "/bin/sh", "-c", &plant])
        .env_clear()
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let read = |extra: &[&str]| {
        std::process::Command::new(LAUNCH)
            .args(["read", "--uid", uid, "--dir", &e.to_string()])
            .args(extra)
            .env_clear()
            .output()
    };
    let listed = read(&[])?;
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert_eq!(String::from_utf8(listed.stdout)?, "1 12\n");
    let first = read(&["--segment", "1"])?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, b"{\"event\":1}\n");
    for planted in ["2", "3"] {
        let got = read(&["--segment", planted])?;
        assert_eq!(got.status.code(), Some(126), "segment {planted}");
        assert!(got.stdout.is_empty(), "segment {planted}");
    }
    let cleaned = std::process::Command::new(LAUNCH)
        .args(["clean", "--uid", uid, "--dir", &dir.display().to_string()])
        .env_clear()
        .output()?;
    assert!(
        cleaned.status.success(),
        "{}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    Ok(())
}

/// Runs `launch clean --uid <uid>` when dropped, so a test that fails (or panics) part way leaves no process of the
/// test user running, such as busy fork loops that would load the host until someone cleans that uid (Fable
/// cfa04d5d1 nit). After a passing test there is nothing left, and the extra `clean` ends nothing.
struct CleansUser<'a>(&'a str);

impl Drop for CleansUser<'_> {
    fn drop(&mut self) {
        let _ended = std::process::Command::new(LAUNCH)
            .args(["clean", "--uid", self.0])
            .env_clear()
            .output();
    }
}

/// More than the 256 pidfds a `clean` pass holds, each process forking in a loop: one `clean` still ends them all,
/// since a pass stops every process it finds (Fable 4a9ef2808, finding 1).
fn one_clean_ends_more_forking_processes_than_it_holds_pidfds_for(uid: &str) -> TestResult {
    let _cleans = CleansUser(uid);
    let mut parent = std::process::Command::new(LAUNCH)
        .args(["run", "--uid", uid, "--", "/bin/sh", "-c"])
        .arg(
            "i=0; while [ $i -lt 300 ]; do (while :; do /bin/true; done) & i=$((i+1)); done; \
             while :; do sleep 1; done",
        )
        .env_clear()
        .spawn()?;
    running_as(&mut parent, uid, "sh")?;
    // More processes than `clean` holds pidfds for must exist before it starts (Fable 6fa2609c0 nit).
    let started = std::time::Instant::now();
    loop {
        let found = std::process::Command::new("pgrep")
            .args(["-c", "-U", uid])
            .output()?;
        let count: usize = String::from_utf8_lossy(&found.stdout).trim().parse()?;
        if count > 256 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "only {count} processes"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut clean = std::process::Command::new(LAUNCH)
        .args(["clean", "--uid", uid])
        .env_clear()
        .spawn()?;
    let status = exited(&mut clean)?;
    assert!(status.success(), "{status}");
    assert_eq!(exited(&mut parent)?.signal(), Some(9));
    let left = std::process::Command::new("pgrep")
        .args(["-U", uid])
        .output()?;
    assert!(
        left.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&left.stdout)
    );
    Ok(())
}

/// A member process that loops `kill -STOP -1` stops every process its user may signal; the `signal` and `clean`
/// helpers keep `platformd`'s real and saved uid, so they are not among them and still finish: `signal` kills a
/// process of the user, `clean` ends the loop itself (Fable 11fded480 F1). A helper the loop stopped would run
/// into the hang guard instead.
fn helper_outlasts_a_member_that_stops_its_whole_user(uid: &str) -> TestResult {
    let _cleans = CleansUser(uid);
    let run = |program: &[&str]| {
        std::process::Command::new(LAUNCH)
            .args(["run", "--uid", uid, "--"])
            .args(program)
            .env_clear()
            .spawn()
    };
    let mut looper = run(&[
        "/bin/sh",
        "-c",
        "while :; do kill -STOP -1 2>/dev/null; done",
    ])?;
    running_as(&mut looper, uid, "sh")?;
    let mut sleeper = run(&["/usr/bin/sleep", "600"])?;
    running_as(&mut sleeper, uid, "sleep")?;
    let stat = fs::read_to_string(format!("/proc/{}/stat", sleeper.id()))?;
    let rest = &stat[stat.rfind(')').ok_or("stat")? + 1..];
    let ticks = rest.split_whitespace().nth(19).ok_or("stat")?.to_owned();
    let pid = sleeper.id().to_string();
    let mut signal = std::process::Command::new(LAUNCH)
        .args([
            "signal", "--uid", uid, "--pid", &pid, "--ticks", &ticks, "--signal", "KILL",
        ])
        .env_clear()
        .spawn()?;
    assert!(exited(&mut signal)?.success());
    assert_eq!(exited(&mut sleeper)?.signal(), Some(9));
    let mut clean = std::process::Command::new(LAUNCH)
        .args(["clean", "--uid", uid])
        .env_clear()
        .spawn()?;
    assert!(exited(&mut clean)?.success());
    assert_eq!(exited(&mut looper)?.signal(), Some(9));
    Ok(())
}

/// `run` refuses an engine in a directory others may write to (so another user could swap it), with its code and
/// line, and never runs it: the real helper's refusal, which the ordinary tests leave to [`REFUSING_HELPER`].
fn helper_refuses_an_engine_others_may_replace(uid: &str) -> TestResult {
    let scratch = Scratch::new()?;
    let open = scratch.0.join("open");
    fs::create_dir(&open)?;
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777))?;
    let ran = scratch.0.join("ran");
    let bin = open.join("engine");
    fs::write(&bin, format!("#!/bin/sh\n: > {}\n", ran.display()))?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    let out = std::process::Command::new(LAUNCH)
        .args(["run", "--uid", uid, "--"])
        .arg(&bin)
        .env_clear()
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(126), "{stderr}");
    assert!(stderr.starts_with("krishiv-launch: refused: "), "{stderr}");
    assert!(!ran.exists());
    Ok(())
}

/// Waits until `pid` runs `comm` (its exec done) as effective user `uid`. The child is reaped and the test fails
/// if it ends first or the hang guard runs out.
fn running_as(child: &mut std::process::Child, uid: &str, comm: &str) -> TestResult {
    for _ in 0..3000 {
        if let Some(status) = child.try_wait()? {
            return Err(format!("the helper ended before it ran {comm}: {status}").into());
        }
        let status = fs::read_to_string(format!("/proc/{}/status", child.id())).unwrap_or_default();
        let euid = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|ids| ids.split_whitespace().nth(1));
        let name = fs::read_to_string(format!("/proc/{}/comm", child.id())).unwrap_or_default();
        if euid == Some(uid) && name.trim_end() == comm {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!("the helper did not run {comm} as {uid} within the hang guard").into())
}

/// The child's exit status, or a failure once the hang guard (60 s) runs out, the child then killed and reaped.
fn exited(
    child: &mut std::process::Child,
) -> Result<std::process::ExitStatus, Box<dyn std::error::Error>> {
    for _ in 0..3000 {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("the child did not end within the hang guard".into())
}

/// `run` changes to the user, with one group and no capability left.
fn helper_changes_to_the_user_and_leaves_no_capability(uid: &str) -> TestResult {
    let out = std::process::Command::new(LAUNCH)
        .args(["run", "--uid", uid, "--", "/bin/sh", "-c"])
        .arg("id -u; id -G; grep -E '^(CapInh|CapPrm|CapEff|CapAmb|NoNewPrivs):' /proc/self/status")
        .env_clear()
        .output()?;
    let stdout = String::from_utf8(out.stdout)?;
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some(uid));
    assert_eq!(
        lines.next().map(|g| g.split_whitespace().count()),
        Some(1),
        "one group, no supplementary ones"
    );
    // Every field exactly once with its value: a missing field is a failure, not a skipped check.
    let mut seen = std::collections::BTreeMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or("a status line")?;
        assert!(
            seen.insert(key.to_owned(), value.trim().to_owned())
                .is_none(),
            "{key} twice"
        );
    }
    let zero = "0000000000000000";
    let want: std::collections::BTreeMap<String, String> = [
        ("CapAmb", zero),
        ("CapEff", zero),
        ("CapInh", zero),
        ("CapPrm", zero),
        ("NoNewPrivs", "1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(seen, want);
    Ok(())
}

/// `/usr/bin/sleep` run as the user ends on `signal TERM` (and not on a wrong start time), and `clean` ends the
/// user's processes and empties a member directory made with its access list.
fn helper_signals_and_cleans_as_the_user(uid: &str) -> TestResult {
    let spawn = || {
        std::process::Command::new(LAUNCH)
            .args(["run", "--uid", uid, "--", "/usr/bin/sleep", "600"])
            .env_clear()
            .spawn()
    };
    let ticks = |pid: u32| -> Result<String, Box<dyn std::error::Error>> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let rest = &stat[stat.rfind(')').ok_or("stat")? + 1..];
        Ok(rest.split_whitespace().nth(19).ok_or("stat")?.to_owned())
    };
    let mut sleeper = spawn()?;
    running_as(&mut sleeper, uid, "sleep")?;
    let pid = sleeper.id().to_string();
    let t = ticks(sleeper.id())?;
    // A wrong start time is not this process: nothing is sent, and that is no error.
    let wrong = std::process::Command::new(LAUNCH)
        .args([
            "signal", "--uid", uid, "--pid", &pid, "--ticks", "1", "--signal", "TERM",
        ])
        .env_clear()
        .status()?;
    assert!(wrong.success());
    assert!(sleeper.try_wait()?.is_none());
    let sent = std::process::Command::new(LAUNCH)
        .args([
            "signal", "--uid", uid, "--pid", &pid, "--ticks", &t, "--signal", "TERM",
        ])
        .env_clear()
        .status()?;
    assert!(sent.success());
    assert_eq!(exited(&mut sleeper)?.signal(), Some(15));

    let scratch = Scratch::new()?;
    let dir = scratch.0.join("member");
    fs::create_dir(&dir)?;
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o711))?;
    let n: u32 = uid.parse()?;
    rustix::fs::setxattr(
        &dir,
        "system.posix_acl_access",
        &acl(n, 0o7),
        rustix::fs::XattrFlags::empty(),
    )?;
    let mut sleeper = spawn()?;
    running_as(&mut sleeper, uid, "sleep")?;
    let out = std::process::Command::new(LAUNCH)
        .args([
            "run",
            "--uid",
            uid,
            "--",
            "/usr/bin/mkdir",
            "-m",
            "0",
            &dir.join("locked").display().to_string(),
        ])
        .env_clear()
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cleaned = std::process::Command::new(LAUNCH)
        .args(["clean", "--uid", uid, "--dir", &dir.display().to_string()])
        .env_clear()
        .output()?;
    assert!(
        cleaned.status.success(),
        "{}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    assert_eq!(exited(&mut sleeper)?.signal(), Some(9));
    assert!(dir.exists());
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    Ok(())
}

const LOG_WRITER: &str = env!("CARGO_BIN_EXE_krishiv-logwriter");

fn writer_config(root: &Path, slot: u16) -> LocalConfig {
    LocalConfig {
        log_writer: Some(PathBuf::from(LOG_WRITER)),
        ..config(root, slot)
    }
}

/// Prints a line to each stream, notes what its stdout and stderr are, then runs as [`ENGINE`].
const PRINTING_ENGINE: &str = "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\necho to-stdout\necho to-stderr >&2\n\
     o=$(readlink /proc/$$/fd/1)\ne=$(readlink /proc/$$/fd/2)\necho \"$o\" > fd1\necho \"$e\" > fd2\n: > ready\nwhile :; do sleep 0.05; done\n";

#[tokio::test]
async fn local_passes_the_lifecycle_with_the_log_writer() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = LocalBackend::new(writer_config(&scratch.0, 3), install, probe.clone())?;
    let s = spec(&bin);
    created(&b, &probe, &s).await?;
    lifecycle(
        &b,
        &install,
        &s,
        &trust("two"),
        Duration::from_secs(5),
        &Sleep,
        100,
        &Files(&b),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_members_output_goes_through_one_pipe_to_its_writer_and_the_ring_ends_with_the_mark()
-> TestResult {
    use krishiv_platform_logring::reader::{self, Place};
    use krishiv_platform_logring::{End, RingKind};

    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, PRINTING_ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = LocalBackend::new(writer_config(&scratch.0, 13), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    b.start(&r).await?;
    running(&b, &r).await?;
    // The member holds the pipe's write end on both streams, never a file of `platformd`'s.
    let work = dir.join("work");
    let fd1 = fs::read_to_string(work.join("fd1"))?;
    assert!(fd1.starts_with("pipe:"), "stdout is {fd1}");
    assert_eq!(fd1, fs::read_to_string(work.join("fd2"))?);
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    assert!(Path::new(&format!("/proc/{writer}")).exists());
    // A second start finds the state and answers as before; the ring is not made again.
    b.start(&r).await?;

    b.stop(&r, Duration::from_secs(5)).await?;
    let ring = dir.join("logs");
    let mut read = reader::read(&ring, RingKind::Log, &Place::default(), 1 << 20)?;
    for _ in 0..250 {
        if read.end.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        read = reader::read(&ring, RingKind::Log, &Place::default(), 1 << 20)?;
    }
    assert_eq!(read.end, Some(End::PipesClosed));
    // In order, through one pipe (the shell may add its own `Terminated` line for the `sleep` the stop ended).
    assert!(
        read.data.starts_with(b"to-stdout\nto-stderr\n"),
        "{:?}",
        String::from_utf8_lossy(&read.data)
    );
    assert!(!dir.join("logs").join("stdout.log").exists());

    b.delete(&r).await?;
    assert!(!dir.exists());
    assert!(
        !Path::new(&format!("/proc/{writer}")).exists(),
        "the writer was not reaped"
    );
    Ok(())
}

#[tokio::test]
async fn a_start_whose_engine_did_not_spawn_ends_its_writer_and_leaves_the_member_startable()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = LocalBackend::new(writer_config(&scratch.0, 22), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    // Not executable at the first start: the engine's spawn fails after the writer's.
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o644))?;
    let dir = b.config().root.join(s.member_id.to_string());
    let first = b.start(&r).await;
    assert!(
        matches!(first, Err(BackendError::Invalid { .. })),
        "{first:?}"
    );
    assert!(!dir.join("logs").exists(), "the unused ring was left");
    assert!(!dir.join("state.json").exists());
    // The retry is a first start: a new ring and writer, then the engine.
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    b.start(&r).await?;
    running(&b, &r).await?;
    // A new ring and a writer that runs (its first segment is the writer's own to make, in its own time).
    assert!(dir.join("logs").is_dir());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    assert!(Path::new(&format!("/proc/{writer}")).exists());
    b.stop(&r, Duration::from_secs(5)).await?;
    b.delete(&r).await?;
    assert!(!dir.exists());
    Ok(())
}

/// The member's log writer's cgroup, beside the member's (`w-<member>`). a start dropped while its log writer moves
/// into its cgroup (a lease lost mid-start) leaves the writer tracked, so the retried start ends it, removes its
/// unused ring and starts the member, rather than refusing the ring as "started before"; `delete` then leaves no
/// cgroup.
#[tokio::test]
async fn in_the_cgroup_form_a_start_dropped_while_its_writer_moves_is_retried() -> TestResult {
    let Some(cg) =
        TestCgroup::new("in_the_cgroup_form_a_start_dropped_while_its_writer_moves_is_retried")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let mut c = writer_config(&scratch.0, 7);
    c.cgroup = Some(cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    // The window (spawned, not yet in its cgroup) is the trampoline's fork and exec: tried with fresh members
    // until a start is seen suspended in it.
    for _ in 0..20 {
        let s = spec(&bin);
        let r = created(&b, &probe, &s).await?;
        let wcg = writer_cgroup(&cg, install, &s);
        // The writer's cgroup exists (made just before the spawn) and holds no process: the start is suspended
        // in the move's wait. The watcher runs only while the start is suspended (one task).
        let moving = async {
            loop {
                if wcg.exists()
                    && fs::read_to_string(wcg.join("cgroup.procs"))?
                        .trim()
                        .is_empty()
                {
                    return Ok::<_, std::io::Error>(());
                }
                tokio::task::yield_now().await;
            }
        };
        let dropped = tokio::select! {
            biased;
            seen = moving => {
                seen?;
                true
            }
            started = b.start(&r) => {
                started?;
                false
            }
        };
        if dropped {
            b.start(&r).await?;
            assert!(b.observe(&r).await?.state.is_alive());
        }
        b.delete(&r).await?;
        assert!(!wcg.exists(), "the writer's cgroup is left");
        if dropped {
            return Ok(());
        }
    }
    Err("no start was seen suspended while its writer moved into its cgroup".into())
}

fn writer_cgroup(cgroup: &TestCgroup, install: InstallId, s: &MemberSpec) -> PathBuf {
    cgroup
        .0
        .join(format!("i-{}", install.0))
        .join(format!("w-{}", s.member_id))
}

#[tokio::test]
async fn in_the_cgroup_form_the_writer_runs_in_its_own_cgroup_which_delete_removes() -> TestResult {
    let Some(cg) = TestCgroup::new(
        "in_the_cgroup_form_the_writer_runs_in_its_own_cgroup_which_delete_removes",
    )?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, PRINTING_ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let mut c = writer_config(&scratch.0, 14);
    c.cgroup = Some(cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    let wcg = writer_cgroup(&cg, install, &s);
    assert!(!wcg.exists(), "the writer's cgroup is made at start");
    b.start(&r).await?;
    running(&b, &r).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .and_then(|p| i32::try_from(p).ok())
        .ok_or("no writer_pid in state.json")?;
    assert!(in_cgroup(&wcg, writer), "the writer is not in its cgroup");
    assert!(
        !in_cgroup(&member_cgroup(&cg, install, &s), writer),
        "the writer is in the member's cgroup"
    );
    // The trampoline `exec`s the writer: the pid in the cgroup runs it, not the shell.
    let cmdline =
        String::from_utf8_lossy(&fs::read(format!("/proc/{writer}/cmdline"))?).into_owned();
    assert!(
        cmdline.starts_with(LOG_WRITER) && !cmdline.contains("cgroup.procs"),
        "{cmdline:?}"
    );
    let read = |name: &str| fs::read_to_string(wcg.join(name)).map(|v| v.trim().to_owned());
    assert_eq!(read("memory.max")?, WRITER_MEMORY_MAX.to_string());
    assert_eq!(read("memory.oom.group")?, "1");
    assert_eq!(read("pids.max")?, "4");
    assert_eq!(read("cgroup.max.depth")?, "0");
    if wcg.join("memory.swap.max").exists() {
        assert_eq!(read("memory.swap.max")?, "0");
    }
    // The boot id of the start is kept beside the writer (2c compares it).
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    assert_eq!(
        state.get("boot_id").and_then(Value::as_str),
        Some(boot.trim())
    );
    // The member's stop does not end its writer: it drains the ended pipe and writes the clean end.
    b.stop(&r, Duration::from_secs(5)).await?;
    let ring = dir.join("logs");
    let mut ended = None;
    for _ in 0..250 {
        let read = krishiv_platform_logring::reader::read(
            &ring,
            krishiv_platform_logring::RingKind::Log,
            &krishiv_platform_logring::reader::Place::default(),
            1 << 20,
        )?;
        if read.end.is_some() {
            ended = read.end;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ended, Some(krishiv_platform_logring::End::PipesClosed));
    b.delete(&r).await?;
    assert!(!wcg.exists(), "delete left the writer's cgroup");
    assert!(!Path::new(&format!("/proc/{writer}")).exists());
    Ok(())
}

#[tokio::test]
async fn the_start_sweep_ends_a_writer_whose_member_directory_is_gone() -> TestResult {
    let Some(cg) = TestCgroup::new("the_start_sweep_ends_a_writer_whose_member_directory_is_gone")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let config = || {
        let mut c = writer_config(&scratch.0, 19);
        c.cgroup = Some(cg.0.clone());
        c
    };
    let b = LocalBackend::new(config(), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    // `platformd` goes away and the member's directory is removed by hand, with the member and its writer running.
    drop(b);
    fs::remove_dir_all(&dir)?;
    let again = LocalBackend::new(config(), install, probe.clone())?;
    assert_eq!(again.start_sweep().removed, vec![s.member_id]);
    assert!(
        again.start_sweep().kept.is_empty(),
        "{:?}",
        again.start_sweep().kept
    );
    assert!(!member_cgroup(&cg, install, &s).exists());
    assert!(!writer_cgroup(&cg, install, &s).exists());
    // The writer was the dropped backend's child, so it stays a zombie until this process reaps it; it no
    // longer runs.
    let stat = fs::read_to_string(format!("/proc/{writer}/stat")).unwrap_or_default();
    assert!(
        stat.is_empty() || stat.contains(") Z "),
        "the writer still runs: {stat}"
    );
    Ok(())
}

/// The writer's `memory.max`: 16 MiB of its own plus its ring's two segments, each with 64 KiB for its header.
const WRITER_MEMORY_MAX: u64 = (16 << 20) + 2 * ((16 << 20) + (64 << 10));

/// An engine that prints 64 MiB (four times a ring segment) as fast as the pipe takes it, then is ready.
/// The flood: [`FLOOD_BYTES`] of 65-byte lines, whole lines only; a failed `head` ends the engine without `ready`.
/// Nothing else reaches the pipe: the shell's stderr goes to `/dev/null` after the flood, so the stop's
/// `Terminated` line for its `sleep` is not in the stream.
const FLOODING_ENGINE: &str = "#!/bin/sh\ntrap 'exit 0' TERM\ntrap ':' HUP\n\
     yes 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef | head -c 67108860 || exit 1\n\
     exec 2>/dev/null\n: > ready\nwhile :; do sleep 0.05; done\n";

/// The bytes [`FLOODING_ENGINE`] prints: 1,032,444 lines of 65 bytes, just under 64 MiB.
const FLOOD_BYTES: u64 = 67_108_860;

/// The writer's `memory.max` holds for a member that prints faster than the disk writes back ("Not checked"):
/// the ring's pages are charged to `w-<member>`, dirty on a disk and never reclaimed on `tmpfs`, so the limit
/// counts the whole ring (16 MiB alone was OOM-killed in both).
#[tokio::test]
async fn in_the_cgroup_form_a_writer_under_a_flood_of_output_is_not_oom_killed() -> TestResult {
    let Some(cg) =
        TestCgroup::new("in_the_cgroup_form_a_writer_under_a_flood_of_output_is_not_oom_killed")?
    else {
        return Ok(());
    };
    a_writer_under_a_flood(&cg, &Scratch::new()?, 15).await
}

/// As above, with the ring on the disk.
#[tokio::test]
async fn in_the_cgroup_form_a_writer_on_disk_under_a_flood_of_output_is_not_oom_killed()
-> TestResult {
    let Some(cg) = TestCgroup::new(
        "in_the_cgroup_form_a_writer_on_disk_under_a_flood_of_output_is_not_oom_killed",
    )?
    else {
        return Ok(());
    };
    a_writer_under_a_flood(&cg, &Scratch::on_disk()?, 16).await
}

async fn a_writer_under_a_flood(cg: &TestCgroup, scratch: &Scratch, slot: u16) -> TestResult {
    let bin = engine(&scratch.0, FLOODING_ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let mut c = writer_config(&scratch.0, slot);
    c.cgroup = Some(cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    // `ready` comes after the last byte went into the pipe: the writer has read all but a pipe's worth. No wall
    // clock bounds the wait (how fast 64 MiB goes through depends on the host's load, and this test is about the
    // writer's memory, not its speed): it ends when `ready` is there or the member has ended; the runner's
    // slow-timeout guards a hang.
    let ready = loop {
        if dir.join("work").join("ready").exists() {
            break true;
        }
        if !b.observe(&r).await?.state.is_alive() {
            break dir.join("work").join("ready").exists();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(ready, "the engine ended before it printed its 64 MiB");
    let wcg = writer_cgroup(cg, install, &s);
    assert_eq!(
        fs::read_to_string(wcg.join("memory.max"))?.trim(),
        WRITER_MEMORY_MAX.to_string()
    );
    let events = fs::read_to_string(wcg.join("memory.events"))?;
    let count = |key: &str| {
        events
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    assert_eq!(count("oom_kill "), Some(0), "memory.events: {events}");
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    let stat = fs::read_to_string(format!("/proc/{writer}/stat"))?;
    assert!(!stat.contains(") Z "), "the writer ended: {stat}");
    // It drains to the clean end once the member stops.
    b.stop(&r, Duration::from_secs(5)).await?;
    // Read on from each batch's end: the ring holds up to 32 MiB, the end mark comes after it. Drained to an
    // empty batch after the end, the stream total counts every byte printed, the ones rotation overwrote
    // too.
    let mut ended = None;
    let mut place = krishiv_platform_logring::reader::Place::default();
    let mut drained = false;
    for _ in 0..500 {
        let read = krishiv_platform_logring::reader::read(
            &dir.join("logs"),
            krishiv_platform_logring::RingKind::Log,
            &place,
            16 << 20,
        )?;
        let empty = read.data.is_empty();
        if read.end.is_some() {
            ended = read.end;
        }
        place = read.next;
        if ended.is_some() && empty {
            drained = true;
            break;
        }
        if empty {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    assert!(drained, "the ring was not drained to its end");
    assert_eq!(place.bytes, FLOOD_BYTES);
    assert_eq!(ended, Some(krishiv_platform_logring::End::PipesClosed));
    let events = fs::read_to_string(wcg.join("memory.events"))?;
    assert!(
        events.lines().any(|l| l == "oom_kill 0"),
        "memory.events: {events}"
    );
    b.delete(&r).await?;
    Ok(())
}

/// A log writer that never reads its pipe and never ends by itself (`exec`, so a kill of the child ends it).
const STUCK_WRITER: &str = "#!/bin/sh\nexec sleep 3600\n";

/// `delete` of a member whose writer did not drain: the writer is ended past the drain, within the drain plus the
/// kill wait, and in the cgroup form its cgroup is removed.
async fn a_writer_that_does_not_drain(slot: u16, cg: Option<&TestCgroup>) -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let stuck = scratch.0.join("stuck-writer");
    fs::write(&stuck, STUCK_WRITER)?;
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755))?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let mut c = config(&scratch.0, slot);
    c.log_writer = Some(stuck);
    c.cgroup = cg.map(|cg| cg.0.clone());
    let b = LocalBackend::new(c, install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    b.stop(&r, Duration::from_secs(5)).await?;
    let asked = std::time::Instant::now();
    b.delete(&r).await?;
    let took = asked.elapsed();
    // Past the 5 s drain (the writer never ends by itself), within the drain plus the 5 s kill wait and slack.
    assert!(took >= Duration::from_millis(4_900), "delete took {took:?}");
    assert!(took < Duration::from_secs(12), "delete took {took:?}");
    assert!(!dir.exists());
    assert!(
        !Path::new(&format!("/proc/{writer}")).exists(),
        "the writer runs or was not reaped"
    );
    if let Some(cg) = cg {
        assert!(
            !writer_cgroup(cg, install, &s).exists(),
            "delete left the writer's cgroup"
        );
    }
    Ok(())
}

/// The third branch of the writer's end: without a cgroup, a writer this `platformd` did not start (adopted after
/// a restart: known only by `state.json`'s pid and start time) that does not drain is killed past the drain, and
/// `delete` answers only once it has ended.
#[tokio::test]
async fn an_adopted_writer_that_does_not_drain_is_killed_and_waited_for_at_delete() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let stuck = scratch.0.join("stuck-writer");
    fs::write(&stuck, STUCK_WRITER)?;
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755))?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let config = || {
        let mut c = config(&scratch.0, 17);
        c.log_writer = Some(stuck.clone());
        c
    };
    let b = LocalBackend::new(config(), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let writer = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    // `platformd` restarts: the new backend knows the writer only by its recorded pid and start time.
    drop(b);
    let again = LocalBackend::new(config(), install, probe.clone())?;
    let asked = std::time::Instant::now();
    again.delete(&r).await?;
    let took = asked.elapsed();
    assert!(took >= Duration::from_millis(4_900), "delete took {took:?}");
    assert!(took < Duration::from_secs(12), "delete took {took:?}");
    assert!(!dir.exists());
    // The writer was the dropped backend's child, so it is a zombie of this process until reaped, or gone.
    let stat = fs::read_to_string(format!("/proc/{writer}/stat")).unwrap_or_default();
    assert!(
        stat.is_empty() || stat.contains(") Z "),
        "the writer still runs: {stat}"
    );
    Ok(())
}

#[tokio::test]
async fn a_writer_that_does_not_drain_is_killed_and_reaped_at_delete() -> TestResult {
    a_writer_that_does_not_drain(9, None).await
}

#[tokio::test]
async fn in_the_cgroup_form_a_writer_that_does_not_drain_is_killed_and_its_cgroup_removed()
-> TestResult {
    let Some(cg) = TestCgroup::new(
        "in_the_cgroup_form_a_writer_that_does_not_drain_is_killed_and_its_cgroup_removed",
    )?
    else {
        return Ok(());
    };
    a_writer_that_does_not_drain(10, Some(&cg)).await
}

#[tokio::test]
async fn a_create_that_failed_after_the_users_directories_is_removed_by_the_member_id() -> TestResult
{
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let probe = Probe::default();
    let install = InstallId(fresh());
    let b = LocalBackend::new(users_config(&scratch.0, 6)?, install, probe.clone())?;
    let mut s = spec(&bin);
    s.run_as = Some(61_000);
    // The token cannot be written (a directory holds its name), so `create` fails after it made the member's
    // directory and the identity directory, both with the user's access list, and before `member.json`.
    let members = scratch.0.join("members");
    let identity = members.join(format!("{}.identity", s.member_id));
    // The root as `create` makes it (an existing one writable by group or others is refused).
    fs::create_dir(&members)?;
    fs::set_permissions(&members, fs::Permissions::from_mode(0o711))?;
    fs::create_dir_all(identity.join("token").join("in-the-way"))?;
    assert!(b.create(&s).await.is_err());
    let dir = member_dir(&b, &s);
    let data = b.config().root.join(s.member_id.to_string());
    assert!(dir.exists() && identity.exists() && data.exists());
    assert!(!data.join("member.json").exists());
    // A restart without `compute.local_users` cannot see the user's directories: the half object's `user` file
    // makes its delete refuse, so the user is held back instead of freed while they name it (second read).
    let without = LocalBackend::new(config(&scratch.0, 6), install, probe.clone())?;
    // A sweep with no grace (the start sweep's would not reach a fresh half object at all): the half
    // object is kept with the refusal, and its three directories stay.
    let sweep = without.sweep_half_objects(Duration::ZERO)?;
    assert!(sweep.removed.is_empty(), "{sweep:?}");
    assert!(
        matches!(&sweep.kept[..], [(m, BackendError::Invalid { .. })] if *m == s.member_id),
        "{sweep:?}"
    );
    assert!(dir.exists() && identity.exists() && data.exists());
    assert!(matches!(
        without.delete_member(&s.member_id).await,
        Err(BackendError::Invalid { .. })
    ));
    assert!(dir.exists() && identity.exists() && data.exists());
    // With no reference stored, the member id alone removes both directories before the user is freed;
    // again, with nothing left, it answers `Ok`.
    b.delete_member(&s.member_id).await?;
    assert!(!dir.exists(), "the member's directory names the user");
    assert!(!identity.exists(), "the identity directory names the user");
    assert!(!data.exists());
    b.delete_member(&s.member_id).await?;
    Ok(())
}

/// The writer's pid from the member's `state.json`.
fn writer_pid(b: &LocalBackend<Probe>, s: &MemberSpec) -> Result<i32, Box<dyn std::error::Error>> {
    let dir = b.config().root.join(s.member_id.to_string());
    let state: Value = serde_json::from_str(&fs::read_to_string(dir.join("state.json"))?)?;
    let pid = state
        .get("writer_pid")
        .and_then(Value::as_i64)
        .ok_or("no writer_pid in state.json")?;
    Ok(i32::try_from(pid)?)
}

fn kill_pid(pid: i32) -> TestResult {
    let pid = Pid::from_raw(pid).ok_or("pid 0")?;
    kill_process(pid, Signal::KILL)?;
    Ok(())
}

/// Observes until the member is no longer alive.
async fn ended_seen(
    b: &LocalBackend<Probe>,
    r: &BackendRef,
) -> Result<krishiv_platform_computes::backend::Observed, Box<dyn std::error::Error>> {
    for _ in 0..500 {
        let seen = b.observe(r).await?;
        if !seen.state.is_alive() {
            return Ok(seen);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err("the member never ended".into())
}

/// `sandboxes.md`, "A writer gone before its pipes close": a member alive with its writer gone is ended by that
/// loss, with the exit status of a writer this `platformd` started and reaped; every later `observe` answers
/// the same.
#[tokio::test]
async fn a_member_whose_writer_is_killed_is_ended_by_the_writers_loss() -> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = LocalBackend::new(writer_config(&scratch.0, 26), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&b, &probe, &s).await?;
    b.start(&r).await?;
    running(&b, &r).await?;
    let member = b.pid(&r).await?.ok_or("no member pid")?;
    kill_pid(writer_pid(&b, &s)?)?;
    let seen = ended_seen(&b, &r).await?;
    assert_eq!(
        seen.writer_lost,
        Some(WriterLost {
            exit_status: Some(128 + 9)
        })
    );
    assert!(gone(member).await, "the member outlived its writer's loss");
    // Recorded with the end: the same answer again, and from a new `platformd` over the same directory.
    assert_eq!(b.observe(&r).await?.writer_lost, seen.writer_lost);
    let next = LocalBackend::new(writer_config(&scratch.0, 26), install, probe.clone())?;
    assert_eq!(next.observe(&r).await?.writer_lost, seen.writer_lost);
    b.delete(&r).await?;
    Ok(())
}

/// A member found dead with its writer gone and no clean-end mark ended by that loss, whichever was seen first;
/// a member that crashes while its writer runs is a plain end (the writer drains to the mark).
#[tokio::test]
async fn a_dead_member_with_its_writer_gone_and_no_mark_is_a_loss_and_a_plain_crash_is_not()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let b = LocalBackend::new(writer_config(&scratch.0, 27), install, probe.clone())?;
    let (one, two) = (spec(&bin), spec(&bin));
    let r1 = created(&b, &probe, &one).await?;
    let r2 = created(&b, &probe, &two).await?;
    for r in [&r1, &r2] {
        b.start(r).await?;
        running(&b, r).await?;
    }
    // One: the writer first, then the member, before any `observe` looks.
    let writer = writer_pid(&b, &one)?;
    kill_pid(writer)?;
    for _ in 0..500 {
        if fs::read_to_string(format!("/proc/{writer}/stat")).is_ok_and(|st| {
            st.rsplit(')')
                .next()
                .is_some_and(|t| t.trim_start().starts_with('Z'))
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Kill(&b).crash(&r1).await;
    let seen = ended_seen(&b, &r1).await?;
    assert_eq!(seen.state, ObservedState::Exited { code: None });
    assert_eq!(
        seen.writer_lost,
        Some(WriterLost {
            exit_status: Some(128 + 9)
        })
    );
    // Two: a crash of the member alone.
    Kill(&b).crash(&r2).await;
    let seen = ended_seen(&b, &r2).await?;
    assert_eq!(seen.state, ObservedState::Exited { code: None });
    assert_eq!(seen.writer_lost, None);
    b.delete(&r1).await?;
    b.delete(&r2).await?;
    Ok(())
}

/// Without a cgroup (`survives_platformd_restart = false`) a member and its writer found dead by a `platformd`
/// that never saw the member alive could have ended together (a restart): a plain end, no writer loss.
#[tokio::test]
async fn a_member_and_writer_found_dead_by_a_new_platformd_without_a_cgroup_are_a_plain_end()
-> TestResult {
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let first = LocalBackend::new(writer_config(&scratch.0, 28), install, probe.clone())?;
    let s = spec(&bin);
    let r = created(&first, &probe, &s).await?;
    first.start(&r).await?;
    running(&first, &r).await?;
    let (member, writer) = (
        first.pid(&r).await?.ok_or("no member pid")?,
        writer_pid(&first, &s)?,
    );
    drop(first);
    kill_pid(writer)?;
    kill_pid(member)?;
    assert!(gone(writer).await && gone(member).await);
    let next = LocalBackend::new(writer_config(&scratch.0, 28), install, probe.clone())?;
    let seen = ended_seen(&next, &r).await?;
    assert_eq!(seen.writer_lost, None);
    next.delete(&r).await?;
    Ok(())
}

/// In the cgroup form (`survives_platformd_restart = true`) a new `platformd` that finds a member and its writer
/// dead with no mark, on the boot recorded at the start, calls it a writer loss; on another boot it is a plain end.
#[tokio::test]
async fn in_the_cgroup_form_a_new_platformd_reads_a_loss_on_the_same_boot_only() -> TestResult {
    let Some(cg) =
        TestCgroup::new("in_the_cgroup_form_a_new_platformd_reads_a_loss_on_the_same_boot_only")?
    else {
        return Ok(());
    };
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let install = InstallId(fresh());
    let probe = Probe::default();
    let backend = || {
        let mut c = writer_config(&scratch.0, 29);
        c.cgroup = Some(cg.0.clone());
        LocalBackend::new(c, install, probe.clone())
    };
    let first = backend()?;
    let (same, other) = (spec(&bin), spec(&bin));
    let rs = created(&first, &probe, &same).await?;
    let ro = created(&first, &probe, &other).await?;
    let mut pids = Vec::new();
    for (r, s) in [(&rs, &same), (&ro, &other)] {
        first.start(r).await?;
        running(&first, r).await?;
        pids.push(writer_pid(&first, s)?);
        pids.push(first.pid(r).await?.ok_or("no member pid")?);
    }
    drop(first);
    for pid in &pids {
        kill_pid(*pid)?;
    }
    for pid in pids {
        assert!(gone(pid).await, "{pid} did not end");
    }
    // The other member's start was recorded on another boot.
    let state = scratch
        .0
        .join("computes")
        .join(other.member_id.to_string())
        .join("state.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&state)?)?;
    v["boot_id"] = Value::from("00000000-0000-4000-8000-000000000000");
    fs::write(&state, v.to_string())?;
    let next = backend()?;
    assert_eq!(
        ended_seen(&next, &rs).await?.writer_lost,
        Some(WriterLost { exit_status: None })
    );
    assert_eq!(ended_seen(&next, &ro).await?.writer_lost, None);
    next.delete(&rs).await?;
    next.delete(&ro).await?;
    Ok(())
}

/// A drain that notes each call with whether the member's event file was still there, and refuses the first.
#[derive(Debug, Default)]
struct Drains(std::sync::Mutex<Vec<(MemberId, bool)>>);

impl krishiv_platform_computes::local::events::DrainEvents for Drains {
    fn drain<'a>(
        &'a self,
        member: MemberId,
        dir: &'a std::path::Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let mut calls = self.0.lock().map_err(|e| e.to_string())?;
            calls.push((member, dir.join("ev.1.jsonl").is_file()));
            if calls.len() == 1 {
                return Err("ingest is away".into());
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn delete_drains_the_event_file_before_the_directory_goes() -> TestResult {
    use krishiv_platform_computes::local::events;
    let scratch = Scratch::new()?;
    let bin = engine(&scratch.0, ENGINE)?;
    let drains = std::sync::Arc::new(Drains::default());
    let b = backend(&scratch.0, 4, InstallId(fresh()), &Probe::default())?
        .with_events_drain(drains.clone());
    let s = spec(&bin);
    let r = b.create(&s).await?;
    let dir = b.config().root.join(s.member_id.to_string());
    fs::write(dir.join(events::DIR).join("ev.1.jsonl"), "{}\n")?;

    // The records are not all posted: the member stays whole and the delete is asked again.
    let e = b.delete(&r).await;
    assert!(
        matches!(&e, Err(BackendError::Unavailable { reason }) if reason.contains("ingest is away")),
        "{e:?}"
    );
    assert!(dir.join("member.json").is_file());
    b.delete(&r).await?;
    assert!(!dir.exists());
    assert_eq!(
        *drains.0.lock().map_err(|e| e.to_string())?,
        vec![(s.member_id, true), (s.member_id, true)]
    );
    Ok(())
}
