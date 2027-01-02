// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox tasks on a real Postgres with a sandbox manager in memory (
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the id before the call, how each end of a sandbox is recorded, take-overs,
//! cancels, the timeout and the stop the Reaper asks for.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    CreateSandbox, RequestedBy, SandboxFuture, SandboxKey, SandboxOwner, SandboxProblem,
    SandboxService, SandboxState, SandboxView, StopReason,
};
use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::loops::TaskRunner as _;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::Failure;
use krishiv_platform_jobs::reaper::{Gone, Reaper, Work};
use krishiv_platform_jobs::sandbox_task::{
    Launch, LaunchRequest, SANDBOX_LOST, SANDBOX_REFUSED, SandboxRunner, SandboxTask, TASK_FAILED,
    TaskLaunch, TaskWork,
};
use krishiv_platform_jobs::sql_task::{Left, Timing};
use krishiv_platform_jobs::sweeper::Sweeper;
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};
use krishiv_platform_sandbox_backend::{Image, Profile, SandboxSize};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::End;
use serde_json::{Value, json};
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts, uncounted};
use run::{ATTEMPTS, COPY, RUN, claim, claim_one, executor, run};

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
    /// Ends with this end so long after it was made, which nobody sees before it is stopped.
    Unseen(End, Duration),
    /// Destroyed, never started.
    NeverStarts,
    /// May not run.
    Refused,
    /// No longer there.
    Vanishes,
    /// Stopped for this reason, with this end of its code.
    Stopped(StopReason, Option<End>),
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
    /// The next creates that find the manager unavailable.
    busy: u32,
    /// Stops fail and leave the sandbox running.
    stuck: bool,
    /// A look has found the sandbox ended for good.
    gone: bool,
    /// What was written into the log, and whether the sandbox was gone by then.
    logged: Vec<(String, bool)>,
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
            busy: 0,
            stuck: false,
            gone: false,
            logged: Vec::new(),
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
            // Ten seconds before a lease of thirty ends, at the latest.
            let latest = Timestamp::now() + SignedDuration::from_secs(20);
            assert!(create.not_after.is_some_and(|until| until <= latest));
            manager.created.push(create);
            manager.made = Some(Timestamp::now());
            let view = view(id, SandboxState::Running);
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
            let (fate, looks) = (manager.fate, manager.looks);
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
                    Fate::NeverStarts => {
                        sandbox.state = SandboxState::Destroyed;
                        sandbox.problem = Some(SandboxProblem {
                            class: "KRISHIV_SANDBOX_START",
                            message: "no host".to_owned(),
                        });
                    }
                    Fate::Refused => sandbox.state = SandboxState::Refused,
                    Fate::Stopped(reason, end) => {
                        sandbox.state = SandboxState::Destroyed;
                        sandbox.stop = Some(reason);
                        sandbox.end = end;
                    }
                    Fate::Runs | Fate::Unseen(..) | Fate::Vanishes => {}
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
                    TaskWork::Python { .. } => None,
                    TaskWork::Container { .. } => Some(Image::Pinned {
                        reference: "launch.example/other".to_owned(),
                        digest: format!("sha256:{}", "b".repeat(64)),
                    }),
                },
                command: match &request.work {
                    TaskWork::Python { file, .. } => Some(vec!["python".to_owned(), file.clone()]),
                    TaskWork::Container { .. } => Some(vec!["launch-command".to_owned()]),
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
            Fate::Stopped(StopReason::Deadline, None),
            "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT".to_owned(),
        ),
    ] {
        let (db, w, _) = ended(fate).await?;
        assert_eq!(first(&db, w).await?, expected);
    }
    Ok(())
}

/// Code that exits with 0 because it was stopped did not succeed, and how it ended does not change what stopped it.
#[tokio::test]
async fn a_stopped_sandbox_ends_its_task_by_the_reason() -> TestResult {
    let timed_out = "a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT".to_owned();
    let refused = format!("a 1 failed {SANDBOX_REFUSED}");
    let lost = format!("a 1 failed {SANDBOX_LOST}");
    for (reason, expected) in [
        (StopReason::Lifetime, timed_out),
        (StopReason::Owner, refused.clone()),
        (StopReason::Admin, refused),
        (StopReason::Lease, lost.clone()),
    ] {
        for end in [Some(End::Exited(0)), Some(End::Signalled(15)), None] {
            let (db, w, _) = ended(Fate::Stopped(reason, end)).await?;
            assert_eq!(first(&db, w).await?, expected, "{reason:?} {end:?}");
        }
    }
    // Nothing told this code to end.
    for (end, expected) in [
        (Some(End::Exited(0)), "a 1 succeeded".to_owned()),
        (Some(End::Exited(3)), format!("a 1 failed {TASK_FAILED}")),
        (None, lost),
    ] {
        let (db, w, _) = ended(Fate::Stopped(StopReason::BackendLost, end)).await?;
        assert_eq!(first(&db, w).await?, expected, "{end:?}");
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
/// ended within them: the database is asked once more.
#[tokio::test]
async fn a_slow_answer_of_the_database_does_not_decide_whether_a_task_was_late() -> TestResult {
    let mut a = python("a");
    a["timeout_seconds"] = json!(60);
    let (db, w) = run(json!([a])).await?;
    let fake = Fake::new(Fate::Ends(End::Exited(0)));
    let claim = claim_one(&db).await?;
    let id = new_id();
    exec(
        &db,
        w,
        &format!(
            "UPDATE task_attempts SET executor_ref = '{id}', started_at = now() - interval '70 seconds'"
        ),
    )
    .await?;
    let started: Timestamp = texts(
        &db,
        w,
        "SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM task_attempts",
    )
    .await?
    .first()
    .ok_or("no attempt")?
    .parse()?;
    {
        let mut manager = fake.lock();
        manager.looks = 0;
        // A second and a half before the timeout.
        let mut left = view(id, SandboxState::Running);
        left.finished_at = Some(started + jiff::SignedDuration::from_millis(58_500));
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
    assert_eq!(first(&db, w).await?, "a 1 succeeded");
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

/// Gives the job's version the run timeout of one second.
async fn one_second(db: &TestDb, w: Workspace) -> TestResult {
    timeout_of_run(db, w, 1).await
}

async fn timeout_of_run(db: &TestDb, w: Workspace, seconds: u32) -> TestResult {
    let set = format!(
        "UPDATE job_versions SET definition = definition || '{{\"timeout_seconds\": {seconds}}}'"
    );
    exec(db, w, &set).await
}

/// The run is cancelled after its timeout passed, while its sandbox is still being stopped: the last line of the log
/// says what the attempt says.
#[tokio::test]
async fn a_cancel_during_the_stop_of_a_run_timeout_is_the_last_line_of_the_log() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    one_second(&db, w).await?;
    let fake = Fake::new(Fate::Runs);
    fake.lock().stuck = true;
    let claim = claim_one(&db).await?;
    let task = SandboxTask {
        executor: executor(&db),
        sandboxes: &fake,
        launch: &fake,
        timing: timing(),
        keep_every: Duration::from_millis(1),
        logs: Some(&fake),
    };
    let (left, asked) = tokio::join!(task.run(&claim), async {
        created(&fake).await?;
        tokio::time::sleep(Duration::from_millis(1600)).await;
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
        fake.lock().stuck = false;
        TestResult::Ok(())
    });
    asked?;
    assert_eq!(left, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 cancelled"]);
    let manager = fake.lock();
    let last = manager.logged.last().map(|(message, _)| message.as_str());
    assert_eq!(last, Some("the task was cancelled"), "{:?}", manager.logged);
    Ok(())
}

const OVER: &str =
    "SELECT (session_closed_at IS NOT NULL)::text FROM task_attempts ORDER BY attempt";

#[tokio::test]
async fn a_run_timeout_before_the_tasks_ends_the_run_once_the_sandbox_is_gone() -> TestResult {
    let mut task = python("a");
    task["retries"] = json!(1);
    task["timeout_seconds"] = json!(3600);
    let (db, w) = run(json!([task])).await?;
    one_second(&db, w).await?;
    let fake = Fake::new(Fate::Runs);
    fake.lock().stuck = true;
    let claim = claim_one(&db).await?;
    let (left, during) = tokio::join!(drive(&db, &fake, &claim), async {
        created(&fake).await?;
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let during = texts(&db, w, ATTEMPTS).await;
        fake.lock().stuck = false;
        during
    });
    assert_eq!(during?, ["a 1 running"], "its sandbox still runs");
    assert_eq!(left, Left::Ended);
    let limit = fake.lock().created[0].deadline.ok_or("no deadline")?;
    assert!(limit <= Duration::from_secs(1), "{limit:?}");
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 timed_out KRISHIV_JOB_RUN_TIMEOUT"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["timed_out t"]);
    assert_eq!(texts(&db, w, OVER).await?, ["true"]);
    Ok(())
}

/// The run's timeout is shorter than the task's, but the sandbox reached its longest life first.
#[tokio::test]
async fn a_sandbox_at_its_longest_life_does_not_end_the_run_by_its_timeout() -> TestResult {
    let mut task = python("a");
    task["timeout_seconds"] = json!(7200);
    let (db, w) = run(json!([task])).await?;
    timeout_of_run(&db, w, 3600).await?;
    let fake = Fake::new(Fate::Stopped(StopReason::Lifetime, Some(End::Exited(0))));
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
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT"]
    );
    let manager = fake.lock();
    let last = manager.logged.last().map(|(message, _)| message.as_str());
    assert_eq!(
        last,
        Some("the task's sandbox reached its longest life"),
        "{:?}",
        manager.logged
    );
    Ok(())
}

#[tokio::test]
async fn code_that_ended_before_the_run_timeout_keeps_its_end() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    one_second(&db, w).await?;
    let fake = Fake::new(Fate::Unseen(End::Exited(0), Duration::from_millis(1)));
    let claim = claim_one(&db).await?;
    assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    Ok(())
}

/// A task that may be tried again, with one after it.
fn one_with_a_next() -> Value {
    let mut a = python("a");
    a["retries"] = json!(1);
    let mut b = python("b");
    b["after"] = json!(["a"]);
    json!([a, b])
}

/// The code went on after the run's timeout and ended by itself before it was stopped.
#[tokio::test]
async fn code_that_ended_after_the_run_timeout_ends_the_run() -> TestResult {
    let (db, w) = run(one_with_a_next()).await?;
    one_second(&db, w).await?;
    let fake = Fake::new(Fate::Unseen(End::Exited(0), Duration::from_millis(1300)));
    fake.lock().stuck = true;
    let claim_a = claim_one(&db).await?;
    let (left, asked) = tokio::join!(drive(&db, &fake, &claim_a), async {
        created(&fake).await?;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        fake.lock().stuck = false;
        TestResult::Ok(())
    });
    asked?;
    assert_eq!(left, Left::Ended);
    run_timed_out(&db, w).await
}

async fn run_timed_out(db: &TestDb, w: Workspace) -> TestResult {
    let attempts = texts(db, w, ATTEMPTS).await?;
    let first = attempts.first().map(String::as_str);
    assert_eq!(first, Some("a 1 timed_out KRISHIV_JOB_RUN_TIMEOUT"));
    assert!(
        !attempts.iter().any(|a| a.starts_with("a 2")),
        "{attempts:?}"
    );
    assert_eq!(texts(db, w, RUN).await?, ["timed_out t"]);
    assert!(claim(db).await?.is_empty(), "nothing of the run goes on");
    Ok(())
}

/// The run's timeout and the task's pass at the same moment: the run is over, and the task's retries do not count.
#[tokio::test]
async fn a_task_with_the_timeout_of_its_run_ends_the_run() -> TestResult {
    let mut tasks = one_with_a_next();
    tasks[0]["timeout_seconds"] = json!(1);
    let (db, w) = run(tasks).await?;
    one_second(&db, w).await?;
    let fake = Fake::new(Fate::Runs);
    let claim_a = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE runs r SET started_at = a.started_at FROM task_attempts a WHERE a.run_id = r.id AND a.task_key = 'a'",
    )
    .await?;
    assert_eq!(drive(&db, &fake, &claim_a).await, Left::Ended);
    run_timed_out(&db, w).await
}

/// The run's timeout passed while nobody held the attempt.
#[tokio::test]
async fn a_task_taken_over_after_the_run_timeout_counts_when_it_ended_before_it() -> TestResult {
    // The run started two minutes ago and its timeout passed a minute ago; the attempt started a minute and a half ago.
    for (seconds_ago, in_time) in [(75, true), (30, false)] {
        let (db, w) = run(one_with_a_next()).await?;
        exec(
            &db,
            w,
            "UPDATE job_versions SET definition = definition || '{\"timeout_seconds\": 60}'",
        )
        .await?;
        let fake = Fake::new(Fate::Ends(End::Exited(0)));
        let claim_a = claim_one(&db).await?;
        let id = new_id();
        exec(
            &db,
            w,
            &format!(
                "UPDATE task_attempts SET executor_ref = '{id}', started_at = now() - interval '90 seconds'"
            ),
        )
        .await?;
        exec(
            &db,
            w,
            "UPDATE runs SET started_at = now() - interval '2 minutes'",
        )
        .await?;
        {
            let mut manager = fake.lock();
            manager.looks = 0;
            let mut left = view(id, SandboxState::Running);
            left.finished_at =
                Some(Timestamp::now() - jiff::SignedDuration::from_secs(seconds_ago));
            manager.sandboxes.insert(id, left);
        }
        assert_eq!(drive(&db, &fake, &claim_a).await, Left::Ended);
        if in_time {
            assert_eq!(first(&db, w).await?, "a 1 succeeded");
        } else {
            run_timed_out(&db, w).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_end_whose_sandbox_is_still_stopping_leaves_the_rest_to_the_sweeper() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let fake = Fake::new(Fate::Ending(End::Exited(0), u32::MAX));
    let claim = claim_one(&db).await?;
    assert_eq!(drive(&db, &fake, &claim).await, Left::Ended);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    assert_eq!(texts(&db, w, OVER).await?, ["false"]);
    let owed = sweeper(&db).owed().await?;
    assert_eq!(owed.len(), 1, "{owed:?}");
    assert_eq!(owed[0].work.attempt, claim.attempt);
    Ok(())
}

/// One more run of the job, its one attempt ready.
async fn next_run(db: &TestDb, w: Workspace, trigger: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal) \
         SELECT org_id, workspace_id, $1, id, name, current_version_id, 'queued', $2, run_as_principal FROM jobs",
    )
    .bind(id)
    .bind(trigger)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                    task_kind, job_version_id, not_before) \
         SELECT org_id, workspace_id, id, 'a', 0, 1, 'pending', 'python', job_version_id, now() \
         FROM runs WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn sweeper(db: &TestDb) -> Sweeper<'_> {
    Sweeper {
        store: &db.store,
        kinds: &[TaskKind::Python],
        metrics: uncounted(),
    }
}

#[tokio::test]
async fn the_next_run_waits_until_the_sandbox_of_a_run_the_sweeper_ended_is_gone() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    one_second(&db, w).await?;
    let first = claim_one(&db).await?;
    let id = new_id();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE task_attempts SET executor_ref = $1")
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE runs SET started_at = now() - interval '1 hour'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let second = next_run(&db, w, "manual").await?;
    assert!(sweeper(&db).owed().await?.is_empty(), "it still runs");
    assert_eq!(sweeper(&db).time_out().await.timed_out.len(), 1);
    assert!(claim(&db).await?.is_empty(), "the sandbox may still run");
    // A backfill's runs run side by side anyway.
    let backfill = next_run(&db, w, "backfill").await?;
    assert_eq!(claim_one(&db).await?.attempt.run_id, backfill);

    let fake = Arc::new(Fake::new(Fate::Runs));
    let runner = SandboxRunner::new(
        TaskKind::Python,
        db.store.clone(),
        COPY,
        fake.clone(),
        fake.clone(),
        Arc::new(Metrics::default()),
        None,
    );
    let budget = Duration::from_secs(1);
    let owed = sweeper(&db).owed().await?;
    let [one] = owed.as_slice() else {
        return Err(format!("{owed:?}").into());
    };
    assert_eq!(one.work.attempt, first.attempt);
    assert!(!one.work.let_go, "its holder may not have noticed yet");
    assert!(!runner.stop(&one.holder, &one.work, budget).await);
    fake.lock()
        .sandboxes
        .insert(id, view(id, SandboxState::Running));
    assert!(!runner.stop(&one.holder, &one.work, budget).await);
    assert_eq!(fake.stops(), [StopReason::Owner]);
    assert!(runner.stop(&one.holder, &one.work, budget).await);

    exec(
        &db,
        w,
        "UPDATE task_attempts SET ended_at = now() - interval '1 minute' WHERE state = 'timed_out'",
    )
    .await?;
    let owed = sweeper(&db).owed().await?;
    assert!(owed.iter().all(|o| o.work.let_go), "{owed:?}");
    for one in &owed {
        sweeper(&db).closed(one).await?;
    }
    assert!(sweeper(&db).owed().await?.is_empty());
    assert_eq!(claim_one(&db).await?.attempt.run_id, second);
    Ok(())
}

#[tokio::test]
async fn a_retry_runs_once_the_sandbox_of_the_lost_attempt_is_confirmed_gone() -> TestResult {
    let (db, w) = run(json!([python("a")])).await?;
    let claim = claim_one(&db).await?;
    exec(&db, w, "UPDATE task_attempts SET executor_ref = 'sandbox'").await?;
    let reaper = Reaper {
        store: &db.store,
        copy: COPY,
        kinds: &[TaskKind::Python],
        metrics: uncounted(),
    };
    let lost = Failure {
        class: "GONE".to_owned(),
        message: "why".to_owned(),
    };
    let Gone::Retry(confirm) = reaper.work_gone(&claim, lost).await? else {
        return Err("no retry".into());
    };
    assert!(confirm.work.let_go);
    reaper.confirm(&confirm, false).await?;
    assert_eq!(texts(&db, w, OVER).await?, ["false", "false"]);
    reaper.confirm(&confirm, true).await?;
    assert_eq!(texts(&db, w, OVER).await?, ["true", "false"]);
    assert_eq!(claim_one(&db).await?.attempt.attempt, 2);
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
        let_go: true,
    };
    let budget = Duration::from_secs(1);
    assert!(runner.stop(&claim.holder, &work, budget).await);
    work.executor_ref = Some(id.to_string());
    assert!(
        runner.stop(&claim.holder, &work, budget).await,
        "none exists"
    );
    work.let_go = false;
    assert!(
        !runner.stop(&claim.holder, &work, budget).await,
        "its holder may still ask for it"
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
