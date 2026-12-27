// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Jobs and their runs.

use axum::http::StatusCode;
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, Wrote};
use krishiv_platform_types::{BackfillId, JobId, PlatformId, RunId, WorkspaceId};
use serde_json::json;
use uuid::Uuid;

use super::{Class, TestResult, classes, leaks, public_gets, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/w/{ws}/jobs", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/{job}", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/{job}/versions", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/{job}/backfills", Class::Jobs),
    ("/api/v1/w/{ws}/backfills/{backfill}", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/fires", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/fires/preview", Class::Jobs),
    ("/api/v1/w/{ws}/runs", Class::Jobs),
    ("/api/v1/w/{ws}/runs/tasks", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}/tasks", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}/events", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}/logs", Class::Jobs),
    (
        "/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output",
        Class::Jobs,
    ),
];

/// A log store in which every attempt's log is one line that names the attempt's workspace.
#[derive(Debug)]
pub(crate) struct HolderLogs;

fn holder_line(key: &LogKey) -> Vec<u8> {
    format!("in {}\n", key.holder.workspace_id).into_bytes()
}

impl LogStore for HolderLogs {
    fn write_output<'a>(&'a self, _: &'a LogKey, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Ok(Wrote::Exists) })
    }

    fn read_output<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }

    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        let size = holder_line(key).len() as u64;
        Box::pin(async move { Ok(vec![Chunk { start: 0, size }]) })
    }

    fn read<'a>(&'a self, key: &'a LogKey, _: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async move { Ok(holder_line(key)) })
    }

    fn write<'a>(&'a self, _: &'a LogKey, _: u64, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Ok(Wrote::Exists) })
    }
}

/// Every job and run `GET`: with the caller's own workspace, job and run it answers `200` and shows nothing of the
/// other side; with the other organization's workspace, or its job or run in the caller's own workspace, it answers
/// as an absent one does.
#[tokio::test]
async fn the_other_organizations_jobs_and_runs_are_absent() -> TestResult {
    let w = world().await?;
    let mut made = Vec::new();
    for s in [&w.a, &w.b] {
        let jobs = format!("/api/v1/w/{}/jobs", s.ws_id());
        let body = json!({
            "name": "nightly",
            "definition": {
                "tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}],
                "triggers": [{"kind": "cron", "expression": "0 2 * * *", "time_zone": "UTC"}],
            },
        });
        let (status, job) = w.send(s, "POST", &jobs, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{job}");
        let job = job["id"].as_str().ok_or("no job id")?.to_owned();
        let (status, run) = w
            .send(s, "POST", &format!("{jobs}/{job}:run"), None)
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        let range = json!({"start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z"});
        let (status, started) = w
            .send(s, "POST", &format!("{jobs}/{job}:backfill"), Some(range))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let (status, list) = w
            .send(s, "GET", &format!("{jobs}/{job}/backfills"), None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{list}");
        made.push((
            job,
            run["id"].as_str().ok_or("no run id")?.to_owned(),
            list["items"][0]["id"]
                .as_str()
                .ok_or("no backfill id")?
                .to_owned(),
        ));
    }
    let [a, b] = <[(String, String, String); 2]>::try_from(made).map_err(|_| "two sides")?;
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let absent_job = JobId::from_uuid(Uuid::now_v7()).to_string();
    let absent_run = RunId::from_uuid(Uuid::now_v7()).to_string();
    let absent_backfill = BackfillId::from_uuid(Uuid::now_v7()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c) != Some(Class::Jobs) {
            continue;
        }
        tested += 1;
        let query = match entry.path {
            "/api/v1/w/{ws}/jobs/fires" => "?from=2027-01-01T00:00:00Z&to=2027-01-03T00:00:00Z",
            "/api/v1/w/{ws}/jobs/fires/preview" => "?expression=0%202%20*%20*%20*&time_zone=UTC",
            "/api/v1/w/{ws}/runs/tasks" => "?runs={run}",
            "/api/v1/w/{ws}/runs/{run}/logs" => "?task=load",
            "/api/v1/w/{ws}/runs/{run}/tasks/{task_key}/output" => "?rows=false",
            _ => "",
        };
        let by_id = ["{job}", "{run}", "{backfill}"]
            .iter()
            .any(|param| entry.path.contains(param));
        for ((me, other), (mine, theirs)) in w.pairs().into_iter().zip([(&a, &b), (&b, &a)]) {
            let at = |ws: &str, job: &str, run: &str, backfill: &str| {
                let path = entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{job}", job)
                    .replace("{run}", run)
                    .replace("{task_key}", "load")
                    .replace("{backfill}", backfill);
                format!("{path}{}", query.replace("{run}", run))
            };
            let uri = at(&me.ws_id(), &mine.0, &mine.1, &mine.2);
            let (status, own) = w.send(me, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri}: {own}");
            assert!(leaks(&own, other).is_empty(), "GET {uri}: {own}");
            if entry.path.ends_with("/logs") {
                assert!(
                    own.to_string().contains(&me.ws.to_string()),
                    "GET {uri}: {own}"
                );
            }
            assert!(!own.to_string().contains(&theirs.0), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.1), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.2), "GET {uri}: {own}");
            let mut absent = vec![(
                at(&other.ws_id(), &theirs.0, &theirs.1, &theirs.2),
                at(&absent_ws, &absent_job, &absent_run, &absent_backfill),
            )];
            if by_id {
                absent.push((
                    at(&me.ws_id(), &theirs.0, &theirs.1, &theirs.2),
                    at(&me.ws_id(), &absent_job, &absent_run, &absent_backfill),
                ));
            }
            if entry.path.ends_with("/runs/tasks") {
                // A run asked for in the query is left out, as one that does not exist is.
                let uri = at(&me.ws_id(), &theirs.0, &theirs.1, &theirs.2);
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::OK, "GET {uri}: {answer}");
                assert_eq!(answer, json!({"items": []}), "GET {uri}");
            }
            for (their_uri, none_uri) in absent {
                let (status, answer) = w.send(me, "GET", &their_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {their_uri}: {answer}");
                assert!(
                    leaks(&answer, other).is_empty(),
                    "GET {their_uri}: {answer}"
                );
                let (status, none) = w.send(me, "GET", &none_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {none_uri}: {none}");
            }
        }
    }
    assert_eq!(
        tested, 14,
        "the job, run, log, output and backfill GETs served"
    );
    Ok(())
}
