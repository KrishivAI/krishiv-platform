// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The collector's loop: batches in order, retry with backoff on the same lines, skipped lines counted and
//! covered by the position, the final batch, a full buffer that loses nothing, and a restart that repeats nothing.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::reader::{Position, segment_path};
use krishiv_platform_collector::run::{
    Collector, IngestBatch, Post, PostError, READ_THROUGH_EVERY_US, RunError, Step,
};

/// The caller's clock in tests that do not move it.
const NOW: i64 = 1_764_800_000_000_000;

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
        "krishiv-collector-run-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d)?;
    Ok(Dir(d))
}

/// A v1 line with its own `seq`, so each line is distinct.
fn v1(seq: u64) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":{seq},"emitted_at_ms":1764800000000,"kind":"queued","query":{{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":null,"compute_id":"c1","trace_id":null,"tags":{{}},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}}}}"#
    )
}

fn append(prefix: &Path, generation: u64, lines: &[String]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(segment_path(prefix, generation))?;
    for l in lines {
        writeln!(f, "{l}")?;
    }
    Ok(())
}

/// Accepts or refuses posts from a script; records every batch it was sent.
#[derive(Debug, Default)]
struct Fake {
    sent: Vec<IngestBatch>,
    /// Answers for the next posts, front first; empty = accept.
    script: Vec<Option<PostError>>,
}

impl Post for Fake {
    fn post(&mut self, batch: &IngestBatch) -> Result<(), PostError> {
        self.sent.push(batch.clone());
        if self.script.is_empty() {
            return Ok(());
        }
        match self.script.remove(0) {
            None => Ok(()),
            Some(e) => Err(e),
        }
    }
}

fn unavailable() -> Option<PostError> {
    Some(PostError::Unavailable("connection refused".to_owned()))
}

fn seqs(batch: &IngestBatch) -> Vec<(u64, u64)> {
    batch
        .records
        .iter()
        .map(|l| (l.generation, l.line))
        .collect()
}

fn pos(generation: u64, line: u64) -> Position {
    Position { generation, line }
}

fn collector(d: &Dir, fake: Fake, capacity: u64, batch: usize) -> std::io::Result<Collector<Fake>> {
    let buffer = Buffer::open(d.0.join("collector.buffer"), capacity)?;
    Ok(Collector::new(d.0.join("events"), buffer, fake, batch))
}

#[test]
fn posts_in_batches_in_file_order_then_idles() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("order")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &(0..3).map(v1).collect::<Vec<_>>())?;
    append(&prefix, 2, &(3..5).map(v1).collect::<Vec<_>>())?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 2)?;
    assert_eq!(c.step(NOW)?, Step::Posted(2));
    assert_eq!(c.step(NOW)?, Step::Posted(2));
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.step(NOW)?, Step::Idle);
    let sent = &c.post_ref().sent;
    let all: Vec<_> = sent.iter().flat_map(seqs).collect();
    assert_eq!(all, vec![(1, 1), (1, 2), (1, 3), (2, 1), (2, 2)]);
    assert!(sent.iter().all(|b| !b.final_batch));
    assert_eq!(sent[2].through, pos(2, 2));
    assert_eq!(c.acked(), pos(2, 2));
    // A line written later is read on the next step.
    append(&prefix, 2, &[v1(5)])?;
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.acked(), pos(2, 3));
    Ok(())
}

#[test]
fn unavailable_backs_off_and_resends_the_same_lines() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("retry")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &(0..2).map(v1).collect::<Vec<_>>())?;
    let fake = Fake {
        script: vec![unavailable(), unavailable(), None, unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 1)?;
    assert_eq!(c.step(NOW)?, Step::Retry(Duration::from_secs(1)));
    assert_eq!(c.step(NOW)?, Step::Retry(Duration::from_secs(2)));
    assert_eq!(c.acked(), Position::default());
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    // An accepted post resets the delay.
    assert_eq!(c.step(NOW)?, Step::Retry(Duration::from_secs(1)));
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    let sent: Vec<_> = c.post_ref().sent.iter().map(seqs).collect();
    assert_eq!(
        sent,
        vec![
            vec![(1, 1)],
            vec![(1, 1)],
            vec![(1, 1)],
            vec![(1, 2)],
            vec![(1, 2)]
        ]
    );
    assert_eq!(c.acked(), pos(1, 2));
    Ok(())
}

#[test]
fn partial_and_invalid_lines_are_counted_and_passed_by_the_position()
-> Result<(), Box<dyn std::error::Error>> {
    let d = dir("skip")?;
    let prefix = d.0.join("events");
    append(
        &prefix,
        1,
        &[
            v1(0),
            r#"{"schema":"krishiv.event.v2","seq":1}"#.to_owned(),
            "not json".to_owned(),
            r#"{"schema":"krishiv.event.v1","kind":"queued"}"#.to_owned(),
        ],
    )?;
    let fake = Fake {
        script: vec![unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.step(NOW)?, Step::Retry(Duration::from_secs(1)));
    // A refused post counts nothing; the retry counts once.
    assert_eq!(c.counts().partial_lines, 0);
    assert_eq!(c.step(NOW)?, Step::Posted(4));
    let last = c.post_ref().sent.last().ok_or("no post")?;
    assert_eq!(seqs(last), vec![(1, 1)]);
    assert_eq!(last.through, pos(1, 4));
    assert_eq!(c.counts().partial_lines, 1);
    assert_eq!(c.counts().invalid_lines, 2);
    assert_eq!(c.acked(), pos(1, 4));
    Ok(())
}

#[test]
fn finish_posts_the_rest_with_final_on_the_last_batch() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("finish")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &(0..3).map(v1).collect::<Vec<_>>())?;
    let fake = Fake {
        script: vec![None, unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 2)?;
    assert_eq!(c.finish(NOW)?, Step::Posted(2));
    assert_eq!(c.finish(NOW)?, Step::Retry(Duration::from_secs(1)));
    assert_eq!(c.finish(NOW)?, Step::Finished);
    let sent = &c.post_ref().sent;
    assert_eq!(
        sent.iter().map(|b| b.final_batch).collect::<Vec<_>>(),
        vec![false, true, true]
    );
    assert_eq!(seqs(&sent[2]), vec![(1, 3)]);
    assert_eq!(c.acked(), pos(1, 3));
    Ok(())
}

#[test]
fn finish_with_nothing_left_posts_an_empty_final_batch() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("empty-final")?;
    let prefix = d.0.join("events");
    append(&prefix, 3, &[v1(0)])?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.finish(NOW)?, Step::Finished);
    let last = c.post_ref().sent.last().ok_or("no post")?;
    assert!(last.final_batch);
    assert!(last.records.is_empty());
    assert_eq!(last.through, pos(3, 1));
    Ok(())
}

#[test]
fn a_full_buffer_stops_reading_and_loses_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("full")?;
    let prefix = d.0.join("events");
    let lines: Vec<_> = (0..10).map(v1).collect();
    append(&prefix, 1, &lines)?;
    // Room for about three entries.
    let capacity = (lines[0].len() as u64 + 8) * 3;
    let mut c = collector(&d, Fake::default(), capacity, 4)?;
    let mut steps = 0;
    while c.step(NOW)? != Step::Idle {
        steps += 1;
        assert!(steps < 50, "the loop does not end");
    }
    assert!(c.counts().buffer_full >= 1);
    assert!(!c.is_buffer_full());
    assert!(c.post_ref().sent.iter().any(|b| b.buffer_full));
    assert!(c.post_ref().sent.last().is_some_and(|b| !b.buffer_full));
    let all: Vec<_> = c.post_ref().sent.iter().flat_map(seqs).collect();
    assert_eq!(all, (1..=10).map(|n| (1, n)).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn a_full_buffer_is_seen_while_ingest_is_away() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("full-away")?;
    let prefix = d.0.join("events");
    let lines: Vec<_> = (0..10).map(v1).collect();
    append(&prefix, 1, &lines)?;
    let capacity = (lines[0].len() as u64 + 8) * 3;
    let fake = Fake {
        script: vec![unavailable(), unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, capacity, 4)?;
    assert!(matches!(c.step(NOW)?, Step::Retry(_)));
    assert!(c.is_buffer_full());
    assert!(matches!(c.step(NOW)?, Step::Retry(_)));
    // Counted once per time it became full, not once per step.
    assert_eq!(c.counts().buffer_full, 1);
    Ok(())
}

#[test]
fn a_restart_resumes_after_the_buffered_lines() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("restart")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &(0..4).map(v1).collect::<Vec<_>>())?;
    let fake = Fake {
        script: vec![None, unavailable()],
        ..Fake::default()
    };
    {
        let mut c = collector(&d, fake, DEFAULT_CAPACITY, 2)?;
        assert_eq!(c.step(NOW)?, Step::Posted(2));
        assert!(matches!(c.step(NOW)?, Step::Retry(_)));
    }
    append(&prefix, 1, &[v1(4)])?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.step(NOW)?, Step::Posted(3));
    let all: Vec<_> = c.post_ref().sent.iter().flat_map(seqs).collect();
    assert_eq!(all, vec![(1, 3), (1, 4), (1, 5)]);
    Ok(())
}

#[test]
fn a_refused_batch_stops_the_loop_and_keeps_the_lines() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("refused")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &[v1(0)])?;
    let fake = Fake {
        script: vec![Some(PostError::Refused("403".to_owned()))],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 10)?;
    assert!(matches!(
        c.step(NOW),
        Err(RunError::Refused(PostError::Refused(_)))
    ));
    assert_eq!(c.acked(), Position::default());
    Ok(())
}

#[test]
fn the_batch_body_names_final() -> Result<(), Box<dyn std::error::Error>> {
    let batch = IngestBatch {
        records: Vec::new(),
        through: pos(2, 7),
        final_batch: true,
        read_through: None,
        lost: None,
        buffer_full: false,
    };
    let json = serde_json::to_value(&batch)?;
    assert_eq!(
        json,
        serde_json::json!({"records": [], "through": {"generation": 2, "line": 7}, "final": true})
    );
    assert_eq!(serde_json::from_value::<IngestBatch>(json)?, batch);
    Ok(())
}

/// What each batch says beside its lines: how many lines, `read_through`, and the loss as (generation, segments).
type Said = Vec<(usize, Option<i64>, Option<(u64, u64)>)>;

fn said(c: &Collector<Fake>) -> Said {
    c.post_ref()
        .sent
        .iter()
        .map(|b| {
            let lost = b.lost.map(|l| (l.generation, l.segments));
            (b.records.len(), b.read_through, lost)
        })
        .collect()
}

#[test]
fn read_through_goes_with_the_batch_that_completes_the_read()
-> Result<(), Box<dyn std::error::Error>> {
    let d = dir("through")?;
    let prefix = d.0.join("events");
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 2)?;
    assert_eq!(c.step(NOW)?, Step::Idle, "no segment: nothing was read");
    append(&prefix, 1, &(0..3).map(v1).collect::<Vec<_>>())?;
    assert_eq!(c.step(NOW + 1)?, Step::Posted(2));
    // Lines written since do not move the mark of the read that this batch completes.
    append(&prefix, 1, &(3..6).map(v1).collect::<Vec<_>>())?;
    assert_eq!(c.step(NOW + 2)?, Step::Posted(2));
    assert_eq!(c.step(NOW + 3)?, Step::Posted(2));
    assert_eq!(
        said(&c),
        [
            (2, None, None),
            (2, Some(NOW + 1), None),
            (2, Some(NOW + 3), None)
        ]
    );
    Ok(())
}

#[test]
fn an_idle_member_is_read_through_once_a_minute() -> Result<(), Box<dyn std::error::Error>> {
    let d = dir("idle")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &[v1(0)])?;
    let fake = Fake {
        script: vec![None, unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    let due = NOW + READ_THROUGH_EVERY_US;
    assert_eq!(c.step(due - 1)?, Step::Idle);
    assert!(matches!(c.step(due)?, Step::Retry(_)));
    assert_eq!(
        c.step(due + 5)?,
        Step::Posted(0),
        "a failed post is not counted"
    );
    assert_eq!(c.step(due + 6)?, Step::Idle);
    assert_eq!(c.step(NOW)?, Step::Posted(0), "a clock that went back");
    let sent = &c.post_ref().sent;
    assert_eq!(
        sent[1..].iter().map(|b| b.read_through).collect::<Vec<_>>(),
        [Some(due), Some(due + 5), Some(NOW)]
    );
    assert!(
        sent.iter()
            .all(|b| b.through == pos(1, 1) && !b.final_batch)
    );
    Ok(())
}

#[test]
fn a_batch_ends_before_a_loss_and_the_next_one_names_it() -> Result<(), Box<dyn std::error::Error>>
{
    let d = dir("loss")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &[v1(0), v1(1)])?;
    // The first line after the loss is not a record: the batch still names the loss.
    append(&prefix, 4, &["not an event".to_owned(), v1(2)])?;
    let fake = Fake {
        script: vec![None, unavailable()],
        ..Fake::default()
    };
    let mut c = collector(&d, fake, DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.step(NOW)?, Step::Posted(2));
    assert!(matches!(c.step(NOW)?, Step::Retry(_)));
    // A restart before the post was accepted: the buffer still knows.
    drop(c);
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.finish(NOW + 1)?, Step::Finished);
    assert_eq!(said(&c), [(1, Some(NOW + 1), Some((4, 2)))]);
    Ok(())
}

#[test]
fn a_loss_with_no_line_after_it_is_named_by_the_empty_batch()
-> Result<(), Box<dyn std::error::Error>> {
    let d = dir("open-loss")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &[v1(0)])?;
    append(&prefix, 3, &[])?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 10)?;
    // The line's own batch must not say that the file was read past a loss it does not name.
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.step(NOW)?, Step::Posted(0));
    append(&prefix, 3, &[v1(1)])?;
    assert_eq!(c.step(NOW + 1)?, Step::Posted(1));
    assert_eq!(
        said(&c),
        [
            (1, None, None),
            (0, Some(NOW), Some((3, 1))),
            (1, Some(NOW + 1), Some((3, 1)))
        ],
        "the line names it again, under the same generation"
    );
    // The same when the member stops: the last batch is the empty one.
    let d = dir("open-loss-final")?;
    let prefix = d.0.join("events");
    append(&prefix, 1, &[v1(0)])?;
    append(&prefix, 3, &[])?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 10)?;
    assert_eq!(c.finish(NOW)?, Step::Posted(1));
    assert_eq!(c.finish(NOW)?, Step::Finished);
    assert_eq!(said(&c), [(1, None, None), (0, Some(NOW), Some((3, 1)))]);
    Ok(())
}

#[test]
fn a_batch_stays_under_the_byte_limit_and_an_oversized_line_is_counted()
-> Result<(), Box<dyn std::error::Error>> {
    let d = dir("bytes")?;
    let prefix = d.0.join("events");
    let long = |seq, len| v1(seq).replace("p@x", &"x".repeat(len));
    append(
        &prefix,
        1,
        &[long(1, 600_000), long(2, 600_000), long(3, 1_100_000)],
    )?;
    let mut c = collector(&d, Fake::default(), DEFAULT_CAPACITY, 500)?;
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    assert_eq!(c.step(NOW)?, Step::Posted(1));
    let records: Vec<usize> = c.post_ref().sent.iter().map(|b| b.records.len()).collect();
    assert_eq!(records, [1, 1, 0]);
    assert_eq!(c.counts().invalid_lines, 1);
    Ok(())
}
