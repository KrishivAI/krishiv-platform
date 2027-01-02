// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox tasks on a real Postgres with a sandbox manager in memory (
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the id before the call, how each end of a sandbox is recorded, take-overs,
//! cancels, the timeout and the stop the Reaper asks for.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::{
    CreateSandbox, RequestedBy, SandboxFuture, SandboxKey, SandboxOwner, SandboxProblem,
    SandboxService, SandboxState, SandboxView, StopReason,
};
use krishiv_platform_jobs::dbt::{
    ARGUMENT_REFUSED, MAX_TIMEOUT, MODEL_FAILED, PACKAGES_FAILED, PROJECT_INVALID, RESULTS_NAME,
};
use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::loops::TaskRunner as _;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::reaper::Work;
use krishiv_platform_jobs::sandbox_task::{
    Launch, LaunchRequest, SANDBOX_LOST, SANDBOX_REFUSED, SandboxRunner, SandboxTask, TASK_FAILED,
    TaskLaunch, TaskWork,
};
use krishiv_platform_jobs::sql_task::{Left, Timing};
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};
use krishiv_platform_sandbox_backend::{Image, Profile, SandboxSize};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::{End, FileName};
use serde_json::{Value, json};
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts};
use run::{ATTEMPTS, COPY, RUN, claim_one, executor, run};

const REFERENCE: &str =
    "SELECT coalesce(executor_ref, '') FROM task_attempts WHERE attempt = 1 ORDER BY task_key";

/// How a sandbox goes on from `running`.
#[derive(Clone, Copy)]
enum Fate {
    /// Destroyed with this end.
    Ends(End),
    /// Ended with this end, and destroyed so many looks later.
    Ending(End, u32),
    /// Runs until it is stopped.
    Runs,
    /// Waits for a place until it is stopped.
    Waits,
    /// Ends with this end so long after it was made, which nobody sees before it is stopped.
    Unseen(End, Duration),
    /// Ends with this end as soon as it is made, which a look finds only so long after that.
    SeenLate(End, Duration),
    /// Destroyed, never started.
    NeverStarts,
    /// May not run.
    Refused,
    /// No longer there.
    Vanishes,
    /// Stopped at its deadline.
    Deadline,
}

struct Manager {
    fate: Fate,
    sandboxes: HashMap<SandboxId, SandboxView>,
    created: Vec<CreateSandbox>,
    /// When the last sandbox was made.
    made: Option<Timestamp>,
    stops: Vec<(SandboxId, StopReason)>,
    keeps: u32,
    /// Looks at a sandbox before its fate shows.
    looks: u32,
    /// The sandbox is still starting, as far as the manager has seen.
    starting: bool,
    /// The next creates that find the manager unavailable.
    busy: u32,
    /// Stops fail and leave the sandbox running.
    stuck: bool,
    /// A look has found the sandbox ended for good.
    gone: bool,
    /// What was written into the log, and whether the sandbox was gone by then.
    logged: Vec<(String, bool)>,
    /// What dbt left as its results.
    results: Option<Vec<u8>>,
}

struct Fake(Mutex<Manager>);

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Fake")
    }
}

fn view(id: SandboxId, state: SandboxState) -> SandboxView {
    SandboxView {
        id,
        state,
        endpoint: None,
        end: None,
        stop: None,
        problem: None,
        finished_at: None,
        results: Vec::new(),
    }
}

fn missing() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such sandbox")
}

impl Fake {
    fn new(fate: Fate) -> Self {
        Self(Mutex::new(Manager {
            fate,
            sandboxes: HashMap::new(),
            created: Vec::new(),
            made: None,
            stops: Vec::new(),
            keeps: 0,
            looks: 3,
            starting: false,
            busy: 0,
            stuck: false,
            gone: false,
            logged: Vec::new(),
            results: None,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Manager> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stops(&self) -> Vec<StopReason> {
        self.lock().stops.iter().map(|s| s.1).collect()
    }
}

impl SandboxService for Fake {
    fn create(&self, create: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move {
            let mut manager = self.lock();
            if manager.busy > 0 {
                manager.busy -= 1;
                return Err(ApiError::new(ErrorCode::Unavailable, "busy"));
            }
            let id = create.id;
            manager.created.push(create);
            manager.made = Some(Timestamp::now());
            let state = match manager.fate {
                Fate::Waits => SandboxState::Requested,
                _ if manager.starting => SandboxState::Starting,
                _ => SandboxState::Running,
            };
            let view = view(id, state);
            manager.sandboxes.insert(id, view.clone());
            Ok(view)
        })
    }

    fn keep(&self, _: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(async {
            self.lock().keeps += 1;
            Ok(())
        })
    }

    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move {
            let mut manager = self.lock();
            let manager = &mut *manager;
            let (fate, looks, made) = (manager.fate, manager.looks, manager.made);
            manager.looks = looks.saturating_sub(1);
            if looks == 0 && matches!(fate, Fate::Vanishes) {
                manager.sandboxes.remove(&key.id);
            }
            let sandbox = manager.sandboxes.get_mut(&key.id).ok_or_else(missing)?;
            if looks == 0 && !sandbox.state.is_final() {
                match fate {
                    Fate::Ends(end) => {
                        sandbox.state = SandboxState::Destroyed;
                        sandbox.end = Some(end);
                    }
                    Fate::Ending(end, more) => {
                        sandbox.end = Some(end);
                        sandbox.state = if more == 0 {
                            SandboxState::Destroyed
                        } else {
                            SandboxState::Stopping
                        };
                        manager.fate = Fate::Ending(end, more.saturating_sub(1));
                    }
                    Fate::SeenLate(end, after) => {
                        if sandbox.end.is_some() {
                            sandbox.state = SandboxState::Destroyed;
                        } else if made.is_some_and(|made| {
                            Timestamp::now().duration_since(made).unsigned_abs() >= after
                        }) {
                            sandbox.state = SandboxState::Stopping;
                            sandbox.end = Some(end);
                            sandbox.finished_at = made;
                        }
                    }
                    Fate::NeverStarts => {
                        sandbox.state = SandboxState::Destroyed;
                        sandbox.problem = Some(SandboxProblem {
                            class: "KRISHIV_SANDBOX_START",
                            message: "no host".to_owned(),
                        });
                    }
                    Fate::Refused => sandbox.state = SandboxState::Refused,
                    Fate::Deadline => {
                        sandbox.state = SandboxState::Destroyed;
                        sandbox.stop = Some(StopReason::Deadline);
                    }
                    Fate::Runs | Fate::Waits | Fate::Unseen(..) | Fate::Vanishes => {}
                }
            }
            let sandbox = sandbox.clone();
            if sandbox.state.is_final() {
                manager.gone = true;
            }
            Ok(sandbox)
        })
    }

    fn set_compute(&self, _: SandboxKey, _: ComputeId) -> SandboxFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&self, key: SandboxKey, reason: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let mut manager = self.lock();
            manager.stops.push((key.id, reason));
            if manager.stuck {
                return Err(ApiError::new(ErrorCode::Unavailable, "no answer"));
            }
            let (fate, made) = (manager.fate, manager.made);
            let sandbox = manager.sandboxes.get_mut(&key.id).ok_or_else(missing)?;
            if let (Fate::Unseen(end, after), Some(made)) = (fate, made) {
                sandbox.end = Some(end);
                sandbox.finished_at = made.checked_add(after).ok();
            }
            // One that is ending already goes on as it does.
            if sandbox.state != SandboxState::Stopping {
                sandbox.state = SandboxState::Destroyed;
                sandbox.stop.get_or_insert(reason);
            }
            Ok(())
        })
    }
}

impl LogStore for Fake {
    fn chunks<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn read<'a>(&'a self, _: &'a LogKey, _: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn write<'a>(&'a self, _: &'a LogKey, _: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            let line: Value =
                serde_json::from_slice(&body).map_err(|e| LogStoreError(e.to_string()))?;
            let message = line["message"].as_str().unwrap_or_default().to_owned();
            let mut manager = self.lock();
            let gone = manager.gone;
            manager.logged.push((message, gone));
            Ok(Wrote::Written)
        })
    }

    fn write_output<'a>(&'a self, _: &'a LogKey, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Ok(Wrote::Exists) })
    }

    fn read_output<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }

    /// Files are kept only once the sandbox is gone.
    fn read_result<'a>(
        &'a self,
        _: &'a LogKey,
        name: &'a FileName,
        _: u64,
    ) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let manager = self.lock();
            let kept = manager.gone && name.as_str() == RESULTS_NAME;
            Ok(manager.results.clone().filter(|_| kept))
        })
    }
}

impl TaskLaunch for Fake {
    fn launch<'a>(&'a self, request: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(async move {
            Ok(Launch {
                size: SandboxSize {
                    cpu_millis: 1000,
                    memory_bytes: 1 << 30,
                    disk_bytes: 1 << 30,
                },
                image: match &request.work {
                    TaskWork::Python { .. } | TaskWork::Dbt(_) => None,
                    TaskWork::Container { .. } => Some(Image::Pinned {
                        reference: "launch.example/other".to_owned(),
                        digest: format!("sha256:{}", "b".repeat(64)),
                    }),
                },
                command: match &request.work {
                    TaskWork::Python { file } => Some(vec!["python".to_owned(), file.clone()]),
                    TaskWork::Container { .. } => Some(vec!["launch-command".to_owned()]),
                    TaskWork::Dbt(dbt) => {
                        Some(dbt.arguments(&request.parameters).map_err(|m| {
                            ApiError::new(ErrorCode::InvalidRequest, m)
                                .with_class(ARGUMENT_REFUSED, None)
                        })?)
                    }
                },
                env: std::collections::BTreeMap::new(),
                mounts: Vec::new(),
                secret_files: std::collections::BTreeMap::new(),
                files: std::collections::BTreeMap::new(),
                results: Vec::new(),
            })
        })
    }
}

fn new_id() -> SandboxId {
    SandboxId::from_uuid(Uuid::now_v7())
}

fn python(key: &str) -> Value {
    json!({ "key": key, "kind": "python", "file": "jobs/a.py" })
}

fn timing() -> Timing {
    Timing {
        renew_every: Duration::from_millis(50),
        close: Duration::from_millis(200),
        retry: Duration::from_millis(10),
        ..Timing::default()
    }
}

async fn drive(db: &TestDb, fake: &Fake, claim: &Claim) -> Left {
    SandboxTask {
        executor: executor(db),
        sandboxes: fake,
        launch: fake,
        timing: timing(),
        keep_every: Duration::from_millis(1),
        logs: None,
    }
    .run(claim)
    .await
}

/// One run of one Python task, driven to its end.
async fn ended(fate: Fate) -> Result<(TestDb, Workspace, Fake), Box<dyn Error>> {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(fate);
    let claim = claim_one(&db).await?;
    assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
    Ok((db, w, fake))
}

/// The first attempt's state and error class.
async fn first(db: &TestDb, w: Workspace) -> Result<String, Box<dyn Error>> {
    Ok(texts(db, w, ATTEMPTS)
        .await?
        .into_iter()
        .next()
        .unwrap_or_default())
}

#[tokio::test]
async fn exit_zero_succeeds_and_the_id_is_stored_before_the_sandbox() -> TestResult {
    let (db, w, fake) = ended(Fate::Ends(End::Exited(0))).await?;
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    let stored = texts(&db, w, REFERENCE).await?;
    let manager = fake.lock();
    let [created] = manager.created.as_slice() else {
        return Err("not one sandbox".into());
    };
    assert_eq!(stored, [created.id.to_string()]);
    assert_eq!(created.profile, Profile::Task);
    assert_eq!(
        created.compute,
        Some(ComputeId::from_uuid(Uuid::from_u128(0xC0)))
    );
    assert!(matches!(created.owner, SandboxOwner::Person(_)));
    assert!(matches!(
        &created.requested_by,
        RequestedBy::Run { task, attempt: 1, .. } if task == "a"
    ));
    assert!(created.deadline.is_some());
    assert!(manager.keeps > 0);
    assert!(manager.stops.is_empty(), "it is gone by itself");
    Ok(())
}

/// The manager keeps the output before it destroys the sandbox, so the closing line comes after that.
#[tokio::test]
async fn the_log_ends_once_the_sandbox_is_gone_or_the_wait_for_it_is_over() -> TestResult {
    for (end, looks, gone, message, state) in [
        (0, 2, true, "the task succeeded", "a 1 succeeded"),
        (0, u32::MAX, false, "the task succeeded", "a 1 succeeded"),
        (3, 2, true, "the task exited with 3", "a 1 failed"),
    ] {
        let (db, w) = run(json!([python("a")])).await?;
        let fake = Arc::new(Fake::new(Fate::Ending(End::Exited(end), looks)));
        let claim = claim_one(&db).await?;
        let task = SandboxTask {
            executor: executor(&db),
            sandboxes: &*fake,
            launch: &*fake,
            timing: timing(),
            keep_every: Duration::from_millis(1),
            logs: Some(&*fake),
        };
        assert_eq!(task.run(&claim).await, Left::Ended);
        let attempts = texts(&db, w, ATTEMPTS).await?;
        assert!(attempts[0].starts_with(state), "{attempts:?}");
        let manager = fake.lock();
        assert_eq!(manager.logged, [(message.to_owned(), gone)]);
    }
    Ok(())
}

async fn dbt_ended(
    exit: i32,
    results: Option<Value>,
    vars: Value,
) -> Result<(String, Fake), Box<dyn Error>> {
    let (db, w) = run(json!([{
        "key": "a",
        "kind": "dbt",
        "dbt": {"project": "/Volumes/c/s/v/shop", "target_schema": "shop", "vars": vars},
    }]))
    .await?;
    let fake = Fake::new(Fate::Ending(End::Exited(exit), 2));
    fake.lock().results = results.map(|r| r.to_string().into_bytes());
    let claim = claim_one(&db).await?;
    let task = SandboxTask {
        executor: executor(&db),
        sandboxes: &fake,
        launch: &fake,
        timing: timing(),
        keep_every: Duration::from_millis(1),
        logs: Some(&fake),
    };
    assert_eq!(task.run(&claim).await, Left::Ended);
    let state = first(&db, w).await?;
    Ok((state, fake))
}

#[tokio::test]
async fn a_dbt_task_fails_with_the_model_that_failed() -> TestResult {
    let failed = json!({"results": [
        {"unique_id": "model.shop.ok", "status": "success"},
        {"unique_id": "model.shop.daily", "status": "error", "message": "[X] no"},
    ]});
    for (exit, results, class, says) in [
        (
            1,
            Some(failed),
            MODEL_FAILED,
            "model daily failed (1 of 2 failed): [X] no",
        ),
        (1, None, "KRISHIV_JOB_TASK_FAILED", "the task exited with 1"),
        (65, None, PROJECT_INVALID, "could not read the project"),
        (66, None, PACKAGES_FAILED, "packages could not be installed"),
    ] {
        let (state, fake) = dbt_ended(exit, results, json!({})).await?;
        assert!(
            state.starts_with("a 1 failed") && state.contains(class),
            "{state}"
        );
        let manager = fake.lock();
        let [(line, true)] = manager.logged.as_slice() else {
            return Err("not one line after the sandbox".into());
        };
        assert!(line.contains(says), "{line}");
    }
    Ok(())
}

#[tokio::test]
async fn a_dbt_tasks_sandbox_reaches_the_compute_by_its_router_and_has_a_short_life() -> TestResult
{
    let (state, fake) = dbt_ended(0, None, json!({})).await?;
    assert_eq!(state, "a 1 succeeded");
    let manager = fake.lock();
    let created = manager.created.first().ok_or("no sandbox")?;
    let RequestedBy::Route {
        attempt,
        routes,
        packages,
    } = &created.requested_by
    else {
        return Err("not a routed sandbox".into());
    };
    assert_eq!((attempt.task.as_str(), attempt.attempt), ("a", 1));
    assert_eq!((routes.len(), packages), (2, &true));
    assert!(created.deadline.is_some_and(|d| d <= MAX_TIMEOUT));
    Ok(())
}

#[tokio::test]
async fn a_dbt_variable_without_its_parameter_starts_no_sandbox() -> TestResult {
    let (state, fake) = dbt_ended(0, None, json!({"day": "{{ run.date }}"})).await?;
    assert!(state.contains(ARGUMENT_REFUSED), "{state}");
    assert!(fake.lock().created.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_container_task_runs_its_definitions_image_and_command() -> TestResult {
    let digest = format!("sha256:{}", "a1".repeat(32));
    let (db, w) = run(json!([{
        "key": "a",
        "kind": "container",
        "image": format!("registry.example/tool:1.0@{digest}"),
        "command": ["/bin/tool", "--once"],
    }]))
    .await?;
    let fake = Fake::new(Fate::Ends(End::Exited(0)));
    let claim = claim_one(&db).await?;
    assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    let manager = fake.lock();
    let [created] = manager.created.as_slice() else {
        return Err("not one sandbox".into());
    };
    assert_eq!(
        created.image,
        Some(Image::Pinned {
            reference: "registry.example/tool:1.0".to_owned(),
            digest,
        })
    );
    assert_eq!(
        created.command,
        Some(vec!["/bin/tool".to_owned(), "--once".to_owned()])
    );
    Ok(())
}

#[tokio::test]
async fn each_end_of_a_sandbox_is_recorded() -> TestResult {
    for (fate, expected) in [
        (
            Fate::Ends(End::Exited(3)),
            format!("a 1 failed {TASK_FAILED}"),
        ),
        (
            Fate::Ends(End::OutOfMemory),
            format!("a 1 failed {TASK_FAILED}"),
        ),
        (
            Fate::Ends(End::Unknown),
            format!("a 1 failed {TASK_FAILED}"),
        ),
        (Fate::Refused, format!("a 1 failed {SANDBOX_REFUSED}")),
        (Fate::Vanishes, format!("a 1 failed {SANDBOX_LOST}")),
        (Fate::NeverStarts, format!("a 1 lost {SANDBOX_LOST}")),
        (
            Fate::Deadline,
            "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT".to_owned(),
        ),
    ] {
        let (db, w, _) = ended(fate).await?;
        assert_eq!(first(&db, w).await?, expected);
    }
    Ok(())
}

/// The manager's first look comes later than a short timeout: the end it finds when it stops the sandbox counts when
/// the code had ended by then, and an exit that only answers the stop does not.
#[tokio::test]
async fn an_end_before_the_timeout_counts_though_it_is_seen_after() -> TestResult {
    let timed_out = "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT".to_owned();
    for (end, after, expected) in [
        (End::Exited(0), 0, "a 1 succeeded".to_owned()),
        (End::Exited(3), 0, format!("a 1 failed {TASK_FAILED}")),
        (End::Exited(0), 1100, timed_out.clone()),
        (End::Deadline, 0, timed_out.clone()),
        (End::Unknown, 0, timed_out),
    ] {
        let mut task = python("a");
        task["timeout_seconds"] = json!(1);
        let (db, w) = run(json!([task])).await?;
        let fake = Fake::new(Fate::Unseen(end, Duration::from_millis(after)));
        let claim = claim_one(&db).await?;
        assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
        assert_eq!(fake.stops(), [StopReason::Deadline]);
        assert_eq!(first(&db, w).await?, expected, "{end:?} after {after} ms");
    }
    Ok(())
}

/// Nothing has run in it, so there is no end to wait for.
#[tokio::test]
async fn a_sandbox_that_is_not_made_yet_at_the_timeout_is_stopped_at_once() -> TestResult {
    let mut a = python("a");
    a["timeout_seconds"] = json!(1);
    let (db, w) = run(json!([a])).await?;
    let fake = Fake::new(Fate::Waits);
    let claim = claim_one(&db).await?;
    let task = SandboxTask {
        executor: executor(&db),
        sandboxes: &fake,
        launch: &fake,
        timing: Timing {
            close: Duration::from_secs(60),
            ..timing()
        },
        keep_every: Duration::from_millis(1),
        logs: None,
    };
    let left = tokio::time::timeout(Duration::from_secs(30), task.run(&claim)).await?;
    assert_eq!(left, Left::Ended);
    assert_eq!(fake.stops(), [StopReason::Deadline]);
    assert_eq!(
        first(&db, w).await?,
        "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT"
    );
    Ok(())
}

/// The manager's look after the timeout finds an end before it: the sandbox is not stopped for its deadline, so what it
/// left is kept and names the model. So it is for one whose start the manager has not seen to its end.
#[tokio::test]
async fn an_end_before_the_timeout_keeps_its_results_though_it_is_seen_after() -> TestResult {
    for (starting, exit, expected) in [
        (false, 0, "a 1 succeeded".to_owned()),
        (false, 1, format!("a 1 failed {MODEL_FAILED}")),
        (true, 0, "a 1 succeeded".to_owned()),
        (true, 1, format!("a 1 failed {MODEL_FAILED}")),
    ] {
        let (db, w) = run(json!([{
            "key": "a",
            "kind": "dbt",
            "timeout_seconds": 1,
            "dbt": {"project": "/Volumes/c/s/v/shop", "target_schema": "shop"},
        }]))
        .await?;
        let fake = Fake::new(Fate::SeenLate(
            End::Exited(exit),
            Duration::from_millis(1500),
        ));
        let results = json!({"results": [
            {"unique_id": "model.shop.daily", "status": "error", "message": "[X] no"},
        ]});
        fake.lock().results = Some(results.to_string().into_bytes());
        fake.lock().starting = starting;
        let claim = claim_one(&db).await?;
        let task = SandboxTask {
            executor: executor(&db),
            sandboxes: &fake,
            launch: &fake,
            timing: Timing {
                close: Duration::from_secs(20),
                ..timing()
            },
            keep_every: Duration::from_millis(1),
            logs: Some(&fake),
        };
        assert_eq!(task.run(&claim).await, Left::Ended);
        assert!(!fake.stops().contains(&StopReason::Deadline));
        assert_eq!(first(&db, w).await?, expected);
    }
    Ok(())
}

/// A copy that takes the attempt over after its timeout compares the end with the timeout, not with the take-over.
#[tokio::test]
async fn an_end_found_after_a_late_take_over_is_compared_with_the_timeout() -> TestResult {
    for (ago, expected) in [
        (45, "a 1 succeeded"),
        (15, "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT"),
    ] {
        let mut task = python("a");
        task["timeout_seconds"] = json!(30);
        let (db, w) = run(json!([task])).await?;
        let fake = Fake::new(Fate::Runs);
        let claim = claim_one(&db).await?;
        let id = new_id();
        // The timeout passed 30 s ago.
        let taken = format!(
            "UPDATE task_attempts SET executor_ref = '{id}', started_at = now() - interval '60 s'"
        );
        exec(&db, w, &taken).await?;
        let mut over = view(id, SandboxState::Destroyed);
        over.end = Some(End::Exited(0));
        over.finished_at = Some(Timestamp::now().checked_sub(Duration::from_secs(ago))?);
        fake.lock().sandboxes.insert(id, over);
        assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
        assert_eq!(first(&db, w).await?, expected, "ended {ago} s ago");
    }
    Ok(())
}

#[tokio::test]
async fn an_unavailable_manager_is_asked_again() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Ends(End::Exited(0)));
    fake.lock().busy = 2;
    let claim = claim_one(&db).await?;
    assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
    assert_eq!(fake.lock().created.len(), 1);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    Ok(())
}

#[tokio::test]
async fn a_stored_sandbox_is_followed_and_a_missing_one_is_asked_for_under_the_same_id()
-> TestResult {
    for exists in [true, false] {
        let (db, w) = run(json!([python("a")])).await?;
        let fake = Fake::new(Fate::Ends(End::Exited(0)));
        let claim = claim_one(&db).await?;
        let id = new_id();
        exec(
            &db,
            w,
            &format!("UPDATE task_attempts SET executor_ref = '{id}'"),
        )
        .await?;
        if exists {
            fake.lock()
                .sandboxes
                .insert(id, view(id, SandboxState::Running));
        }
        assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
        let created: Vec<SandboxId> = fake.lock().created.iter().map(|c| c.id).collect();
        assert_eq!(created, if exists { vec![] } else { vec![id] });
        assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    }
    Ok(())
}

/// The timeout passed while nobody held the attempt.
#[tokio::test]
async fn a_task_that_ended_before_it_was_taken_over_keeps_its_outcome_after_the_timeout()
-> TestResult {
    let timed_out = "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT";
    let ends = Fate::Ends(End::Exited(0));
    // The timeout passed a minute ago.
    for (fate, looks, seconds_ago, expected) in [
        (ends, 0, Some(90), "a 1 succeeded".to_owned()),
        (
            Fate::Ends(End::Exited(3)),
            0,
            Some(90),
            format!("a 1 failed {TASK_FAILED}"),
        ),
        (ends, 0, Some(30), timed_out.to_owned()),
        (ends, 0, None, timed_out.to_owned()),
        (Fate::Runs, 3, None, timed_out.to_owned()),
        // It is not repeated for free once its time is over.
        (Fate::NeverStarts, 0, None, timed_out.to_owned()),
    ] {
        let mut a = python("a");
        a["timeout_seconds"] = json!(60);
        let (db, w) = run(json!([a])).await?;
        let fake = Fake::new(fate);
        let claim = claim_one(&db).await?;
        let id = new_id();
        exec(
            &db,
            w,
            &format!(
                "UPDATE task_attempts SET executor_ref = '{id}', started_at = now() - interval '2 minutes'"
            ),
        )
        .await?;
        {
            let mut manager = fake.lock();
            manager.looks = looks;
            let mut left = view(id, SandboxState::Running);
            left.finished_at =
                seconds_ago.map(|s| jiff::Timestamp::now() - jiff::SignedDuration::from_secs(s));
            manager.sandboxes.insert(id, left);
        }
        assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
        assert_eq!(first(&db, w).await?, expected);
    }
    Ok(())
}

/// The read of the attempt waits for a lock, so how long the attempt runs is known to some seconds only, and the task
/// ended, or its timeout passed, within them: the database is asked once more.
#[tokio::test]
async fn a_slow_answer_of_the_database_does_not_decide_whether_a_task_was_late() -> TestResult {
    // A second and a half before the timeout the code ended, or the sandbox that never ran is looked at.
    for (fate, started, ended, expected) in [
        (
            Fate::Ends(End::Exited(0)),
            70_000,
            Some(11_500),
            "a 1 succeeded",
        ),
        (
            Fate::NeverStarts,
            58_500,
            None,
            "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT",
        ),
    ] {
        let mut a = python("a");
        a["timeout_seconds"] = json!(60);
        let (db, w) = run(json!([a])).await?;
        let fake = Fake::new(fate);
        let claim = claim_one(&db).await?;
        let id = new_id();
        exec(
            &db,
            w,
            &format!(
                "UPDATE task_attempts SET executor_ref = '{id}', started_at = now() - interval '{started} milliseconds'"
            ),
        )
        .await?;
        {
            let mut manager = fake.lock();
            manager.looks = 0;
            let mut left = view(id, SandboxState::Running);
            left.finished_at =
                ended.map(|ms| jiff::Timestamp::now() - jiff::SignedDuration::from_millis(ms));
            manager.sandboxes.insert(id, left);
        }
        let mut admin = db.connect_admin().await?;
        sqlx::raw_sql("BEGIN; LOCK TABLE job_run_events IN ACCESS EXCLUSIVE MODE")
            .execute(&mut admin)
            .await?;
        let release = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            sqlx::raw_sql("COMMIT").execute(&mut admin).await
        };
        let (left, released) = tokio::join!(drive(&db, &fake, &claim), release);
        released?;
        assert_eq!(left, Left::Ended);
        assert_eq!(first(&db, w).await?, expected);
    }
    Ok(())
}

/// Waits until the fake has made a sandbox.
async fn created(fake: &Fake) -> TestResult {
    for _ in 0..500 {
        if !fake.lock().created.is_empty() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("no sandbox was asked for".into())
}

#[tokio::test]
async fn the_wait_after_a_success_is_no_longer_than_its_limit() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Runs);
    let claim = claim_one(&db).await?;
    // Its command has ended and it is never gone: only the wait for that is left.
    let id = new_id();
    let mut stopping = view(id, SandboxState::Stopping);
    stopping.end = Some(End::Exited(0));
    fake.lock().sandboxes.insert(id, stopping);
    let stored = format!("UPDATE task_attempts SET executor_ref = '{id}'");
    exec(&db, w, &stored).await?;
    let task = SandboxTask {
        executor: executor(&db),
        sandboxes: &fake,
        launch: &fake,
        timing: Timing {
            retry: Duration::from_secs(600),
            ..timing()
        },
        keep_every: Duration::from_millis(1),
        logs: None,
    };
    let left = tokio::time::timeout(Duration::from_secs(60), task.run(&claim)).await?;
    assert_eq!(left, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    Ok(())
}

#[tokio::test]
async fn a_cancel_stops_the_sandbox_before_it_is_recorded() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Runs);
    let claim = claim_one(&db).await?;
    let (left, asked) = tokio::join!(drive(&db, &fake, &claim), async {
        created(&fake).await?;
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await
    });
    asked?;
    assert_eq!(left, Left::Ended);
    assert_eq!(fake.stops(), [StopReason::Owner]);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 cancelled"]);
    Ok(())
}

#[tokio::test]
async fn an_end_waits_until_the_sandbox_is_confirmed_gone() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Runs);
    fake.lock().stuck = true;
    let claim = claim_one(&db).await?;
    let (left, asked) = tokio::join!(drive(&db, &fake, &claim), async {
        created(&fake).await?;
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
        // Well past `Timing::close` of this test.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let during = texts(&db, w, ATTEMPTS).await;
        fake.lock().stuck = false;
        during
    });
    assert_eq!(asked?, ["a 1 running"]);
    assert_eq!(left, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 cancelled"]);
    Ok(())
}

#[tokio::test]
async fn a_copy_that_lost_its_lease_stops_nothing() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Runs);
    let claim = claim_one(&db).await?;
    let (left, asked) = tokio::join!(drive(&db, &fake, &claim), async {
        created(&fake).await?;
        exec(
            &db,
            w,
            "UPDATE task_attempts SET lease_epoch = lease_epoch + 1",
        )
        .await
    });
    asked?;
    assert_eq!(left, Left::TakenOver);
    assert!(fake.stops().is_empty());
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 running"]);
    Ok(())
}

#[tokio::test]
async fn the_reapers_stop_says_when_the_sandbox_is_gone() -> TestResult {
    let (db, _) = run(json!([python("a")])).await?;
    let fake = Arc::new(Fake::new(Fate::Runs));
    let claim = claim_one(&db).await?;
    let runner = SandboxRunner::new(
        TaskKind::Python,
        db.store.clone(),
        COPY,
        fake.clone(),
        fake.clone(),
        Arc::new(Metrics::default()),
        None,
    );
    let id = new_id();
    let mut work = Work {
        attempt: claim.attempt.clone(),
        lease: None,
        compute_id: Some(claim.compute_id),
        open_session: None,
        engine: None,
        query_ids: Vec::new(),
        statement_index: None,
        executor_ref: None,
    };
    let budget = Duration::from_secs(1);
    assert!(runner.stop(&claim.holder, &work, budget).await);
    work.executor_ref = Some(id.to_string());
    assert!(
        runner.stop(&claim.holder, &work, budget).await,
        "none exists"
    );
    fake.lock()
        .sandboxes
        .insert(id, view(id, SandboxState::Running));
    assert!(!runner.stop(&claim.holder, &work, budget).await);
    assert!(runner.stop(&claim.holder, &work, budget).await);
    assert_eq!(fake.stops(), [StopReason::Owner]);
    work.executor_ref = Some("not an id".to_owned());
    assert!(runner.stop(&claim.holder, &work, budget).await);
    Ok(())
}

#[tokio::test]
async fn the_loops_runner_runs_a_python_claim_and_counts_a_lost_lease() -> TestResult {
    for lost in [false, true] {
        let (db, w) = run(json!([python("a")])).await?;
        let fake = Arc::new(Fake::new(Fate::Ends(End::Exited(0))));
        let claim = claim_one(&db).await?;
        if lost {
            exec(
                &db,
                w,
                "UPDATE task_attempts SET lease_epoch = lease_epoch + 1",
            )
            .await?;
        }
        let metrics = Arc::new(Metrics::default());
        let runner = SandboxRunner::new(
            TaskKind::Python,
            db.store.clone(),
            COPY,
            fake.clone(),
            fake.clone(),
            metrics.clone(),
            None,
        );
        assert_eq!(runner.kind(), TaskKind::Python);
        assert!(format!("{runner:?}").starts_with("SandboxRunner"));
        let task = SandboxTask {
            executor: executor(&db),
            sandboxes: &*fake,
            launch: &*fake,
            timing: timing(),
            keep_every: Duration::from_millis(1),
            logs: None,
        };
        assert!(format!("{task:?}").starts_with("SandboxTask"));
        runner.run(&claim).await;
        let expected = if lost { "a 1 running" } else { "a 1 succeeded" };
        assert_eq!(texts(&db, w, ATTEMPTS).await?, [expected]);
        let counted = metrics.render();
        assert_eq!(
            counted.contains("krishiv_platform_jobs_leases_lost_total 1"),
            lost,
            "{counted}"
        );
    }
    Ok(())
}
