// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writer over a store in memory that fails, loses answers and is written by others.

use std::collections::BTreeMap;

use serde_json::Value;
use uuid::Uuid;

use super::*;
use crate::outcome::Failure;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Copy)]
enum Unread {
    Fails,
    Hangs,
}

#[derive(Debug, Default)]
pub(crate) struct Stored {
    pub(crate) chunks: BTreeMap<u64, Vec<u8>>,
    /// Stored before the test: a size without bytes.
    pub(crate) before: u64,
    /// The next calls that fail and do nothing.
    refuses: u32,
    /// The next writes that store and whose answer is lost.
    pub(crate) silent: u32,
    /// Written by another copy just before the next write.
    ahead: Vec<u8>,
    hangs: bool,
    /// How long a read takes.
    slow: Duration,
    /// The chunk at this start is not read: the store fails, or does not answer.
    unread: Option<(u64, Unread)>,
    lists: u32,
}

#[derive(Debug, Default)]
pub(crate) struct Memory(Mutex<Stored>);

impl Memory {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Stored> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call(&self) -> Result<MutexGuard<'_, Stored>, LogStoreError> {
        let mut stored = self.lock();
        if stored.refuses > 0 {
            stored.refuses -= 1;
            return Err(LogStoreError("refused".to_owned()));
        }
        Ok(stored)
    }

    fn starts(&self) -> Vec<u64> {
        self.lock().chunks.keys().copied().collect()
    }

    /// The `message` of every stored line.
    pub(crate) fn messages(&self) -> Result<Vec<String>, serde_json::Error> {
        self.lock()
            .chunks
            .values()
            .flatten()
            .copied()
            .collect::<Vec<u8>>()
            .split_inclusive(|b| *b == b'\n')
            .map(|line| {
                serde_json::from_slice::<Value>(line)
                    .map(|v| v["message"].as_str().unwrap_or_default().to_owned())
            })
            .collect()
    }
}

impl LogStore for Memory {
    fn write_output<'a>(&'a self, _: &'a LogKey, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Ok(Wrote::Exists) })
    }

    fn read_output<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }

    fn chunks<'a>(&'a self, _: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        Box::pin(async move {
            let mut stored = self.call()?;
            stored.lists += 1;
            let before = (stored.before > 0).then_some(Chunk {
                start: 0,
                size: stored.before,
            });
            let written = stored.chunks.iter().map(|(start, body)| Chunk {
                start: *start,
                size: body.len() as u64,
            });
            Ok(before.into_iter().chain(written).collect())
        })
    }

    fn read<'a>(&'a self, _: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let slow = self.lock().slow;
            sleep(slow).await;
            let unread = self.lock().unread;
            match unread.filter(|(at, _)| *at == start) {
                Some((_, Unread::Fails)) => return Err(LogStoreError("not read".to_owned())),
                Some((_, Unread::Hangs)) => std::future::pending::<()>().await,
                None => {}
            }
            Ok(self.call()?.chunks.get(&start).cloned().unwrap_or_default())
        })
    }

    fn write<'a>(&'a self, _: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async move {
            if self.lock().hangs {
                std::future::pending::<()>().await;
            }
            let mut stored = self.call()?;
            let ahead = std::mem::take(&mut stored.ahead);
            if !ahead.is_empty() {
                stored.chunks.insert(start, ahead);
            }
            if stored.chunks.contains_key(&start) {
                return Ok(Wrote::Exists);
            }
            stored.chunks.insert(start, body);
            if stored.silent > 0 {
                stored.silent -= 1;
                return Err(LogStoreError("no answer".to_owned()));
            }
            Ok(Wrote::Written)
        })
    }
}

fn log(store: &Memory) -> TaskLog<'_> {
    let key = LogKey {
        holder: Holder {
            org_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
        },
        attempt: AttemptKey {
            run_id: Uuid::from_u128(3),
            task_key: "a".to_owned(),
            repair_pass: 0,
            attempt: 1,
        },
    };
    TaskLog::new(Some(store), key)
}

fn info(message: &str) -> Line<'_> {
    Line {
        level: "info",
        message,
        ..Line::default()
    }
}

#[tokio::test(start_paused = true)]
async fn lines_are_stored_while_the_task_runs_and_the_last_ones_before_its_end() -> TestResult {
    let store = Memory::default();
    let log = log(&store);
    log.beside(async {
        log.line(&info("one"));
        sleep(FLUSH_EVERY * 3 / 2).await;
        assert_eq!(store.messages().ok(), Some(vec!["one".to_owned()]));
        log.line(&info("two"));
    })
    .await;
    let why = Failure {
        class: "DIVIDE_BY_ZERO".to_owned(),
        message: "why".to_owned(),
    };
    log.close(&End::Failed(why), false, CLOSE_WITHIN).await;
    assert_eq!(store.messages()?, ["one", "two", "why"]);
    // The second chunk is named by the length of the first; the log was listed once.
    let first = store.lock().chunks[&0].len() as u64;
    assert_eq!(store.starts(), [0, first]);
    assert_eq!(store.lock().lists, 1);
    let last: Value = serde_json::from_slice(
        store.lock().chunks[&first]
            .split(|b| *b == b'\n')
            .nth(1)
            .ok_or("no last line")?,
    )?;
    assert_eq!(last["level"], "error");
    assert_eq!(last["source"], "platform");
    assert_eq!(last["error_class"], "DIVIDE_BY_ZERO");
    assert!(last["time"].is_string() && last.get("sql").is_none());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_copy_that_takes_over_goes_on_at_the_end_and_steps_behind_the_other_chunk() -> TestResult
{
    let store = Memory::default();
    let first = log(&store);
    first.line(&info("one"));
    first.store_waiting().await?;
    let second = log(&store);
    second.line(&info("two"));
    // The first copy still writes when the second one does.
    store.lock().ahead = text(&info("late"));
    second.store_waiting().await?;
    assert_eq!(store.messages()?, ["one", "late", "two"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_answer_is_lost_is_not_stored_twice() -> TestResult {
    let store = Memory::default();
    let log = log(&store);
    log.line(&info("one"));
    store.lock().silent = 1;
    assert!(log.store_waiting().await.is_err());
    // More lines came since: only they are written.
    log.line(&info("two"));
    log.store_waiting().await?;
    assert_eq!(store.messages()?, ["one", "two"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_store_that_fails_or_hangs_costs_no_line_and_no_task() -> TestResult {
    let store = Memory::default();
    store.lock().refuses = 2;
    let kept = log(&store);
    let done = kept
        .beside(async {
            kept.line(&info("one"));
            sleep(FLUSH_EVERY * 7 / 2).await;
            7
        })
        .await;
    assert_eq!(done, 7);
    assert_eq!(store.messages()?, ["one"]);

    store.lock().hangs = true;
    let started = tokio::time::Instant::now();
    kept.close(&End::Succeeded, false, Duration::from_secs(60))
        .await;
    assert_eq!(started.elapsed(), CLOSE_WITHIN);
    assert_eq!(store.messages()?, ["one"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn chunks_end_at_a_line_and_a_longer_line_is_cut() -> TestResult {
    let store = Memory::default();
    let log = log(&store);
    let half = "x".repeat(CHUNK_BYTES * 2 / 3);
    log.line(&info(&half));
    log.line(&info(&half));
    log.line(&info(&"y".repeat(CHUNK_BYTES * 3 / 2)));
    log.store_waiting().await?;
    let sizes: Vec<usize> = store.lock().chunks.values().map(Vec::len).collect();
    assert_eq!(sizes.len(), 4, "{sizes:?}");
    assert!(sizes.iter().all(|s| *s <= CHUNK_BYTES), "{sizes:?}");
    assert_eq!(sizes[2], CHUNK_BYTES);
    assert_eq!(store.messages()?.len(), 3);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn lines_past_what_may_wait_are_counted_in_the_log() -> TestResult {
    let store = Memory::default();
    let log = log(&store);
    let long = "x".repeat(CHUNK_BYTES - 200);
    for _ in 0..10 {
        log.line(&info(&long));
    }
    log.store_waiting().await?;
    log.line(&info("after"));
    log.store_waiting().await?;
    let messages = store.messages()?;
    assert_eq!(messages.len(), 10);
    assert_eq!(messages[8..], ["2 lines were not stored", "after"]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_full_log_says_so_once() -> TestResult {
    let store = Memory::default();
    store.lock().before = LOG_BYTES - 10;
    let first = log(&store);
    first.line(&info("one"));
    first.store_waiting().await?;
    first.line(&info("two"));
    first.close(&End::Succeeded, false, CLOSE_WITHIN).await;
    // A copy that takes the attempt over finds it full.
    let second = log(&store);
    second.line(&info("three"));
    second.store_waiting().await?;
    assert_eq!(
        store.messages()?,
        ["the log reached its largest size; later lines are not stored"]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_closing_line_is_stored_once_and_another_outcome_goes_behind_it() -> TestResult {
    let store = Memory::default();
    for _ in 0..2 {
        log(&store)
            .close(&End::Succeeded, false, CLOSE_WITHIN)
            .await;
    }
    assert_eq!(store.messages()?, ["the task succeeded"]);
    let why = |class: &str| {
        End::Failed(Failure {
            class: class.to_owned(),
            message: "why".to_owned(),
        })
    };
    for class in ["A", "A", "B"] {
        log(&store).close(&why(class), false, CLOSE_WITHIN).await;
    }
    assert_eq!(store.messages()?, ["the task succeeded", "why", "why"]);
    // A writer with lines of its own closes behind them.
    let more = log(&store);
    more.line(&info("one"));
    more.close(&why("B"), false, CLOSE_WITHIN).await;
    assert_eq!(store.messages()?[3..], ["one", "why"]);
    Ok(())
}

/// Puts a line of the task behind what is stored.
async fn print(store: &Memory, text: &str, next: &str) -> TestResult {
    use krishiv_platform_sandbox_backend::{OutputLine, OutputPiece, OutputPlace};

    let key = log(store).key;
    let end = crate::sandbox_output::end_of(store, &key).await?;
    let piece = OutputPiece {
        lost: false,
        lines: vec![OutputLine {
            at: None,
            text: text.into(),
        }],
        next: OutputPlace(next.to_owned()),
    };
    let kept = crate::sandbox_output::append(store, &key, &end, &piece).await?;
    assert!(kept.is_some());
    Ok(())
}

/// The closing line of the earlier runner is in a chunk that the store does not give: the log is closed all the same.
#[tokio::test(start_paused = true)]
async fn a_log_whose_older_part_is_not_read_gets_its_closing_line() -> TestResult {
    for unread in [Unread::Fails, Unread::Hangs] {
        let store = Memory::default();
        log(&store)
            .close(&End::Succeeded, false, CLOSE_WITHIN)
            .await;
        print(&store, "late", "1").await?;
        store.lock().unread = Some((0, unread));
        let asked = Instant::now();
        log(&store).close(&End::Succeeded, true, CLOSE_WITHIN).await;
        assert!(asked.elapsed() < CLOSE_WITHIN);
        assert_eq!(
            store.messages()?,
            ["the task succeeded", "late", "the task succeeded"],
            "{unread:?}"
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_closing_line_with_late_output_behind_it_is_not_written_again() -> TestResult {
    let store = Memory::default();
    log(&store)
        .close(&End::Succeeded, false, CLOSE_WITHIN)
        .await;
    for n in 0..100 {
        // What the task prints is never taken for the platform's line.
        let text = r#"{"source":"platform","level":"info","message":"late","closing":true}"#;
        print(&store, text, &n.to_string()).await?;
    }
    let count = store.messages()?.len();
    // To read all of it would take longer than the log's end may.
    store.lock().slow = CLOSE_WITHIN / 10;
    log(&store).close(&End::Succeeded, true, CLOSE_WITHIN).await;
    assert_eq!(store.messages()?.len(), count);

    // Another outcome goes behind the output, and is the one that counts from then on.
    for end in [&End::Cancelled, &End::Cancelled] {
        log(&store).close(end, true, CLOSE_WITHIN).await;
    }
    assert_eq!(store.messages()?[count..], ["the task was cancelled"]);

    // The last line is the closing one: one read tells that, however slow the store is.
    store.lock().slow = CLOSE_WITHIN * 4 / 5;
    log(&store).close(&End::Succeeded, true, CLOSE_WITHIN).await;
    assert_eq!(
        store.messages()?[count..],
        ["the task was cancelled", "the task succeeded"]
    );
    Ok(())
}
