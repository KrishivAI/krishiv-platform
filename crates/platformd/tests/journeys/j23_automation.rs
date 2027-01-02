// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J23 Automation: a developer runs a workspace from code. A service identity, the generated SDK, a scheduled SQL job
//! with retries, a signed webhook, the Terraform provider and one deprecation, each step on a real `platformd serve`
//! over the shared stack. Checkpoint: Sat 01-02 (01-09 if JB-1 lands late).

use std::collections::HashMap;
use std::error::Error;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use krishiv_platform_jobs::scheduler::MAX_LOST;
use serde_json::{Value, json};

use super::common::{Install, Step, pending};

/// The service identity of the journey and its token, in one install.
struct Robot<'a> {
    install: &'a Install,
    id: String,
    token: String,
}

impl<'a> Robot<'a> {
    async fn new(install: &'a Install) -> Result<Self, Box<dyn Error>> {
        let (id, token) = install.operator("nightly-loader").await?;
        Ok(Self { install, id, token })
    }

    /// One request of the service identity under the workspace's path.
    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        expected: StatusCode,
    ) -> Result<Value, Box<dyn Error>> {
        let path = format!("/api/v1/w/{}{path}", self.install.ws);
        self.install
            .call(&self.token, method, &path, body, None)
            .await?
            .expect(expected)
    }

    async fn get(&self, path: &str) -> Result<Value, Box<dyn Error>> {
        self.call(Method::GET, path, None, StatusCode::OK).await
    }

    /// Makes the job `nightly`.
    async fn create(&self, definition: &Value) -> Result<Value, Box<dyn Error>> {
        let job = json!({ "name": "nightly", "definition": definition });
        self.call(Method::POST, "/jobs", Some(&job), StatusCode::CREATED)
            .await
    }

    /// Starts the job `nightly` by hand; answers the run's id.
    async fn run(&self) -> Result<String, Box<dyn Error>> {
        let run = self
            .call(
                Method::POST,
                "/jobs/nightly:run",
                Some(&json!({})),
                StatusCode::ACCEPTED,
            )
            .await?;
        Ok(run["id"].as_str().ok_or("a run id")?.to_owned())
    }

    /// Waits until the run of `id` ends; answers it. The first run also waits for its compute.
    async fn ended(&self, id: &str) -> Result<Value, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let run = self.get(&format!("/runs/{id}")).await?;
            if !matches!(run["state"].as_str(), Some("queued" | "running")) {
                return Ok(run);
            }
            if Instant::now() > deadline {
                return Err(format!("the run has not ended after 180 s: {run}").into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// The attempts of a run that sent a statement, as `(repair pass, task, state)`, in the order they were tried.
    async fn attempts(&self, run: &str) -> Result<Vec<(u64, String, String)>, Box<dyn Error>> {
        let page = self.get(&format!("/runs/{run}/tasks")).await?;
        let mut attempts = Vec::new();
        for item in sent(&page)? {
            attempts.push((
                item["repair_pass"].as_u64().ok_or("a repair pass")?,
                item["task_key"].as_str().ok_or("a task")?.to_owned(),
                item["attempt"].as_u64().ok_or("an attempt")?,
                item["state"].as_str().ok_or("a state")?.to_owned(),
            ));
        }
        attempts.sort();
        Ok(attempts
            .into_iter()
            .map(|(pass, task, _, state)| (pass, task, state))
            .collect())
    }

    /// Repairs a run. The engine confirms the end of the failed attempts' sessions a moment after the run ends; until
    /// then a repair is refused.
    async fn repair(&self, run: &str) -> Step {
        let path = format!("/api/v1/w/{}/runs/{run}:repair", self.install.ws);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let answer = self
                .install
                .call(&self.token, Method::POST, &path, Some(&json!({})), None)
                .await?;
            let open = answer.body["error"]["class"] == "KRISHIV_JOB_SESSION_OPEN";
            if !open || Instant::now() > deadline {
                answer.expect(StatusCode::ACCEPTED)?;
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// The workspace's audit records of one action, as its admin reads them.
    async fn audit(&self, action: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let path = format!("/api/v1/w/{}/audit?action={action}", self.install.ws);
        let page = self
            .install
            .admin(Method::GET, &path, None)
            .await?
            .expect(StatusCode::OK)?;
        Ok(items(&page)?.clone())
    }
}

fn items(page: &Value) -> Result<&Vec<Value>, Box<dyn Error>> {
    page["items"]
        .as_array()
        .ok_or_else(|| format!("no items: {page}").into())
}

/// The attempts of a page that sent a statement. One that ended `lost` before it did is left out: the platform
/// repeats it for free, at most [`MAX_LOST`] times for a task in one run, its repairs included, and the first task of
/// a run has some while the start of its compute still waits for its turn. No other end is left out.
fn sent(page: &Value) -> Result<Vec<&Value>, Box<dyn Error>> {
    let mut lost: HashMap<Option<&str>, u32> = HashMap::new();
    let mut sent = Vec::new();
    for attempt in items(page)? {
        let queries = attempt["query_ids"].as_array().ok_or("no query ids")?;
        if attempt["state"] != "lost" || !queries.is_empty() {
            sent.push(attempt);
            continue;
        }
        let task = attempt["task_key"].as_str();
        let count = lost.entry(task).or_default();
        *count += 1;
        if *count > MAX_LOST {
            return Err(format!("{task:?} was lost more than {MAX_LOST} times: {page}").into());
        }
    }
    Ok(sent)
}

fn sql_task(key: &str, statement: &str, after: &[&str]) -> Value {
    json!({ "key": key, "kind": "sql", "statements": [statement], "after": after })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s01_a_service_identity_gets_a_token_the_api_accepts() -> Step {
    let install = Install::start().await?;
    let (id, token) = install.service_principal("nightly-loader").await?;
    let me = install
        .call(&token, Method::GET, "/api/v1/me", None, None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(me["id"], id.as_str(), "{me}");
    assert_eq!(me["name"], "nightly-loader", "{me}");
    assert!(me.get("email").is_none(), "a service has no email: {me}");

    // One changed character, and the token is nobody's.
    let middle = token.len() / 2;
    let other = if token[middle..].starts_with('a') {
        "b"
    } else {
        "a"
    };
    let mut wrong = token.clone();
    wrong.replace_range(middle..=middle, other);
    install
        .call(&wrong, Method::GET, "/api/v1/me", None, None)
        .await?
        .expect(StatusCode::UNAUTHORIZED)?;
    install.stop().await
}

#[test]
#[ignore = "SD-1: the generated Python SDK"]
fn s02_the_python_sdk_lists_the_workspaces_with_that_token() -> Step {
    pending(
        "SD-1",
        "the SDK built from openapi.json lists workspaces; a bad token is the documented error",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "SD-1: the call through the SDK; the same call to the API runs"]
async fn s03_a_sql_job_with_a_cron_schedule_is_created_through_the_sdk() -> Step {
    let install = Install::start().await?;
    let robot = Robot::new(&install).await?;
    let made = robot
        .create(&json!({
            "tasks": [sql_task("load", "SELECT 1", &[])],
            "triggers": [{ "kind": "cron", "expression": "0 2 * * *", "time_zone": "Europe/Berlin" }],
        }))
        .await?;
    let id = made["id"].as_str().ok_or("a job id")?;

    let read = robot.get(&format!("/jobs/{id}")).await?;
    assert_eq!(read["name"], "nightly", "{read}");
    // The job names no `run_as`: it runs as the identity that made it.
    assert_eq!(read["run_as"]["id"], robot.id.as_str(), "{read}");
    assert_eq!(read["run_as"]["kind"], "service", "{read}");
    assert_eq!(read["paused"], false, "{read}");
    let trigger = &read["definition"]["triggers"][0];
    assert_eq!(trigger["expression"], "0 2 * * *", "{read}");
    assert_eq!(trigger["time_zone"], "Europe/Berlin", "{read}");
    assert_eq!(
        read["definition"]["tasks"][0]["statements"],
        json!(["SELECT 1"]),
        "{read}"
    );
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn s04_a_manual_run_succeeds_and_its_history_and_logs_are_readable() -> Step {
    let install = Install::start_with_engine(21_530..=21_539).await?;
    let robot = Robot::new(&install).await?;
    let job = robot
        .create(&json!({ "tasks": [sql_task("load", "SELECT 40 + 2 AS answer", &[])] }))
        .await?;
    let job = job["id"].as_str().ok_or("a job id")?;
    let id = robot.run().await?;
    let run = robot.ended(&id).await?;
    let events = robot.get(&format!("/runs/{id}/events")).await?;
    assert_eq!(run["state"], "succeeded", "{run}: {events}");
    assert_eq!(run["trigger_kind"], "manual", "{run}");
    assert_eq!(run["actor"]["id"], robot.id.as_str(), "{run}");
    let ended = items(&events)?
        .iter()
        .any(|event| event["kind"] == "run.state" && event["detail"]["state"] == "succeeded");
    assert!(ended, "{events}");

    let history = robot.get(&format!("/runs?job={job}")).await?;
    let listed: Vec<&Value> = items(&history)?.iter().map(|run| &run["id"]).collect();
    assert_eq!(listed, [&json!(id)], "{history}");
    let tasks = robot.get(&format!("/runs/{id}/tasks")).await?;
    let sent = sent(&tasks)?;
    let [task] = sent.as_slice() else {
        return Err(format!("not one attempt that sent its statement: {tasks}").into());
    };
    assert_eq!(task["state"], "succeeded", "{tasks}");
    assert_eq!(
        task["query_ids"].as_array().map(Vec::len),
        Some(1),
        "{tasks}"
    );

    let log = robot.get(&format!("/runs/{id}/logs?task=load")).await?;
    assert_eq!(log["ended"], true, "{log}");
    assert_eq!(log["attempt"], task["attempt"], "{log}: {tasks}");
    let lines = items(&log)?
        .iter()
        .map(|item| serde_json::from_str::<Value>(item["line"].as_str().unwrap_or_default()))
        .collect::<Result<Vec<_>, _>>()?;
    let [started, finished, ..] = lines.as_slice() else {
        return Err(format!("not a line for the statement's start and end: {log}").into());
    };
    assert_eq!(started["sql"], "SELECT 40 + 2 AS answer", "{log}");
    assert_eq!(started["query_id"], task["query_ids"][0], "{log}");
    assert_eq!(finished["message"], "the statement finished", "{log}");
    let rest = format!("/runs/{id}/logs?task=load&after={}", log["next_after"]);
    let rest = robot.get(&rest).await?;
    assert!(items(&rest)?.is_empty(), "{rest}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn s05_a_failing_task_retries_then_a_repair_run_fixes_it() -> Step {
    let install = Install::start_with_engine(21_540..=21_549).await?;
    let robot = Robot::new(&install).await?;
    let definition = |statement: &str| {
        let mut second = sql_task("transform", statement, &["load"]);
        second["retries"] = json!(2);
        second["retry_backoff_seconds"] = json!(1);
        json!({ "tasks": [sql_task("load", "SELECT 1", &[]), second] })
    };
    let job = robot
        .create(&definition("SELECT * FROM no_such_table"))
        .await?;
    let id = robot.run().await?;
    let run = robot.ended(&id).await?;
    assert_eq!(run["state"], "failed", "{run}");
    let attempt = |pass, task: &str, state: &str| (pass, task.to_owned(), state.to_owned());
    let first = [
        attempt(0, "load", "succeeded"),
        attempt(0, "transform", "failed"),
        attempt(0, "transform", "failed"),
        attempt(0, "transform", "failed"),
    ];
    assert_eq!(robot.attempts(&id).await?, first);

    let version = job["version"].as_i64().ok_or("a version")?;
    let path = format!("/api/v1/w/{}/jobs/nightly", install.ws);
    install
        .call(
            &robot.token,
            Method::PATCH,
            &path,
            Some(&json!({ "definition": definition("SELECT 2") })),
            Some(&format!("\"{version}\"")),
        )
        .await?
        .expect(StatusCode::OK)?;
    robot.repair(&id).await?;
    let run = robot.ended(&id).await?;
    assert_eq!(run["state"], "succeeded", "{run}");
    assert_eq!(run["repair_pass"], 1, "{run}");
    // `load` keeps its result: the repair ran the failed task only.
    let mut both = first.to_vec();
    both.push(attempt(1, "transform", "succeeded"));
    assert_eq!(robot.attempts(&id).await?, both);
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn s06_a_job_that_keeps_failing_pauses_itself() -> Step {
    let install = Install::start_with_engine(21_550..=21_559).await?;
    let robot = Robot::new(&install).await?;
    // Every 10 seconds; a fire while a run is active is skipped, and does not count.
    let job = robot
        .create(&json!({
            "tasks": [sql_task("load", "SELECT * FROM no_such_table", &[])],
            "triggers": [{ "kind": "cron", "expression": "*/10 * * * * *", "time_zone": "UTC" }],
            "pause_after_failures": 2,
        }))
        .await?;
    let job = job["id"].as_str().ok_or("a job id")?;
    let deadline = Instant::now() + Duration::from_secs(300);
    while robot.get("/jobs/nightly").await?["paused"] != true {
        if Instant::now() > deadline {
            let runs = robot.get(&format!("/runs?job={job}")).await?;
            return Err(format!("the job is not paused after 300 s: {runs}").into());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let failed = robot.get(&format!("/runs?job={job}&state=failed")).await?;
    assert!(items(&failed)?.len() >= 2, "{failed}");
    assert!(
        items(&failed)?
            .iter()
            .all(|run| run["trigger_kind"] == "cron"),
        "{failed}"
    );
    // The audit trail says who paused it and why; the run list does not.
    let pauses = robot.audit("job.pause").await?;
    let [pause] = pauses.as_slice() else {
        return Err(format!("not one pause: {pauses:?}").into());
    };
    let details = &pause["details"];
    assert_eq!(details["actor"], "scheduler", "{pause}");
    let failures = details["consecutive_failures"].as_str().ok_or("a count")?;
    assert!(failures.parse::<u32>()? >= 2, "{pause}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s07_every_run_is_audited_as_the_service_identity() -> Step {
    let install = Install::start_without_engine(21_560..=21_569).await?;
    let robot = Robot::new(&install).await?;
    let job = robot
        .create(&json!({
            "tasks": [sql_task("load", "SELECT 1", &[])],
            "triggers": [{ "kind": "cron", "expression": "*/10 * * * * *", "time_zone": "UTC" }],
        }))
        .await?;
    assert_eq!(job["owner"]["id"], robot.id.as_str(), "{job}");
    // One run by hand, and one the schedule starts. No engine runs here, so the fires after it may be skipped.
    let scheduled = |record: &Value| record["details"]["actor"] == "scheduler";
    let deadline = Instant::now() + Duration::from_secs(60);
    while !robot.audit("job.run").await?.iter().any(scheduled) {
        if Instant::now() > deadline {
            return Err("the schedule started no run in 60 s".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    robot.run().await?;
    let mut records = robot.audit("job.run").await?;
    assert!(records.iter().any(|r| !scheduled(r)), "{records:?}");
    let created = robot.audit("job.create").await?;
    assert_eq!(created.len(), 1, "{created:?}");
    records.extend(created);
    for record in &records {
        assert_eq!(record["principal"]["id"], robot.id.as_str(), "{record}");
        assert_eq!(record["principal"]["kind"], "service", "{record}");
        assert_eq!(record["outcome"], "allowed", "{record}");
    }
    install.stop().await
}

#[test]
#[ignore = "SD-1: webhooks"]
fn s08_a_webhook_receives_the_run_event_signed() -> Step {
    pending(
        "SD-1",
        "a receiver on 127.0.0.1 gets run.finished with a valid signature; a wrong secret fails verification",
    )
}

#[test]
#[ignore = "SD-1: the Terraform provider's first resources (repo terraform-provider-krishiv)"]
fn s09_terraform_creates_the_job_and_a_second_plan_is_empty() -> Step {
    pending(
        "SD-1",
        "apply creates the job resource; plan afterwards shows no change; destroy deletes it",
    )
}

#[test]
#[ignore = "no public route is deprecated yet; the headers are tested in krishiv-platform-api/tests/deprecation.rs"]
fn s10_a_deprecated_route_answers_with_its_deprecation_and_sunset_headers() -> Step {
    pending(
        "SD-1",
        "the deprecated route still works and carries Deprecation and Sunset; the SDK warns once",
    )
}
