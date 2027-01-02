// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The manager over a real database and a fake backend: the start, the stops, the looks after a restart, the usage
//! and the sweep.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    ComputeRoute, CreateSandbox, MAX_SECRET_FILE_COUNT, MAX_SECRET_FILES, MAX_SOURCE_HOSTS,
    RequestedBy, SandboxKey, SandboxOwner, SandboxService, SandboxState, SandboxView, SourceHost,
    StopReason, TaskAttempt,
};
use krishiv_platform_sandbox_backend::{
    AllowedHost, Egress, InCellEndpoint, InstallId, InstallKind, IpRange, Isolation, ObservedState,
    Policy, Profile, SandboxError, SandboxSize,
};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, JobId, OrgId, PersonId, PlatformId, RunId, SandboxId, Secret,
    WorkspaceId,
};
use krishiv_sandbox_protocol::{End, FileNameError, UserState};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::fakes::{
    FakeAgents, FakeBackend, FakeIdentities, FakeResults, FakeSettings, Object, World, running,
};
use crate::credential::ControlKey;
use crate::manager::{Config, Manager, Parts, TASK_LIMIT, invalid};
use crate::network::WorkspaceNetwork;
use crate::row::{RESTORED, Row};
use crate::seams::{IdentityError, SettingsUnavailable};
use crate::store::{self, SessionLimits};

mod api;
mod backends;
mod files;
mod output;
mod revocations;

type TestResult = Result<(), Box<dyn Error>>;

const INSTALL: InstallId = InstallId(Uuid::from_u128(1));
const LABELS: [&str; 2] = ["abcdefghijklmnopqrstuvwxyz", "bcdefghijklmnopqrstuvwxyza"];

/// A database with a workspace, a clock and the world the managers work in.
struct Bench {
    db: TestDb,
    clock: Arc<ManualClock>,
    world: World,
    metrics: Arc<Metrics>,
    org: OrgId,
    workspace: WorkspaceId,
}

impl Bench {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let now = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
        let (org, workspace) = workspace(&db, LABELS[0]).await?;
        Ok(Self {
            db,
            clock: Arc::new(ManualClock::at(now)),
            world: World::new(now),
            metrics: Arc::new(Metrics::new()),
            org,
            workspace,
        })
    }

    /// A manager of the install. A second one is the process after a restart, or another replica.
    fn manager(&self) -> Manager {
        self.manager_with(Vec::new())
    }

    /// A manager of an install whose user code reaches `endpoints`.
    fn manager_with(&self, endpoints: Vec<InCellEndpoint>) -> Manager {
        Manager::new(self.parts(endpoints))
    }

    fn parts(&self, endpoints: Vec<InCellEndpoint>) -> Parts {
        Parts {
            store: self.db.store.clone(),
            backends: vec![Arc::new(FakeBackend(self.world.clone()))],
            agents: Arc::new(FakeAgents(self.world.clone())),
            identities: Arc::new(FakeIdentities(self.world.clone())),
            settings: Arc::new(FakeSettings(self.world.clone())),
            results: Some(Arc::new(FakeResults(self.world.clone()))),
            clock: self.clock.clone(),
            metrics: self.metrics.clone(),
            control_key: ControlKey::new(&Zeroizing::new([7; 32])),
            control_key_id: Uuid::from_u128(7),
            config: Config {
                install: INSTALL,
                policy: Policy::new(InstallKind::MultiPerson, None),
                private_ranges: vec![IpRange {
                    network: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)),
                    prefix: 8,
                }],
                endpoints,
                git_endpoints: Vec::new(),
                default_image: None,
            },
        }
    }

    fn now(&self) -> Timestamp {
        self.world.state().now
    }

    fn advance(&self, seconds: i64) {
        let by = SignedDuration::from_secs(seconds);
        self.clock.advance(by);
        self.world.state().now += by;
    }

    /// A task's sandbox with a deadline of ten minutes.
    fn task(&self) -> CreateSandbox {
        CreateSandbox {
            id: SandboxId::from_uuid(Uuid::now_v7()),
            org: self.org,
            workspace: self.workspace,
            owner: SandboxOwner::Person(PersonId::from_uuid(Uuid::from_u128(3))),
            compute: Some(ComputeId::from_uuid(Uuid::from_u128(4))),
            requested_by: RequestedBy::Run {
                job: JobId::from_uuid(Uuid::from_u128(5)),
                run: RunId::from_uuid(Uuid::from_u128(6)),
                task: "load".into(),
                repair_pass: 0,
                attempt: 1,
            },
            profile: Profile::Task,
            size: SandboxSize {
                cpu_millis: 1000,
                memory_bytes: 1 << 30,
                disk_bytes: 1 << 30,
            },
            image: None,
            command: Some(vec!["python".into()]),
            env: BTreeMap::new(),
            mounts: Vec::new(),
            secret_files: BTreeMap::new(),
            files: BTreeMap::new(),
            results: Vec::new(),
            deadline: Some(Duration::from_secs(600)),
            not_after: None,
        }
    }

    /// A task's sandbox that reads a source on `hosts`.
    fn ingest(&self, hosts: &[(&str, u16)]) -> CreateSandbox {
        CreateSandbox {
            requested_by: RequestedBy::Ingest {
                attempt: attempt(),
                hosts: hosts
                    .iter()
                    .map(|(name, port)| SourceHost {
                        name: (*name).to_owned(),
                        port: *port,
                    })
                    .collect(),
            },
            compute: None,
            ..self.task()
        }
    }

    /// A task's sandbox that sends its work to its compute.
    fn route<const N: usize>(&self, routes: [ComputeRoute; N]) -> CreateSandbox {
        CreateSandbox {
            requested_by: RequestedBy::Route {
                attempt: attempt(),
                routes: BTreeSet::from(routes),
                packages: true,
            },
            ..self.task()
        }
    }

    /// A notebook's session.
    fn session(&self) -> CreateSandbox {
        CreateSandbox {
            requested_by: RequestedBy::Notebook(Uuid::now_v7()),
            profile: Profile::Session,
            command: None,
            deadline: None,
            ..self.task()
        }
    }

    /// Waits until the start of `key` has brought it to `state`.
    async fn until(
        &self,
        manager: &Manager,
        key: SandboxKey,
        state: SandboxState,
    ) -> Result<SandboxView, Box<dyn Error>> {
        let mut view = manager.get(key).await?;
        for _ in 0..1000 {
            if view.state == state {
                return Ok(view);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            view = manager.get(key).await?;
        }
        Err(format!("{:?} instead of {state:?}", view.state).into())
    }

    /// Waits until the start gives its claim back: what it does last.
    async fn start(
        &self,
        manager: &Manager,
        request: CreateSandbox,
    ) -> Result<SandboxKey, Box<dyn Error>> {
        let key = request.key();
        manager.create(request).await?;
        self.until(manager, key, SandboxState::Running).await?;
        for _ in 0..1000 {
            if manager.0.renewals.count() > 0 {
                return Ok(key);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err("the start does not end".into())
    }

    async fn row(&self, key: SandboxKey) -> Result<Row, Box<dyn Error>> {
        Ok(store::get(&self.db.store, &key).await?.ok_or("no row")?)
    }

    /// Start and end of every usage interval, in microseconds.
    async fn intervals(&self) -> Result<Vec<(i64, Option<i64>)>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT (extract(epoch FROM started_at) * 1000000)::bigint,
                    (extract(epoch FROM ended_at) * 1000000)::bigint
             FROM sandbox_intervals ORDER BY started_at",
        )
        .fetch_all(&mut admin)
        .await?)
    }

    async fn audited(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT action, coalesce(details::text, '') FROM audit_records
             WHERE action LIKE 'sandbox.%' ORDER BY action",
        )
        .fetch_all(&mut admin)
        .await?)
    }
}

fn attempt() -> TaskAttempt {
    TaskAttempt {
        job: JobId::from_uuid(Uuid::from_u128(5)),
        run: RunId::from_uuid(Uuid::from_u128(6)),
        task: "load".to_owned(),
        repair_pass: 0,
        attempt: 1,
    }
}

/// The ports of the router a sandbox can reach, and one more endpoint.
fn endpoints() -> Vec<InCellEndpoint> {
    [("other", 1), ("connect", 2), ("flight-sql", 3)]
        .map(|(name, port)| InCellEndpoint {
            name: name.to_owned(),
            host: "10.0.0.7".to_owned(),
            port,
        })
        .into()
}

/// A new organization with one workspace.
async fn workspace(db: &TestDb, label: &str) -> Result<(OrgId, WorkspaceId), Box<dyn Error>> {
    let (org, workspace) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(&label[..1])
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region)
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(workspace)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((OrgId::from_uuid(org), WorkspaceId::from_uuid(workspace)))
}

/// Does everything that is due now, as the loop does. Answers how many looks it took.
async fn pass(manager: &Manager) -> Result<usize, Box<dyn Error>> {
    let inner = &manager.0;
    for looks in 0..20 {
        match store::claim(&inner.parts.store, inner.id, inner.now()).await? {
            Some(claim) => inner.look(&claim).await?,
            None => return Ok(looks),
        }
    }
    Err("a sandbox stays due".into())
}

fn refused<T>(answer: Result<T, ApiError>) -> Result<ApiError, Box<dyn Error>> {
    answer.err().ok_or_else(|| "it was not refused".into())
}

fn class(view: &SandboxView) -> Option<&str> {
    view.problem.as_ref().map(|p| p.class)
}

fn unavailable() -> SandboxError {
    SandboxError::Unavailable {
        reason: "no answer".to_owned(),
    }
}

#[tokio::test]
async fn a_task_runs_with_its_files_and_its_deadline_and_ends_with_its_code() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let started = bench.now();
    let mut request = bench.task();
    request.secret_files = BTreeMap::from([(
        "db".parse().map_err(|e| format!("{e:?}"))?,
        Secret::new("hunter2"),
    )]);
    let key = request.key();
    let view = manager.create(request).await?;
    assert_eq!(view.state, SandboxState::Requested);
    let view = bench.until(&manager, key, SandboxState::Running).await?;
    assert!(view.endpoint.is_some());
    // The deadline is the agent's before the files let the code run.
    assert_eq!(
        bench.world.said(),
        ["bootstrap", "deadline", "files token db"]
    );
    assert_eq!(
        bench.row(key).await?.hard_limit_at,
        started + SignedDuration::from_secs(600)
    );

    bench.advance(30);
    let ended = bench.now();
    {
        let mut state = bench.world.state();
        state.status.state = UserState::Ended;
        state.status.end = Some(End::Exited(3));
        state.status.ended_at_ms = Some(ended.as_millisecond());
    }
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.end, Some(End::Exited(3)));
    assert_eq!(view.stop, None);
    assert_eq!(class(&view), None);
    assert!(bench.world.state().objects.is_empty());
    // Used until its code ended, not until somebody looked.
    let ended = ended.as_millisecond() * 1000;
    assert_eq!(
        bench.intervals().await?,
        [(started.as_microsecond(), Some(ended))]
    );
    let audited = bench.audited().await?;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0].0, "sandbox.create");
    Ok(())
}

#[tokio::test]
async fn a_repeated_request_gets_its_sandbox_and_another_one_is_refused() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let request = bench.task();
    let key = bench.start(&manager, request.clone()).await?;
    let again = manager.create(request.clone()).await?;
    assert_eq!(again.state, SandboxState::Running);
    assert_eq!(bench.world.state().specs.len(), 1);

    let mut other = request.clone();
    other.owner = SandboxOwner::Person(PersonId::from_uuid(Uuid::from_u128(99)));
    let error = refused(manager.create(other).await)?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    // Also from another organization, which learns no more than that.
    let (org, workspace) = workspace(&bench.db, LABELS[1]).await?;
    let foreign = CreateSandbox {
        org,
        workspace,
        ..request
    };
    let foreign_key = foreign.key();
    let error = refused(manager.create(foreign).await)?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    let error = refused(manager.get(foreign_key).await)?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    let error = refused(manager.stop(foreign_key, StopReason::Owner).await)?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    assert_eq!(manager.get(key).await?.state, SandboxState::Running);
    Ok(())
}

#[tokio::test]
async fn a_request_that_cannot_be_made_writes_no_row() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let git = RequestedBy::GitOperation {
        copy: Uuid::from_u128(8),
        operation: Uuid::from_u128(9),
        host: "git.example.com".to_owned(),
        port: 22,
    };
    let many = (0..=MAX_SECRET_FILE_COUNT)
        .map(|n| Ok((format!("f{n}").parse()?, Secret::new("x"))))
        .collect::<Result<BTreeMap<_, _>, FileNameError>>()?;
    let named = "named".parse()?;
    let reserved = "token".parse().map_err(|e| format!("{e:?}"))?;
    let requests = [
        CreateSandbox {
            compute: None,
            ..bench.task()
        },
        CreateSandbox {
            requested_by: git.clone(),
            ..bench.task()
        },
        CreateSandbox {
            profile: Profile::Task,
            ..bench.session()
        },
        CreateSandbox {
            profile: Profile::Session,
            deadline: None,
            ..bench.task()
        },
        CreateSandbox {
            requested_by: git.clone(),
            compute: None,
            profile: Profile::Session,
            deadline: None,
            ..bench.task()
        },
        CreateSandbox {
            compute: bench.task().compute,
            ..bench.ingest(&[])
        },
        CreateSandbox {
            profile: Profile::Session,
            deadline: None,
            ..bench.ingest(&[])
        },
        CreateSandbox {
            compute: None,
            ..bench.route([ComputeRoute::SparkConnect])
        },
        CreateSandbox {
            profile: Profile::Session,
            deadline: None,
            ..bench.route([ComputeRoute::SparkConnect])
        },
        bench.route([]),
        // This install has no such endpoint.
        bench.route([ComputeRoute::SparkConnect]),
        CreateSandbox {
            deadline: Some(Duration::from_secs(5)),
            ..bench.session()
        },
        CreateSandbox {
            deadline: Some(Duration::ZERO),
            ..bench.task()
        },
        CreateSandbox {
            secret_files: BTreeMap::from([(reserved, Secret::new("x"))]),
            ..bench.task()
        },
        CreateSandbox {
            secret_files: many,
            ..bench.task()
        },
        // The contents alone are within the limit; the name is counted too.
        CreateSandbox {
            secret_files: BTreeMap::from([(named, Secret::new("x".repeat(MAX_SECRET_FILES)))]),
            ..bench.task()
        },
    ];
    for (n, request) in requests.into_iter().enumerate() {
        let key = request.key();
        let error = refused(manager.create(request).await).map_err(|e| format!("{n}: {e}"))?;
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{n}");
        assert!(store::get(&bench.db.store, &key).await?.is_none(), "{n}");
    }

    if let Ok(settings) = &mut bench.world.state().settings {
        settings.network = WorkspaceNetwork::Allowlist(BTreeSet::new());
    }
    let request = CreateSandbox {
        requested_by: git,
        compute: None,
        ..bench.task()
    };
    let error = refused(manager.create(request).await)?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    bench.world.state().settings = Err(SettingsUnavailable("no answer".into()));
    let error = refused(manager.create(bench.task()).await)?;
    assert_eq!(error.code(), ErrorCode::Unavailable);
    assert!(!error.to_string().contains("no answer"), "{error}");
    assert!(bench.world.state().specs.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_backend_that_is_too_weak_is_never_used() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().caps.isolation = Isolation::None;
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    let view = bench.until(&manager, key, SandboxState::Refused).await?;
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_NO_BACKEND"));
    assert!(bench.world.state().specs.is_empty());
    assert_eq!(pass(&manager).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_backend_weaker_than_the_workspace_asks_for_is_never_used() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    if let Ok(settings) = &mut bench.world.state().settings {
        settings.min_isolation = Some(Isolation::Microvm);
    }
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    let view = bench.until(&manager, key, SandboxState::Refused).await?;
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_NO_BACKEND"));
    assert!(bench.world.state().specs.is_empty());
    Ok(())
}

#[tokio::test]
async fn sessions_past_the_limit_are_refused_and_tasks_are_not() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    if let Ok(settings) = &mut bench.world.state().settings {
        settings.limits = SessionLimits {
            owner: 1,
            workspace: 2,
        };
    }
    let person = |n| SandboxOwner::Person(PersonId::from_uuid(Uuid::from_u128(n)));
    let first = bench.start(&manager, bench.session()).await?;

    let second = bench.session();
    let key = second.key();
    manager.create(second).await?;
    let view = bench.until(&manager, key, SandboxState::Refused).await?;
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_LIMIT"));
    let text = view.problem.map(|p| p.message).unwrap_or_default();
    assert!(text.contains("one person (1)"), "{text}");

    let other = CreateSandbox {
        owner: person(20),
        ..bench.session()
    };
    let key = other.key();
    manager.create(other).await?;
    bench.until(&manager, key, SandboxState::Running).await?;
    let third = CreateSandbox {
        owner: person(21),
        ..bench.session()
    };
    let key = third.key();
    manager.create(third).await?;
    let view = bench.until(&manager, key, SandboxState::Refused).await?;
    let text = view.problem.map(|p| p.message).unwrap_or_default();
    assert!(text.contains("the workspace has"), "{text}");

    let task = bench.task();
    let key = task.key();
    manager.create(task).await?;
    bench.until(&manager, key, SandboxState::Running).await?;

    // One that has ended makes room.
    manager.stop(first, StopReason::Owner).await?;
    pass(&manager).await?;
    let next = bench.session();
    let key = next.key();
    manager.create(next).await?;
    bench.until(&manager, key, SandboxState::Running).await?;
    Ok(())
}

#[tokio::test]
async fn a_stop_ends_the_code_then_the_sandbox_then_its_usage() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let started = bench.now();
    let key = bench.start(&manager, bench.session()).await?;
    bench.world.said();
    bench.advance(20);
    manager.stop(key, StopReason::Owner).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Stopping);
    // Ending: nothing keeps it any more, and a second stop changes nothing.
    let error = refused(manager.keep(key).await)?;
    assert_eq!(error.code(), ErrorCode::NotReady);
    assert_eq!(error.class(), Some("KRISHIV_SANDBOX_STOPPED"));
    manager.stop(key, StopReason::Admin).await?;

    // It stays until the backend has destroyed it.
    bench.world.state().destroy_errors.push_back(unavailable());
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Stopping);
    assert_eq!(bench.world.said(), ["control", "stop"]);
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.stop, Some(StopReason::Owner));
    assert!(bench.world.state().objects.is_empty());
    let intervals = bench.intervals().await?;
    assert_eq!(intervals.len(), 1);
    assert_eq!(intervals[0].0, started.as_microsecond());
    assert!(intervals[0].1.is_some());
    let audited = bench.audited().await?;
    assert_eq!(audited.len(), 2);
    assert_eq!(audited[1].0, "sandbox.stop");
    assert!(audited[1].1.contains("owner"), "{}", audited[1].1);
    Ok(())
}

#[tokio::test]
async fn a_stop_during_the_start_leaves_nothing_behind() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    // Starting: the agent has not answered yet.
    bench.world.state().agent_hangs = true;
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    bench.until(&manager, key, SandboxState::Starting).await?;
    manager.stop(key, StopReason::Owner).await?;
    bench.world.state().agent_hangs = false;
    // Requested: the backend has not answered yet.
    bench.world.state().create_hangs = true;
    let request = bench.task();
    let requested = request.key();
    manager.create(request).await?;
    for _ in 0..1000 {
        if bench.world.state().objects.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    manager.stop(requested, StopReason::Owner).await?;

    // Both starts are lost; the claims lapse.
    bench.advance(61);
    let next = bench.manager();
    pass(&next).await?;
    for key in [key, requested] {
        let view = next.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed);
        assert_eq!(view.stop, Some(StopReason::Owner));
        assert_eq!(class(&view), None);
    }
    assert!(bench.world.state().objects.is_empty());
    // Never ready, never counted.
    assert!(bench.intervals().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lost_start_fails_and_its_sandbox_is_destroyed() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().create_hangs = true;
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    for _ in 0..1000 {
        if !bench.world.state().objects.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The claim of a manager that lives is nobody else's.
    let next = bench.manager();
    assert_eq!(pass(&next).await?, 0);
    bench.advance(61);
    let next = bench.manager();
    pass(&next).await?;
    let view = next.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.stop, None);
    assert!(class(&view).is_some());
    // The backend never said what it made, and it is gone by its id.
    assert!(bench.world.state().objects.is_empty());

    // The same with the sandbox made and its files not given.
    {
        let mut state = bench.world.state();
        state.create_hangs = false;
        state.agent_hangs = true;
    }
    let request = bench.task();
    let key = request.key();
    next.create(request).await?;
    bench.until(&next, key, SandboxState::Starting).await?;
    bench.world.state().agent_hangs = false;
    bench.advance(61);
    let last = bench.manager();
    pass(&last).await?;
    let view = last.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_TIMEOUT"));
    assert!(bench.world.state().objects.is_empty());
    Ok(())
}

#[tokio::test]
async fn code_that_ran_although_its_start_failed_keeps_its_end() -> TestResult {
    let over = Some(End::Exited(0));
    let unknown = Some(End::Unknown);
    // Whether the install keeps results, whether the agent answers, what the backend knows of the end before and after
    // the halt, and the end that is kept.
    for (results, agent, known, halted, expected) in [
        (true, true, None, None, over),
        (false, true, None, None, over),
        (false, false, over, None, over),
        // The backend says so of a sandbox whose code never started too.
        (false, false, unknown, None, None),
        // The code has ended and its container still runs.
        (true, false, None, over, over),
        (false, false, None, over, over),
        // The halt ended the code.
        (false, false, None, unknown, None),
    ] {
        let case = format!("{results} {agent} {known:?} {halted:?}");
        let bench = Bench::new().await?;
        let mut parts = bench.parts(Vec::new());
        if !results {
            parts.results = None;
        }
        let manager = Manager::new(parts);
        {
            // The files arrive and the code runs to its end; only the answer to them is lost.
            let mut state = bench.world.state();
            state.identity_answer_lost = true;
            state.status.state = UserState::Ended;
            state.status.end = over;
        }
        let request = bench.task();
        let key = request.key();
        manager.create(request).await?;
        for _ in 0..1000 {
            if bench.world.said().iter().any(|s| s == "files token") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !agent {
            let mut state = bench.world.state();
            state.agent_down = true;
            state.end_once_halted = halted;
            if known.is_some() {
                let object = state.objects.get_mut(&key.id).ok_or("not made")?;
                object.observed.state = ObservedState::Ended;
                object.observed.end = known;
            }
        }
        for _ in 0..200 {
            if manager.get(key).await?.state == SandboxState::Destroyed {
                break;
            }
            bench.advance(10);
            pass(&manager).await?;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed, "{case}");
        assert!(class(&view).is_some(), "{case}");
        assert_eq!(view.end, expected, "{case}");
    }
    Ok(())
}

/// The code ended by itself, its container still runs, and the agent does not answer the stop.
#[tokio::test]
async fn a_stopped_sandbox_whose_agent_is_lost_keeps_the_end_that_the_halt_shows() -> TestResult {
    for results in [true, false] {
        let bench = Bench::new().await?;
        let mut parts = bench.parts(Vec::new());
        if !results {
            parts.results = None;
        }
        let manager = Manager::new(parts);
        let key = bench.start(&manager, bench.task()).await?;
        {
            let mut state = bench.world.state();
            state.agent_down = true;
            state.end_once_halted = Some(End::Exited(0));
        }
        manager.stop(key, StopReason::Deadline).await?;
        pass(&manager).await?;
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed, "{results}");
        assert_eq!(view.end, Some(End::Exited(0)), "{results}");
    }
    Ok(())
}

/// A sandbox whose code is over or may still run, and whose agent is gone: one whose start failed after the code had
/// what it starts with, or one that is stopping. [`first_end`] looks at it next.
async fn to_end_without_agent(
    bench: &Bench,
    results: bool,
    failed: bool,
) -> Result<(Manager, SandboxKey), Box<dyn Error>> {
    let mut parts = bench.parts(Vec::new());
    if !results {
        parts.results = None;
    }
    let manager = Manager::new(parts);
    if !failed {
        let key = bench.start(&manager, bench.task()).await?;
        bench.world.state().agent_down = true;
        manager.stop(key, StopReason::Deadline).await?;
        return Ok((manager, key));
    }
    bench.world.state().identity_answer_lost = true;
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    for _ in 0..1000 {
        if bench.world.said().iter().any(|s| s == "files token") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    bench.world.state().agent_down = true;
    Ok((manager, key))
}

/// The first look that ends the sandbox. One that starts is given up first, in the same look.
async fn first_end(bench: &Bench, manager: &Manager, key: SandboxKey) -> TestResult {
    for _ in 0..200 {
        pass(manager).await?;
        if manager.get(key).await?.state != SandboxState::Starting {
            return Ok(());
        }
        bench.advance(10);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("the start is not given up".into())
}

/// The cases of [`to_end_without_agent`]: whether the install keeps results, and whether the start failed.
const WITHOUT_AGENT: [(bool, bool); 4] =
    [(true, true), (false, true), (true, false), (false, false)];

#[tokio::test]
async fn a_halted_sandbox_is_kept_until_its_backend_says_how_the_code_ended() -> TestResult {
    for (results, failed) in WITHOUT_AGENT {
        let case = format!("{results} {failed}");
        let bench = Bench::new().await?;
        let (manager, key) = to_end_without_agent(&bench, results, failed).await?;
        {
            let mut state = bench.world.state();
            state.end_once_halted = Some(End::Exited(0));
            // Before the halt and after it.
            state.observe_fails = 2;
        }
        first_end(&bench, &manager, key).await?;
        assert_ne!(
            manager.get(key).await?.state,
            SandboxState::Destroyed,
            "{case}"
        );
        {
            let state = bench.world.state();
            assert!(state.objects.contains_key(&key.id), "{case}");
            assert!(state.said.iter().any(|s| s == "halt"), "{case}");
            assert_eq!(state.observe_fails, 0, "{case}");
        }
        bench.advance(10);
        pass(&manager).await?;
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed, "{case}");
        assert_eq!(view.end, Some(End::Exited(0)), "{case}");
    }
    Ok(())
}

/// That a halt worked is in the row: the next look needs neither a second halt nor an answer to keep the sandbox, also
/// when another manager takes it.
#[tokio::test]
async fn a_halted_sandbox_is_kept_when_the_next_look_gets_no_answer_at_all() -> TestResult {
    for (results, failed) in WITHOUT_AGENT {
        for restarted in [false, true] {
            let case = format!("{results} {failed} {restarted}");
            let bench = Bench::new().await?;
            let (mut manager, key) = to_end_without_agent(&bench, results, failed).await?;
            {
                let mut state = bench.world.state();
                state.end_once_halted = Some(End::Exited(0));
                state.observe_fails = u32::MAX;
            }
            first_end(&bench, &manager, key).await?;
            assert!(bench.row(key).await?.halted_at.is_some(), "{case}");
            if restarted {
                let mut parts = bench.parts(Vec::new());
                if !results {
                    parts.results = None;
                }
                manager = Manager::new(parts);
            }

            bench.world.state().halt_fails = u32::MAX;
            bench.advance(10);
            pass(&manager).await?;
            assert_ne!(
                manager.get(key).await?.state,
                SandboxState::Destroyed,
                "{case}"
            );
            {
                let mut state = bench.world.state();
                assert!(state.objects.contains_key(&key.id), "{case}");
                let halts = state.said.iter().filter(|s| *s == "halt").count();
                assert_eq!((halts, state.halt_fails), (1, u32::MAX), "{case}");
                state.observe_fails = 0;
            }

            bench.advance(10);
            pass(&manager).await?;
            let view = manager.get(key).await?;
            assert_eq!(view.state, SandboxState::Destroyed, "{case}");
            assert_eq!(view.end, Some(End::Exited(0)), "{case}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_backend_that_never_says_how_the_code_ended_is_not_asked_for_ever() -> TestResult {
    for (results, failed) in WITHOUT_AGENT {
        let case = format!("{results} {failed}");
        let bench = Bench::new().await?;
        let (manager, key) = to_end_without_agent(&bench, results, failed).await?;
        bench.world.state().observe_fails = u32::MAX;
        first_end(&bench, &manager, key).await?;
        let since = bench.row(key).await?.halted_at.ok_or("not halted")?;
        let mut waited = Duration::ZERO;
        for _ in 0..30 {
            pass(&manager).await?;
            if manager.get(key).await?.state == SandboxState::Destroyed {
                break;
            }
            bench.advance(10);
            waited = bench.now().duration_since(since).try_into()?;
        }
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed, "{case}");
        assert_eq!(view.end, None, "{case}");
        assert!(bench.world.state().objects.is_empty(), "{case}");
        let limit = Duration::from_secs(120);
        assert!(
            waited >= limit && waited <= limit + Duration::from_secs(20),
            "{case}: {waited:?}"
        );
    }
    Ok(())
}

/// The halt and the question both fail: the code may still run, and it does not go on for the sake of its end.
#[tokio::test]
async fn code_that_may_still_run_is_destroyed_without_its_end() -> TestResult {
    for (results, failed) in WITHOUT_AGENT {
        let case = format!("{results} {failed}");
        let bench = Bench::new().await?;
        let (manager, key) = to_end_without_agent(&bench, results, failed).await?;
        {
            let mut state = bench.world.state();
            state.halt_fails = 1;
            state.observe_fails = 2;
        }
        first_end(&bench, &manager, key).await?;
        let view = manager.get(key).await?;
        assert_eq!(view.state, SandboxState::Destroyed, "{case}");
        assert_eq!(view.end, None, "{case}");
        let state = bench.world.state();
        assert!(state.objects.is_empty(), "{case}");
        assert_eq!((state.halt_fails, state.observe_fails), (0, 0), "{case}");
    }
    Ok(())
}

#[tokio::test]
async fn a_backend_that_refuses_fails_the_start_and_a_busy_one_is_asked_again() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().create_errors.push_back(unavailable());
    bench.start(&manager, bench.task()).await?;
    assert_eq!(bench.world.state().specs.len(), 2);

    bench
        .world
        .state()
        .create_errors
        .push_back(SandboxError::Invalid {
            reason: "secret detail".to_owned(),
        });
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    let view = bench.until(&manager, key, SandboxState::Failed).await?;
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_FAILED"));
    let text = view.problem.map(|p| p.message).unwrap_or_default();
    assert!(!text.contains("secret detail"), "{text}");
    bench.advance(61);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(class(&view), Some("KRISHIV_SANDBOX_FAILED"));
    Ok(())
}

#[tokio::test]
async fn a_lost_first_answer_is_asked_again_with_the_control_credential() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().lose_first = true;
    bench.start(&manager, bench.task()).await?;
    assert_eq!(
        bench.world.said(),
        [
            "bootstrap",
            "bootstrap",
            "control",
            "deadline",
            "files token"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_identity_stops_the_sandbox_at_its_start_and_later() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().identity = Some(IdentityError::Refused);
    let request = bench.task();
    let key = request.key();
    manager.create(request).await?;
    bench.until(&manager, key, SandboxState::Stopping).await?;
    bench.advance(61);
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.stop, Some(StopReason::Admin));
    let said = bench.world.said();
    assert!(!said.iter().any(|s| s.starts_with("files")), "{said:?}");

    bench.world.state().identity = None;
    bench.world.state().renew_after = SignedDuration::from_secs(60);
    let key = bench.start(&manager, bench.task()).await?;
    bench.world.said();
    // No answer is no refusal: the token it has is good for longer.
    bench.world.state().identity = Some(IdentityError::Unavailable("no answer".to_owned()));
    bench.advance(61);
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Running);
    bench.world.state().identity = Some(IdentityError::Refused);
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.stop, Some(StopReason::Admin));
    let said = bench.world.said();
    assert!(!said.iter().any(|s| s.starts_with("files")), "{said:?}");
    Ok(())
}

#[tokio::test]
async fn the_identity_is_renewed_in_time_after_a_restart_and_for_a_new_compute() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    bench.world.said();
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(bench.world.said(), ["control"]);

    let compute = ComputeId::from_uuid(Uuid::from_u128(44));
    manager.set_compute(key, compute).await?;
    pass(&manager).await?;
    assert_eq!(bench.world.said(), ["control", "files token", "deadline"]);
    assert_eq!(bench.row(key).await?.compute, Some(compute));

    // A new process does not know when the files were written.
    let next = bench.manager();
    bench.advance(10);
    pass(&next).await?;
    assert_eq!(bench.world.said(), ["control", "files token", "deadline"]);
    Ok(())
}

#[tokio::test]
async fn a_lapsed_lease_ends_it_and_only_a_keep_renews_it() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let started = bench.now();
    let key = bench.start(&manager, bench.task()).await?;
    bench.advance(100);
    pass(&manager).await?;
    manager.keep(key).await?;
    bench.advance(119);
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Running);
    // Looked at a moment ago, and that is no keep.
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.stop, Some(StopReason::Lease));
    // Counted until the lease ended.
    let ended = started + SignedDuration::from_secs(220);
    assert_eq!(
        bench.intervals().await?,
        [(started.as_microsecond(), Some(ended.as_microsecond()))]
    );
    Ok(())
}

/// A caller that stood still for longer than its hold makes nothing new; what it made before is still answered.
#[tokio::test]
async fn a_sandbox_asked_for_after_the_callers_hold_is_not_made() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let past = Timestamp::now() - SignedDuration::from_secs(1);
    let late = CreateSandbox {
        not_after: Some(past),
        ..bench.task()
    };
    let too_late = refused(manager.create(late.clone()).await)?;
    assert_eq!(too_late.code(), ErrorCode::Unavailable);
    let none = refused(manager.get(late.key()).await)?;
    assert_eq!(none.code(), ErrorCode::NotFound);

    let in_time = CreateSandbox {
        not_after: Some(Timestamp::now() + SignedDuration::from_secs(60)),
        ..late.clone()
    };
    manager.create(in_time).await?;
    assert_eq!(manager.create(late.clone()).await?.id, late.key().id);
    Ok(())
}

#[tokio::test]
async fn after_a_restart_the_callers_have_one_lease_to_come_back() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let kept = bench.start(&manager, bench.task()).await?;
    let left = bench.task();
    let left_key = left.key();
    manager.create(left).await?;
    bench
        .until(&manager, left_key, SandboxState::Running)
        .await?;
    let short = CreateSandbox {
        deadline: Some(Duration::from_secs(150)),
        ..bench.task()
    };
    let short_key = short.key();
    manager.create(short).await?;
    bench
        .until(&manager, short_key, SandboxState::Running)
        .await?;

    // The platform was down for longer than a lease, and past one deadline.
    bench.advance(200);
    let next = bench.manager();
    pass(&next).await?;
    assert_eq!(next.get(kept).await?.state, SandboxState::Running);
    assert_eq!(next.get(left_key).await?.state, SandboxState::Running);
    assert_eq!(next.get(short_key).await?.stop, Some(StopReason::Deadline));
    next.keep(kept).await?;
    bench.advance(120);
    next.keep(kept).await?;
    pass(&next).await?;
    assert_eq!(next.get(kept).await?.state, SandboxState::Running);
    assert_eq!(next.get(left_key).await?.stop, Some(StopReason::Lease));
    Ok(())
}

#[tokio::test]
async fn the_hard_limit_holds_however_often_it_is_kept() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let task = bench.start(&manager, bench.task()).await?;
    let started = bench.now();
    for _ in 0..6 {
        bench.advance(100);
        manager.keep(task).await?;
    }
    pass(&manager).await?;
    assert_eq!(manager.get(task).await?.stop, Some(StopReason::Deadline));
    let ended = started + SignedDuration::from_secs(600);
    assert_eq!(bench.intervals().await?[0].1, Some(ended.as_microsecond()));

    // A session has no deadline, and a day.
    let session = bench.start(&manager, bench.session()).await?;
    bench.world.state().status.busy = true;
    bench.advance(24 * 3600 - 1);
    manager.keep(session).await?;
    pass(&manager).await?;
    assert_eq!(manager.get(session).await?.state, SandboxState::Running);
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(manager.get(session).await?.stop, Some(StopReason::Lifetime));
    Ok(())
}

/// The agent ends the code at the hard limit by itself, and a look comes later: the agent still answers, or only the
/// backend does.
#[tokio::test]
async fn code_that_its_agent_ended_at_the_limit_has_the_limit_as_its_stop() -> TestResult {
    for answers in [true, false] {
        for (deadline, stop) in [
            (Duration::from_secs(600), StopReason::Deadline),
            (TASK_LIMIT + Duration::from_secs(60), StopReason::Lifetime),
        ] {
            let case = format!("{answers} {stop:?}");
            let bench = Bench::new().await?;
            let manager = bench.manager();
            let request = CreateSandbox {
                deadline: Some(deadline),
                ..bench.task()
            };
            let key = bench.start(&manager, request).await?;
            let ended = bench.now() + SignedDuration::from_secs(5);
            {
                let mut state = bench.world.state();
                if answers {
                    state.status.state = UserState::Ended;
                    state.status.end = Some(End::Deadline);
                    state.status.ended_at_ms = Some(ended.as_millisecond());
                } else {
                    state.agent_down = true;
                    let object = state.objects.get_mut(&key.id).ok_or("not made")?;
                    object.observed.state = ObservedState::Ended;
                    object.observed.end = Some(End::Deadline);
                    object.observed.finished_at = Some(ended);
                }
            }
            // Its limit has not passed by the manager's clock.
            bench.advance(10);
            pass(&manager).await?;
            let view = manager.get(key).await?;
            assert_eq!(view.state, SandboxState::Destroyed, "{case}");
            assert_eq!(view.end, Some(End::Deadline), "{case}");
            assert_eq!(view.stop, Some(stop), "{case}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_idle_session_ends_and_a_busy_one_does_not() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    if let Ok(settings) = &mut bench.world.state().settings {
        settings.idle_limit = Some(Duration::from_secs(60));
    }
    let key = bench.start(&manager, bench.session()).await?;
    bench.advance(50);
    bench.world.state().status.busy = true;
    pass(&manager).await?;
    bench.world.state().status.busy = false;
    bench.advance(50);
    manager.keep(key).await?;
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Running);
    // Only its agent knows that it is idle. A keep says nothing about that.
    bench.advance(30);
    bench.world.state().agent_down = true;
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Running);
    bench.world.state().agent_down = false;
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(manager.get(key).await?.stop, Some(StopReason::Idle));
    Ok(())
}

#[tokio::test]
async fn a_sandbox_its_backend_lost_is_ended_with_what_the_backend_knows() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let started = bench.now();
    let key = bench.start(&manager, bench.task()).await?;
    let ended = started + SignedDuration::from_secs(5);
    {
        let mut state = bench.world.state();
        state.agent_down = true;
        let object = state.objects.get_mut(&key.id).ok_or("not made")?;
        object.observed.state = ObservedState::Ended;
        object.observed.end = Some(End::OutOfMemory);
        object.observed.finished_at = Some(ended);
    }
    bench.advance(10);
    pass(&manager).await?;
    let view = manager.get(key).await?;
    assert_eq!(view.state, SandboxState::Destroyed);
    assert_eq!(view.stop, Some(StopReason::BackendLost));
    assert_eq!(view.end, Some(End::OutOfMemory));
    assert_eq!(view.finished_at, Some(ended));
    assert_eq!(
        bench.intervals().await?,
        [(started.as_microsecond(), Some(ended.as_microsecond()))]
    );
    Ok(())
}

#[tokio::test]
async fn a_claim_that_was_taken_over_writes_nothing() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    bench.advance(10);
    let (store, now) = (&bench.db.store, bench.now());
    let old = store::claim(store, manager.0.id, now)
        .await?
        .ok_or("not due")?;
    assert!(store::claim(store, Uuid::now_v7(), now).await?.is_none());
    bench.advance(61);
    let next = bench.manager();
    let new = store::claim(store, next.0.id, bench.now())
        .await?
        .ok_or("not lapsed")?;
    assert!(manager.0.fence(&old).await?.is_none());
    manager.stop(key, StopReason::Owner).await?;
    manager.0.look(&old).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Stopping);
    next.0.look(&new).await?;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    Ok(())
}

#[tokio::test]
async fn the_loop_does_what_is_due_until_it_is_told_to_stop() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let looping = manager.clone();
    let task = tokio::spawn(async move {
        looping
            .run(async {
                stopped.await.ok();
            })
            .await;
    });
    manager.stop(key, StopReason::Owner).await?;
    bench.until(&manager, key, SandboxState::Destroyed).await?;
    stop.send(()).map_err(|()| "the loop has ended")?;
    tokio::time::timeout(Duration::from_secs(10), task).await??;
    Ok(())
}

/// A sandbox at the backend that has no row.
fn orphan(bench: &Bench, install: InstallId, age: i64) -> SandboxId {
    let id = SandboxId::from_uuid(Uuid::now_v7());
    let mut state = bench.world.state();
    let created_at = state.now - SignedDuration::from_secs(age);
    state.objects.insert(
        id,
        Object {
            install,
            created_at,
            observed: running(),
        },
    );
    id
}

#[tokio::test]
async fn the_sweep_destroys_only_its_own_old_sandboxes_without_a_row() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let live = bench.start(&manager, bench.task()).await?;
    let (org, workspace) = workspace(&bench.db, LABELS[1]).await?;
    let other = CreateSandbox {
        org,
        workspace,
        ..bench.task()
    };
    let other_key = other.key();
    manager.create(other).await?;
    bench
        .until(&manager, other_key, SandboxState::Running)
        .await?;
    bench.advance(300);
    let young = orphan(&bench, INSTALL, 119);
    let old = orphan(&bench, INSTALL, 120);
    let foreign = orphan(&bench, InstallId(Uuid::from_u128(2)), 4000);

    assert_eq!(manager.0.sweep().await, 1);
    let left: Vec<_> = bench.world.state().objects.keys().copied().collect();
    assert!(!left.contains(&old));
    for id in [live.id, other_key.id, young, foreign] {
        assert!(left.contains(&id), "{id}");
    }
    assert_eq!(manager.0.sweep().await, 0);
    Ok(())
}

#[tokio::test]
async fn a_sweep_that_knows_too_little_destroys_nothing() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    orphan(&bench, INSTALL, 4000);
    bench.world.state().list_fails = true;
    assert_eq!(manager.0.sweep().await, 0);
    bench.world.state().list_fails = false;
    let mut admin = bench.db.connect_admin().await?;
    sqlx::query("ALTER TABLE sandboxes RENAME TO gone")
        .execute(&mut admin)
        .await?;
    assert_eq!(manager.0.sweep().await, 0);
    assert_eq!(bench.world.state().objects.len(), 1);
    sqlx::query("ALTER TABLE gone RENAME TO sandboxes")
        .execute(&mut admin)
        .await?;
    assert_eq!(manager.0.sweep().await, 1);
    Ok(())
}

#[tokio::test]
async fn the_sweep_deletes_old_rows_and_keeps_their_usage() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    bench.advance(30 * 24 * 3600 - 10);
    manager.0.sweep().await;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    bench.advance(20);
    manager.0.sweep().await;
    let error = refused(manager.get(key).await)?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    assert_eq!(bench.intervals().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn the_sweep_keeps_old_rows_while_the_install_is_held() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    bench.advance(31 * 24 * 3600);
    bench.db.hold(bench.now()).await?;
    manager.0.sweep().await;
    assert_eq!(manager.get(key).await?.state, SandboxState::Destroyed);
    bench.db.release(bench.now()).await?;
    manager.0.sweep().await;
    let error = refused(manager.get(key).await)?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    Ok(())
}

#[tokio::test]
async fn the_sweep_keeps_sandboxes_without_a_row_while_the_install_is_held() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let id = orphan(&bench, INSTALL, 4000);
    bench.db.hold(bench.now()).await?;
    assert_eq!(manager.0.sweep().await, 0);
    assert!(bench.world.state().objects.contains_key(&id));
    bench.db.release(bench.now()).await?;
    assert_eq!(manager.0.sweep().await, 1);
    assert!(!bench.world.state().objects.contains_key(&id));
    Ok(())
}

#[tokio::test]
async fn a_sandbox_that_a_restore_ended_lives_until_the_hold_ends() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    bench.world.state().printed = vec!["after the backup"];
    bench.world.said();
    bench.db.hold(bench.now()).await?;
    // What the restore rule of `sandboxes` writes.
    let mut admin = bench.db.connect_admin().await?;
    let ended = sqlx::query(
        "UPDATE sandboxes SET state = 'failed', problem_class = 'KRISHIV_RESTORED', problem = 'restored',
             claim_owner = NULL, claim_until = NULL",
    )
    .execute(&mut admin)
    .await?;
    assert_eq!(ended.rows_affected(), 1);
    bench.advance(60);
    assert_eq!(pass(&manager).await?, 1);
    assert_eq!(bench.world.state().objects.len(), 1);
    // The row can still be read, so it shows as failed.
    let row = bench.row(key).await?;
    assert_eq!(row.state, SandboxState::Failed);
    assert_eq!(row.problem.map(|p| p.class), Some(RESTORED));
    bench.db.release(bench.now()).await?;
    bench.advance(60);
    assert_eq!(pass(&manager).await?, 1);
    assert!(bench.world.state().objects.is_empty());
    // The log its run has now is of the time before the backup.
    assert!(bench.world.state().log.is_empty());
    assert!(!bench.world.said().contains(&"stop".to_owned()));
    Ok(())
}

#[tokio::test]
async fn the_metrics_say_what_runs_how_it_started_and_why_it_stopped() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    orphan(&bench, INSTALL, 4000);
    manager.0.sweep().await;
    let text = bench.metrics.render();
    let backend = bench.row(key).await?.backend.ok_or("no backend")?;
    let active = format!(
        "krishiv_platform_sandbox_active_sandboxes{{profile=\"task\",backend=\"{backend}\"}}"
    );
    for line in [
        format!("{active} 1\n"),
        "krishiv_platform_sandbox_start_duration_seconds_count{profile=\"task\",path=\"cold\"} 1\n"
            .to_owned(),
        "krishiv_platform_sandbox_orphans_total 1\n".to_owned(),
    ] {
        assert!(text.contains(&line), "{line} is not in {text}");
    }
    assert!(!text.contains("sandbox_stops_total{"), "{text}");

    manager.stop(key, StopReason::Owner).await?;
    pass(&manager).await?;
    manager.0.sweep().await;
    let text = bench.metrics.render();
    for line in [
        format!("{active} 0\n"),
        "krishiv_platform_sandbox_stops_total{reason=\"owner\"} 1\n".to_owned(),
    ] {
        assert!(text.contains(&line), "{line} is not in {text}");
    }
    Ok(())
}

#[tokio::test]
async fn an_ingest_gets_its_hosts_and_nothing_of_the_cell() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager_with(endpoints());
    bench.world.state().identity_names = vec!["trust.pem"];
    let request = bench.ingest(&[("api.example.com", 443)]);
    let key = bench.start(&manager, request.clone()).await?;
    let spec = bench.world.state().specs.remove(0);
    assert_eq!(
        spec.egress,
        Egress::Allowlist(BTreeSet::from([AllowedHost {
            name: "api.example.com".to_owned(),
            port: Some(443),
        }]))
    );
    assert_eq!(spec.in_cell_endpoints, []);
    let row = bench.row(key).await?;
    assert!(row.is_ingest());
    assert_eq!(row.compute, None);
    assert_eq!(
        row.requested_by["hosts"],
        serde_json::json!([{"name": "api.example.com", "port": 443}])
    );

    // It cannot be given a compute later either.
    let compute = ComputeId::from_uuid(Uuid::from_u128(44));
    assert!(manager.set_compute(key, compute).await.is_err());
    assert_eq!(bench.row(key).await?.compute, None);

    // A setting that has become narrower refuses the next one, and not this one asked for again.
    if let Ok(settings) = &mut bench.world.state().settings {
        settings.network =
            WorkspaceNetwork::Allowlist(BTreeSet::from([AllowedHost::web("example.com")]));
    }
    assert_eq!(manager.create(request).await?.id, key.id);
    let next = bench.ingest(&[("api.example.com", 443)]);
    assert_eq!(
        refused(manager.create(next).await)?,
        invalid(
            "requested_by.hosts",
            "the workspace's network does not allow api.example.com:443".to_owned(),
        )
    );
    Ok(())
}

#[tokio::test]
async fn an_ingest_names_only_so_many_hosts() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().identity_names = vec!["trust.pem"];
    let ports = (1u16..).take(MAX_SOURCE_HOSTS + 1);
    let hosts: Vec<_> = ports.map(|port| ("api.example.com", port)).collect();
    let request = bench.ingest(&hosts);
    let key = request.key();
    assert_eq!(
        refused(manager.create(request).await)?,
        invalid(
            "requested_by.hosts",
            format!("more than {MAX_SOURCE_HOSTS} hosts"),
        )
    );
    assert!(store::get(&bench.db.store, &key).await?.is_none());
    let most = hosts.get(1..).ok_or("no hosts")?;
    bench.start(&manager, bench.ingest(most)).await?;
    Ok(())
}

#[tokio::test]
async fn no_token_of_the_platform_gets_into_an_ingest() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.world.state().identity_names = vec!["trust.pem", "endpoints.json"];
    bench.world.state().renew_after = SignedDuration::from_secs(60);
    let key = bench.start(&manager, bench.ingest(&[])).await?;
    let good = "files endpoints.json trust.pem".to_owned();
    assert!(bench.world.said().contains(&good));

    // The last one is a name that no list has yet.
    for token in ["token", "internal-token", "later-token"] {
        // At a renewal: it goes on with the files it has.
        bench.world.state().identity_names = vec!["trust.pem", "endpoints.json", token];
        manager.keep(key).await?;
        bench.advance(61);
        pass(&manager).await?;
        assert_eq!(manager.get(key).await?.state, SandboxState::Running);
        let said = bench.world.said();
        assert!(!said.iter().any(|s| s.starts_with("files")), "{said:?}");
        // The renewal is still due: the next look, ten seconds later, makes it once the token is gone.
        bench.world.state().identity_names = vec!["trust.pem", "endpoints.json"];
        bench.advance(10);
        pass(&manager).await?;
        let said = bench.world.said();
        assert!(said.contains(&good), "{said:?}");

        // At a start: it does not run before the token is gone.
        bench.world.state().identity_names = vec!["trust.pem", "endpoints.json", token];
        let request = bench.ingest(&[]);
        let next = request.key();
        manager.create(request).await?;
        let mut said = Vec::new();
        for _ in 0..1000 {
            said.extend(bench.world.said());
            if said.len() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(said.len() > 1, "it was tried twice: {said:?}");
        assert!(!said.iter().any(|s| s.starts_with("files")), "{said:?}");
        assert_eq!(manager.get(next).await?.state, SandboxState::Starting);
        bench.world.state().identity_names = vec!["trust.pem", "endpoints.json"];
        bench.until(&manager, next, SandboxState::Running).await?;
        assert!(bench.world.said().contains(&good));
        manager.stop(next, StopReason::Owner).await?;
        pass(&manager).await?;
        bench.world.said();
    }
    Ok(())
}

#[tokio::test]
async fn a_route_reaches_the_endpoints_it_names_and_the_listed_packages() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager_with(endpoints());
    let pypi = BTreeSet::from([AllowedHost::web("pypi.org")]);
    let (connect, sql) = (ComputeRoute::SparkConnect, ComputeRoute::FlightSql);
    bench.start(&manager, bench.route([connect])).await?;
    if let Ok(settings) = &mut bench.world.state().settings {
        settings.package_hosts = pypi.clone();
    }
    let both = bench.route([connect, sql]);
    let key = both.key();
    manager.create(both.clone()).await?;
    bench.until(&manager, key, SandboxState::Running).await?;
    // An install without the endpoints still knows the sandbox it made with them.
    let without = bench.manager_with(Vec::new());
    let known = without.create(both).await?;
    assert_eq!(known.state, SandboxState::Running);
    let state = bench.world.state();
    let got: Vec<_> = state
        .specs
        .iter()
        .map(|spec| (spec.egress.clone(), spec.in_cell_endpoints.clone()))
        .collect();
    let all = endpoints();
    assert_eq!(
        got,
        [
            (Egress::Allowlist(BTreeSet::new()), all[1..2].to_vec()),
            (Egress::Allowlist(pypi), all[1..].to_vec()),
        ]
    );
    Ok(())
}
