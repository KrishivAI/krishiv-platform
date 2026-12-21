// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one-machine collector task: it posts what the file holds, waits while idle, drains with `final: true` on
//! the stop, retries while ingest is away (also after the stop), ends on a refusal, and takes a dropped sender
//! for a stop.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::reader::{Position, segment_path};
use krishiv_platform_collector::run::{Collector, IngestBatch, Post, PostError, RunError};
use krishiv_platform_records::collect::{TaskError, run};
use tokio::sync::watch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const POLL: Duration = Duration::from_millis(10);
/// A task that should end does so well within this; past it the test fails rather than hangs.
const LIMIT: Duration = Duration::from_secs(10);

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn dir(name: &str) -> std::io::Result<Dir> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!(
        "krishiv-records-collect-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d)?;
    Ok(Dir(d))
}

fn v1(seq: u64) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":{seq},"emitted_at_ms":1764800000000,"kind":"queued","query":{{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":null,"compute_id":"c1","trace_id":null,"tags":{{}},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}}}}"#
    )
}

fn append(prefix: &Path, seqs: std::ops::Range<u64>) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(segment_path(prefix, 1))?; // the engine numbers segments from 1
    for s in seqs {
        writeln!(f, "{}", v1(s))?;
    }
    Ok(())
}

/// Shared with the test so it can watch the posts while the task runs.
#[derive(Debug, Clone, Default)]
struct Fake {
    sent: Arc<Mutex<Vec<IngestBatch>>>,
    /// Answers for the next posts, front first; empty = accept.
    script: Arc<Mutex<Vec<Option<PostError>>>>,
}

impl Fake {
    fn sent(&self) -> Vec<IngestBatch> {
        self.sent.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Post for Fake {
    fn post(&mut self, batch: &IngestBatch) -> Result<(), PostError> {
        if let Ok(mut s) = self.sent.lock() {
            s.push(batch.clone());
        }
        let Ok(mut script) = self.script.lock() else {
            return Ok(());
        };
        if script.is_empty() {
            return Ok(());
        }
        script.remove(0).map_or(Ok(()), Err)
    }
}

fn collector(d: &Dir, fake: Fake, batch_lines: usize) -> std::io::Result<Collector<Fake>> {
    let buffer = Buffer::open(d.0.join("buffer"), DEFAULT_CAPACITY)?;
    Ok(Collector::new(
        d.0.join("events"),
        buffer,
        fake,
        batch_lines,
    ))
}

fn record_count(sent: &[IngestBatch]) -> usize {
    sent.iter().map(|b| b.records.len()).sum()
}

/// Waits (up to 5 s) until `fake` has been sent `n` records.
async fn until_records(fake: &Fake, n: usize) -> TestResult {
    for _ in 0..500 {
        if record_count(&fake.sent()) >= n {
            return Ok(());
        }
        tokio::time::sleep(POLL).await;
    }
    Err(format!(
        "only {} records posted, wanted {n}",
        record_count(&fake.sent())
    )
    .into())
}

#[tokio::test]
async fn posts_while_running_then_drains_with_final_on_stop() -> TestResult {
    let d = dir("drain")?;
    let prefix = d.0.join("events");
    append(&prefix, 0..3)?;
    let fake = Fake::default();
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(run(collector(&d, fake.clone(), 2)?, POLL, rx));

    until_records(&fake, 3).await?;
    // Idle now; lines written after are read on a later poll, and the rest at the stop.
    append(&prefix, 3..4)?;
    until_records(&fake, 4).await?;
    append(&prefix, 4..5)?;
    tx.send(true)?;
    let done = tokio::time::timeout(LIMIT, task).await???;

    let sent = fake.sent();
    assert_eq!(record_count(&sent), 5, "{sent:?}");
    let last = sent.last().ok_or("no batch")?;
    assert!(last.final_batch, "the last batch is final: {last:?}");
    assert_eq!(
        sent.iter().filter(|b| b.final_batch).count(),
        1,
        "one final batch"
    );
    assert_eq!(
        done.acked(),
        Position {
            generation: 1,
            line: 5
        }
    );
    Ok(())
}

#[tokio::test]
async fn an_empty_member_sends_one_empty_final_batch() -> TestResult {
    let d = dir("empty")?;
    let fake = Fake::default();
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(run(collector(&d, fake.clone(), 2)?, POLL, rx));
    tokio::time::sleep(POLL * 3).await;
    assert!(fake.sent().is_empty(), "nothing to post while idle");
    tx.send(true)?;
    tokio::time::timeout(LIMIT, task).await???;

    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].final_batch && sent[0].records.is_empty());
    Ok(())
}

#[tokio::test]
async fn retries_after_the_stop_until_ingest_accepts() -> TestResult {
    let d = dir("retry")?;
    append(&d.0.join("events"), 0..2)?;
    let fake = Fake::default();
    if let Ok(mut s) = fake.script.lock() {
        s.push(Some(PostError::Unavailable("database away".to_owned())));
    }
    // Stopped before the first step: the first post fails, the backoff's 1 s passes, the same lines go again.
    let (tx, rx) = watch::channel(true);
    let done =
        tokio::time::timeout(LIMIT, run(collector(&d, fake.clone(), 10)?, POLL, rx)).await??;
    drop(tx);

    let sent = fake.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    // The retry read the file again first, a second later, and says so; the rest is the same batch.
    assert!(sent[0].read_through.is_some() && sent[0].read_through < sent[1].read_through);
    let first = IngestBatch {
        read_through: sent[1].read_through,
        ..sent[0].clone()
    };
    assert_eq!(first, sent[1], "the retry posts the same batch");
    assert!(sent[1].final_batch);
    assert_eq!(
        done.acked(),
        Position {
            generation: 1,
            line: 2
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_batch_ends_the_task() -> TestResult {
    let d = dir("refused")?;
    append(&d.0.join("events"), 0..2)?;
    let fake = Fake::default();
    if let Ok(mut s) = fake.script.lock() {
        s.push(Some(PostError::Refused("403".to_owned())));
    }
    let (_tx, rx) = watch::channel(false);
    let err = tokio::time::timeout(LIMIT, run(collector(&d, fake.clone(), 10)?, POLL, rx))
        .await?
        .err()
        .ok_or("the task went on after a refusal")?;
    assert!(
        matches!(err, TaskError::Run(RunError::Refused(_))),
        "{err:?}"
    );
    assert_eq!(fake.sent().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_dropped_sender_is_a_stop() -> TestResult {
    let d = dir("dropped")?;
    append(&d.0.join("events"), 0..1)?;
    let fake = Fake::default();
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(run(collector(&d, fake.clone(), 10)?, POLL, rx));
    until_records(&fake, 1).await?;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), task).await???;

    let sent = fake.sent();
    assert!(sent.last().is_some_and(|b| b.final_batch), "{sent:?}");
    Ok(())
}
