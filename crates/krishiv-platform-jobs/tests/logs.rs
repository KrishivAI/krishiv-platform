// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log route on a real Postgres and a log store in memory: pages, the attempt a query names, the refusals, and the
//! followed log (lines, a resumed stream, the last line without a newline, the end with the retry, the limits, a stop).

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::{Extension, Router};
use futures_util::StreamExt as _;
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::dbt::RESULTS_NAME;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::logs::{
    FollowLimits, KRISHIV_JOB_ATTEMPT_NOT_FOUND, KRISHIV_JOB_LOG_TASK_REQUIRED, RunLogs,
    STORE_WITHIN, log_entries, mount_logs,
};
use krishiv_platform_jobs::scheduler::{AttemptKey, Holder};
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId, RunId, WorkspaceId};
use krishiv_sandbox_protocol::FileName;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;

#[expect(dead_code, reason = "the helpers of the loops' tests")]
mod common;
#[expect(dead_code, reason = "the helpers of the loops' tests")]
#[path = "common/logs.rs"]
mod memory;
#[expect(dead_code, reason = "the helpers of the loops' tests")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts};
use memory::MemoryLogs;

/// The longest a test waits for the next events; a look at the log comes every two seconds.
const WAIT: Duration = Duration::from_secs(30);

/// [`MemoryLogs`] whose chunks past the first cannot be read while `broken`, and that answers no listing while
/// `hanging`.
#[derive(Debug, Default)]
struct Logs {
    memory: MemoryLogs,
    broken: AtomicBool,
    hanging: AtomicBool,
    /// Told of each listing that hangs.
    hung: Notify,
}

impl LogStore for Logs {
    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        if self.hanging.load(Ordering::Relaxed) {
            self.hung.notify_one();
            return Box::pin(std::future::pending());
        }
        self.memory.chunks(key)
    }

    fn read<'a>(&'a self, key: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        if start > 0 && self.broken.load(Ordering::Relaxed) {
            return Box::pin(async { Err(LogStoreError("broken".into())) });
        }
        self.memory.read(key, start)
    }

    fn write_output<'a>(&'a self, key: &'a LogKey, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        self.memory.write_output(key, body)
    }

    fn read_output<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        self.memory.read_output(key)
    }

    fn read_result<'a>(
        &'a self,
        key: &'a LogKey,
        name: &'a FileName,
        most: u64,
    ) -> LogFuture<'a, Option<Vec<u8>>> {
        self.memory.read_result(key, name, most)
    }

    fn write<'a>(&'a self, key: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        self.memory.write(key, start, body)
    }
}

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Holds nothing: a caller reads the runs of its own jobs only.
struct HoldsNothing;

impl HoldsCheck for HoldsNothing {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(false) })
    }
}

/// Holds everything: a caller reads every run of the workspace.
struct HoldsAll;

impl HoldsCheck for HoldsAll {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// One run whose task `t` has a running first attempt.
struct Fixture {
    db: TestDb,
    w: Workspace,
    run: Uuid,
    owner: Caller,
    logs: Arc<Logs>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    fixture_of(run::sql("t")).await
}

/// The fixture whose task `t` is `task`.
async fn fixture_of(task: Value) -> Result<Fixture, Box<dyn Error>> {
    let (db, w) = run::run(json!([task])).await?;
    let ids = texts(
        &db,
        w,
        "SELECT concat_ws(' ', id, run_as_principal) FROM runs",
    )
    .await?;
    let (run, who) = ids
        .first()
        .and_then(|row| row.split_once(' '))
        .ok_or("no run")?;
    let f = Fixture {
        run: run.parse()?,
        owner: Caller {
            org_id: w.org,
            principal_id: who.parse()?,
        },
        db,
        w,
        logs: Arc::default(),
    };
    f.set("running").await?;
    Ok(f)
}

impl Fixture {
    async fn set(&self, state: &str) -> TestResult {
        exec(
            &self.db,
            self.w,
            &format!("UPDATE task_attempts SET state = '{state}' WHERE attempt = 1"),
        )
        .await
    }

    /// Another attempt of `t`, as a retry or a repair makes it.
    async fn attempt(&self, pass: u32, attempt: u32) -> TestResult {
        exec(
            &self.db,
            self.w,
            &format!(
                "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                            task_kind, job_version_id) \
                 SELECT org_id, workspace_id, run_id, task_key, {pass}, {attempt}, 'pending', task_kind, \
                        job_version_id FROM task_attempts WHERE repair_pass = 0 AND attempt = 1"
            ),
        )
        .await
    }

    fn key(&self, pass: u32, attempt: u32) -> LogKey {
        LogKey {
            holder: Holder {
                org_id: self.w.org,
                workspace_id: self.w.ws,
            },
            attempt: AttemptKey {
                run_id: self.run,
                task_key: "t".into(),
                repair_pass: pass,
                attempt,
            },
        }
    }

    async fn write(&self, pass: u32, attempt: u32, start: u64, text: &str) -> TestResult {
        let key = self.key(pass, attempt);
        let wrote = self
            .logs
            .write(&key, start, text.as_bytes().to_vec())
            .await
            .map_err(|e| e.0)?;
        assert_eq!(wrote, Wrote::Written);
        Ok(())
    }

    fn routes(
        &self,
        caller: &Caller,
        store: Option<Arc<dyn LogStore>>,
        limits: FollowLimits,
    ) -> Result<(Router, RunLogs), Box<dyn Error>> {
        self.routes_holding(caller, store, limits, Arc::new(HoldsNothing))
    }

    fn routes_holding(
        &self,
        caller: &Caller,
        store: Option<Arc<dyn LogStore>>,
        limits: FollowLimits,
        holds: Arc<dyn HoldsCheck>,
    ) -> Result<(Router, RunLogs), Box<dyn Error>> {
        let table = RouteTable::new(log_entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(*caller))
            .denials(Denials::new(self.db.store.clone(), Arc::new(SystemClock)));
        let jobs = Jobs::new(self.db.store.clone(), holds, Arc::new(Metrics::new()));
        let logs = RunLogs::new(jobs, store, limits);
        let router = mount_logs(router, &logs)?;
        Ok((router.finish((), FrameConfig::default())?, logs))
    }

    fn app(&self) -> Result<Router, Box<dyn Error>> {
        let logs: Arc<dyn LogStore> = self.logs.clone();
        Ok(self
            .routes(&self.owner, Some(logs), FollowLimits::default())?
            .0)
    }

    async fn get(
        &self,
        app: &Router,
        query: &str,
        resume: Option<&str>,
    ) -> Result<Response, Box<dyn Error>> {
        self.get_in(app, self.w.ws, query, resume).await
    }

    async fn get_in(
        &self,
        app: &Router,
        ws: Uuid,
        query: &str,
        resume: Option<&str>,
    ) -> Result<Response, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(ws);
        let run = RunId::from_uuid(self.run);
        let mut request = Request::get(format!("/api/v1/w/{ws}/runs/{run}/logs{query}"));
        if let Some(id) = resume {
            request = request.header("last-event-id", id);
        }
        Ok(app.clone().oneshot(request.body(Body::empty())?).await?)
    }

    /// `GET .../tasks/t/output{query}`.
    async fn output(
        &self,
        app: &Router,
        ws: Uuid,
        query: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.of_task(app, ws, &format!("output{query}")).await
    }

    /// `GET .../tasks/t/{rest}`.
    async fn of_task(
        &self,
        app: &Router,
        ws: Uuid,
        rest: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(ws);
        let run = RunId::from_uuid(self.run);
        let path = format!("/api/v1/w/{ws}/runs/{run}/tasks/t/{rest}");
        let request = Request::get(path).body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn page(&self, app: &Router, query: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let response = self.get(app, query, None).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 24).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    async fn follow(
        &self,
        app: &Router,
        query: &str,
        resume: Option<&str>,
    ) -> Result<Events, Box<dyn Error>> {
        let response = self
            .get(app, &format!("?task=t&follow=true{query}"), resume)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        Ok(Events(response.into_body().into_data_stream()))
    }
}

struct Events(BodyDataStream);

impl Events {
    /// The next block of events; `None` at the end of the stream.
    async fn next(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        match tokio::time::timeout(WAIT, self.0.next()).await? {
            Some(block) => Ok(Some(String::from_utf8(block?.to_vec())?)),
            None => Ok(None),
        }
    }

    /// The next block that is not a keep-alive.
    async fn some(&mut self) -> Result<String, Box<dyn Error>> {
        loop {
            match self.next().await? {
                Some(text) if text.starts_with(':') => {}
                Some(text) => return Ok(text),
                None => return Err("the stream ended".into()),
            }
        }
    }
}

fn line(offset: u64, text: &str) -> String {
    format!("event: line\nid: {offset}\ndata: {text}\n\n")
}

const END: &str = "event: end\ndata: {\"next\":null,\"reason\":\"final\"}\n\n";

#[tokio::test]
async fn a_page_gives_whole_lines_and_the_offset_to_go_on_from() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    let (status, page) = f.page(&app, "?task=t").await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page,
        json!({"items": [], "next_after": 0, "repair_pass": 0, "attempt": 1, "ended": false})
    );

    // A line may lie over two chunks; one without its newline waits while the attempt runs.
    f.write(0, 1, 0, "one\ntw").await?;
    f.write(0, 1, 6, "o\nsix").await?;
    let (_, page) = f.page(&app, "?task=t").await?;
    let lines = json!([{"offset": 4, "line": "one"}, {"offset": 8, "line": "two"}]);
    assert_eq!(page["items"], lines);
    assert_eq!(
        (&page["next_after"], &page["ended"]),
        (&json!(8), &json!(false))
    );

    f.set("succeeded").await?;
    let (_, page) = f.page(&app, "?task=t&after=8").await?;
    assert_eq!(page["items"], json!([{"offset": 11, "line": "six"}]));
    assert_eq!(
        (&page["next_after"], &page["ended"]),
        (&json!(11), &json!(true))
    );
    let (_, page) = f.page(&app, "?task=t&after=11").await?;
    assert_eq!((&page["items"], &page["ended"]), (&json!([]), &json!(true)));
    Ok(())
}

#[tokio::test]
async fn a_long_log_takes_more_than_one_page() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    f.write(0, 1, 0, &"x\n".repeat(1500)).await?;
    f.set("failed").await?;
    let (_, first) = f.page(&app, "?task=t").await?;
    assert_eq!(first["items"].as_array().map(Vec::len), Some(1000));
    assert_eq!(
        (&first["next_after"], &first["ended"]),
        (&json!(2000), &json!(false))
    );
    let (_, second) = f.page(&app, "?task=t&after=2000").await?;
    assert_eq!(second["items"].as_array().map(Vec::len), Some(500));
    assert_eq!(
        (&second["next_after"], &second["ended"]),
        (&json!(3000), &json!(true))
    );
    Ok(())
}

#[tokio::test]
async fn a_chunk_that_cannot_be_read_loses_no_line() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    f.write(0, 1, 0, "one\ntw").await?;
    f.write(0, 1, 6, "o\n").await?;
    f.set("succeeded").await?;
    f.logs.broken.store(true, Ordering::Relaxed);
    let (status, page) = f.page(&app, "?task=t").await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"], json!([{"offset": 4, "line": "one"}]));
    assert_eq!(
        (&page["next_after"], &page["ended"]),
        (&json!(4), &json!(false))
    );

    let mut events = f.follow(&app, "", None).await?;
    assert_eq!(events.some().await?, line(4, "one"));
    f.logs.broken.store(false, Ordering::Relaxed);
    assert_eq!(events.some().await?, line(8, "two"));
    assert_eq!(events.some().await?, END);
    Ok(())
}

#[tokio::test]
async fn a_lost_chunk_is_passed_over() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    f.write(0, 1, 0, "one\n").await?;
    f.write(0, 1, 10, "four\n").await?;
    f.set("succeeded").await?;
    let (_, page) = f.page(&app, "?task=t").await?;
    let lines = json!([{"offset": 4, "line": "one"}, {"offset": 15, "line": "four"}]);
    assert_eq!((&page["items"], &page["ended"]), (&lines, &json!(true)));
    Ok(())
}

#[tokio::test]
async fn the_newest_attempt_is_read_unless_the_query_names_one() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    f.attempt(0, 2).await?;
    f.attempt(1, 1).await?;
    f.write(0, 1, 0, "first\n").await?;
    f.write(0, 2, 0, "retry\n").await?;
    f.write(1, 1, 0, "repair\n").await?;
    for (query, pass, attempt, text) in [
        ("", 1, 1, "repair"),
        ("&repair_pass=0", 0, 2, "retry"),
        ("&repair_pass=0&attempt=1", 0, 1, "first"),
        ("&attempt=2", 0, 2, "retry"),
    ] {
        let (_, page) = f.page(&app, &format!("?task=t{query}")).await?;
        assert_eq!(page["items"][0]["line"], text, "{query}");
        assert_eq!(
            (&page["repair_pass"], &page["attempt"]),
            (&json!(pass), &json!(attempt)),
            "{query}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn what_cannot_be_read_is_refused() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    let (status, body) = f.page(&app, "").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains(KRISHIV_JOB_LOG_TASK_REQUIRED),
        "{body}"
    );
    for query in [
        "?task=other",
        "?task=%00",
        "?task=t&attempt=2",
        "?task=t&repair_pass=4294967295",
        "?task=t&attempt=2&follow=true",
    ] {
        let (status, body) = f.page(&app, query).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{query}: {body}");
        assert!(
            body.to_string().contains(KRISHIV_JOB_ATTEMPT_NOT_FOUND),
            "{body}"
        );
    }
    let bad = f.get(&app, "?task=t&follow=true", Some("x")).await?;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // A run is absent for someone else, for the same person in another organization, and in another workspace, with or
    // without `follow`.
    let person = Caller {
        org_id: f.w.org,
        principal_id: Uuid::new_v4(),
    };
    let organization = Caller {
        org_id: Uuid::new_v4(),
        principal_id: f.owner.principal_id,
    };
    let elsewhere = Workspace {
        ws: Uuid::new_v4(),
        ..f.w
    };
    let mut absent = Vec::new();
    for (caller, w) in [(person, f.w), (organization, f.w), (f.owner, elsewhere)] {
        let logs: Arc<dyn LogStore> = f.logs.clone();
        absent.push((
            f.routes(&caller, Some(logs), FollowLimits::default())?.0,
            w.ws,
        ));
    }
    // A deployment without a store has no logs to give.
    let (without, _) = f.routes(&f.owner, None, FollowLimits::default())?;
    for query in ["?task=t", "?task=t&follow=true"] {
        for (app, ws) in &absent {
            let response = f.get_in(app, *ws, query, None).await?;
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
            let body = String::from_utf8(body.to_vec())?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{query}: {body}");
            assert!(!body.contains(KRISHIV_JOB_ATTEMPT_NOT_FOUND), "{body}");
        }
        let (status, body) = f.page(&without, query).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{query}: {body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_followed_log_goes_on_until_the_attempt_has_ended() -> TestResult {
    let f = fixture().await?;
    let app = f.app()?;
    f.write(0, 1, 0, "one\n").await?;
    let mut events = f.follow(&app, "", None).await?;
    assert_eq!(events.some().await?, line(4, "one"));
    f.write(0, 1, 4, "two\nla").await?;
    assert_eq!(events.some().await?, line(8, "two"));
    f.write(0, 1, 10, "st").await?;
    f.attempt(0, 2).await?;
    f.set("failed").await?;
    assert_eq!(events.some().await?, line(12, "last"));
    let end = events.some().await?;
    let data = end
        .strip_prefix("event: end\ndata: ")
        .ok_or_else(|| end.clone())?;
    assert_eq!(
        serde_json::from_str::<Value>(data)?,
        json!({"reason": "final", "next": {"repair_pass": 0, "attempt": 2}})
    );
    assert_eq!(events.next().await?, None);

    // A browser that lost the stream goes on after the last line it has; the header wins over the URL's `after`.
    let mut events = f.follow(&app, "&attempt=1&after=0", Some("8")).await?;
    assert_eq!(events.some().await?, line(12, "last"));
    Ok(())
}

#[tokio::test]
async fn the_open_streams_are_limited_and_end_when_the_copy_stops() -> TestResult {
    let f = fixture().await?;
    let logs: Arc<dyn LogStore> = f.logs.clone();
    let limits = FollowLimits {
        per_person: 1,
        per_copy: 10,
    };
    let (app, state) = f.routes(&f.owner, Some(logs), limits)?;
    let first = f.follow(&app, "", None).await?;
    let refused = f.get(&app, "?task=t&follow=true", None).await?;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "10");
    // A page needs no place, and a closed stream frees its own.
    assert_eq!(f.page(&app, "?task=t").await?.0, StatusCode::OK);
    drop(first);
    let mut second = f.follow(&app, "", None).await?;
    state.stop();
    assert_eq!(second.next().await?, None);
    drop(second);
    assert_eq!(f.follow(&app, "", None).await?.next().await?, None);
    Ok(())
}

#[tokio::test]
async fn a_store_that_hangs_fails_a_page_and_does_not_hold_up_a_stop() -> TestResult {
    let f = fixture().await?;
    let logs: Arc<dyn LogStore> = f.logs.clone();
    let (app, state) = f.routes(&f.owner, Some(logs), FollowLimits::default())?;
    f.write(0, 1, 0, "one\n").await?;
    let mut events = f.follow(&app, "", None).await?;
    assert_eq!(events.some().await?, line(4, "one"));

    f.logs.hanging.store(true, Ordering::Relaxed);
    let page = tokio::time::timeout(STORE_WITHIN * 2, f.page(&app, "?task=t"));
    let (status, body) = page.await??;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    // The stream's own look hangs now; the page's was told of above.
    f.logs.hung.notified().await;
    let stop = async {
        tokio::time::timeout(WAIT, f.logs.hung.notified()).await?;
        state.stop();
        Ok::<_, Box<dyn Error>>(tokio::time::Instant::now())
    };
    let (ended, stopped) = tokio::join!(
        async { (events.next().await, tokio::time::Instant::now()) },
        stop
    );
    assert_eq!(ended.0?, None);
    assert!(ended.1.duration_since(stopped?) < STORE_WITHIN / 2);
    Ok(())
}

const READS: &str = "SELECT concat_ws(' ', outcome, object_kind, details->>'task', details->>'attempt') \
                     FROM audit_records WHERE action = 'job.output.read' ORDER BY at, id";

fn capturing() -> Value {
    let mut task = run::sql("t");
    task["capture_result"] = json!(true);
    task
}

#[tokio::test]
async fn an_output_says_why_it_is_not_there() -> TestResult {
    let plain = fixture().await?;
    let (status, body) = plain.output(&plain.app()?, plain.w.ws, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "not_requested");

    let f = fixture_of(capturing()).await?;
    let app = f.app()?;
    for (state, reason) in [
        ("running", "the attempt has not ended"),
        ("failed", "the attempt did not succeed"),
        (
            "succeeded",
            "the output could not be stored or has been removed with the log",
        ),
    ] {
        f.set(state).await?;
        let (status, body) = f.output(&app, f.w.ws, "").await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["state"], &body["reason"]),
            (&json!("unavailable"), &json!(reason))
        );
    }
    let stored =
        json!({"run_as": f.owner.principal_id, "state": "unavailable", "reason": "why not"});
    f.logs
        .write_output(&f.key(0, 1), serde_json::to_vec(&stored)?)
        .await
        .map_err(|e| e.0)?;
    let (_, body) = f.output(&app, f.w.ws, "").await?;
    assert_eq!(body["reason"], "why not");
    let (without, _) = f.routes(&f.owner, None, FollowLimits::default())?;
    let (status, body) = f.output(&without, f.w.ws, "").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(texts(&f.db, f.w, READS).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn only_the_run_as_principal_reads_the_rows_and_each_read_is_recorded() -> TestResult {
    let f = fixture_of(capturing()).await?;
    f.set("succeeded").await?;
    let stored = json!({
        "run_as": f.owner.principal_id,
        "state": "captured",
        "columns": [{"name": "n", "type": "bigint"}],
        "rows": [["1"]],
        "row_count": 1,
        "bytes": 5,
        "truncated": true,
    });
    f.logs
        .write_output(&f.key(0, 1), serde_json::to_vec(&stored)?)
        .await
        .map_err(|e| e.0)?;
    let app = f.app()?;
    let metadata = json!({
        "state": "captured", "row_count": 1, "bytes": 5, "truncated": true,
        "repair_pass": 0, "attempt": 1,
    });

    let (status, body) = f.output(&app, f.w.ws, "?rows=false").await?;
    assert_eq!((status, &body), (StatusCode::OK, &metadata));
    assert!(texts(&f.db, f.w, READS).await?.is_empty());

    let (status, body) = f.output(&app, f.w.ws, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["columns"], stored["columns"]);
    assert_eq!(body["rows"], stored["rows"]);
    assert_eq!(texts(&f.db, f.w, READS).await?, ["allowed run t 0.1"]);

    let other = Caller {
        org_id: f.w.org,
        principal_id: Uuid::new_v4(),
    };
    let logs: Arc<dyn LogStore> = f.logs.clone();
    let (reader, _) = f.routes_holding(
        &other,
        Some(logs.clone()),
        FollowLimits::default(),
        Arc::new(HoldsAll),
    )?;
    let (status, body) = f.output(&reader, f.w.ws, "").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = f.output(&reader, f.w.ws, "?rows=false").await?;
    assert_eq!((status, &body), (StatusCode::OK, &metadata));

    // Who may not read the run, and another workspace, learn nothing.
    let (stranger, _) = f.routes(&other, Some(logs), FollowLimits::default())?;
    for (app, ws) in [(&stranger, f.w.ws), (&app, Uuid::new_v4())] {
        let (status, body) = f.output(app, ws, "?rows=false").await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    assert_eq!(
        texts(&f.db, f.w, READS).await?,
        ["allowed run t 0.1", "denied run"]
    );
    Ok(())
}

/// A repair onto a new job version: whether rows were asked for is read from the version each attempt ran.
#[tokio::test]
async fn whether_rows_were_asked_for_is_read_from_the_attempts_own_job_version() -> TestResult {
    let f = fixture_of(capturing()).await?;
    f.attempt(1, 1).await?;
    exec(
        &f.db,
        f.w,
        "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source, \
                                   created_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), job_id, 2, \
                jsonb_set(definition, '{tasks,0,capture_result}', 'false'), definition_hash, source, created_by \
         FROM job_versions",
    )
    .await?;
    exec(
        &f.db,
        f.w,
        "UPDATE task_attempts SET job_version_id = (SELECT id FROM job_versions WHERE number = 2) \
         WHERE repair_pass = 1",
    )
    .await?;
    exec(&f.db, f.w, "UPDATE task_attempts SET state = 'succeeded'").await?;
    let app = f.app()?;
    for (query, state) in [("", "not_requested"), ("?pass=0&attempt=1", "unavailable")] {
        let (status, body) = f.output(&app, f.w.ws, query).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], state, "{body}");
    }
    Ok(())
}

/// A repair gives the run a new run-as principal; an earlier attempt's rows stay with the one it ran as.
#[tokio::test]
async fn rows_are_read_by_who_the_attempt_ran_as_not_who_the_run_is_now() -> TestResult {
    let f = fixture_of(capturing()).await?;
    f.set("succeeded").await?;
    let before = Caller {
        org_id: f.w.org,
        principal_id: Uuid::new_v4(),
    };
    let stored = json!({
        "run_as": before.principal_id,
        "state": "captured",
        "columns": [{"name": "n", "type": "bigint"}],
        "rows": [["1"]],
        "row_count": 1,
        "bytes": 5,
        "truncated": false,
    });
    f.logs
        .write_output(&f.key(0, 1), serde_json::to_vec(&stored)?)
        .await
        .map_err(|e| e.0)?;
    let (status, body) = f.output(&f.app()?, f.w.ws, "").await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let logs: Arc<dyn LogStore> = f.logs.clone();
    let (then, _) = f.routes_holding(
        &before,
        Some(logs),
        FollowLimits::default(),
        Arc::new(HoldsAll),
    )?;
    let (status, body) = f.output(&then, f.w.ws, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rows"], stored["rows"]);
    Ok(())
}

#[tokio::test]
async fn a_dbt_tasks_results_are_answered_and_their_absence_is_explained() -> TestResult {
    let f = fixture_of(json!({
        "key": "t",
        "kind": "dbt",
        "dbt": {"project": "/Volumes/c/s/v/shop", "target_schema": "shop"},
    }))
    .await?;
    let app = f.app()?;
    for (state, says) in [("running", "has not ended"), ("failed", "left no results")] {
        f.set(state).await?;
        let (status, body) = f.of_task(&app, f.w.ws, "dbt-results").await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "unavailable");
        let reason = body["reason"].as_str().unwrap_or_default();
        assert!(reason.contains(says), "{body}");
    }
    let results = json!({"results": [
        {"unique_id": "model.shop.a", "status": "success", "execution_time": 2.0,
         "adapter_response": {"rows_affected": 3}},
        {"unique_id": "model.shop.b", "status": "error", "message": "[X] no"},
    ]});
    let keep = |body: Vec<u8>| f.logs.memory.keep_result(&f.key(0, 1), RESULTS_NAME, body);
    keep(serde_json::to_vec(&results)?);
    let (status, body) = f
        .of_task(&app, f.w.ws, "dbt-results?pass=0&attempt=1")
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "state": "available",
            "models_total": 2,
            "models_failed": 1,
            "first_failed_model": "b",
            "nodes": [
                {"name": "a", "kind": "model", "state": "success", "seconds": 2.0, "rows": 3},
                {"name": "b", "kind": "model", "state": "error", "seconds": 0.0, "message": "[X] no"},
            ],
            "repair_pass": 0,
            "attempt": 1,
        })
    );
    // The task's code can write anything there.
    for hostile in [b"not json".to_vec(), vec![b' '; (10 << 20) + 1]] {
        keep(hostile);
        let (status, body) = f.of_task(&app, f.w.ws, "dbt-results").await?;
        assert_eq!(
            (status, &body["state"]),
            (StatusCode::OK, &json!("unavailable"))
        );
    }
    let (status, _) = f.of_task(&app, Uuid::now_v7(), "dbt-results").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (without, _) = f.routes(&f.owner, None, FollowLimits::default())?;
    let (status, _) = f.of_task(&without, f.w.ws, "dbt-results").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}
