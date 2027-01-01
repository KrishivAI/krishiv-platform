// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The collector's loop: the event file is read into the buffer, the buffer's oldest lines are posted to records
//! ingest, and an accepted post removes them. When the member stops, [`Collector::finish`] reads the file to its
//! end and posts the rest with `final: true` on the last batch (an empty batch if nothing is left).
//!
//! The loop holds no clock and no runtime: each call does one step and says what to wait for, so `platformd`'s
//! task (one machine) and the sidecar (Kubernetes, cloud) drive it with their own sleeps, and tests drive it
//! directly. The post itself is a [`Post`]: the HTTP client in production, a fake in tests.
//!
//! **What a batch carries.** Every line of the file advances the position, but only `krishiv.event.v1` lines are
//! records: a line of a major this collector does not know (a "Partial" compute) or one that is not an engine
//! event at all is left out of [`IngestBatch::records`] and counted ([`Counts`]), never dropped silently. The
//! batch's [`IngestBatch::through`] is the id of its last line, kept or not, so ingest's position passes skipped
//! lines too. Records are posted as the engine wrote them; ingest parses them with the same [`crate::event`]
//! types, so the wire holds no second layout of the event.
//!
//! **What was read, and what was lost** (for the usage split). [`IngestBatch::read_through`] is the time a read of the
//! file to its end began; it goes with the first batch that reaches the last line of that read, or with an empty
//! batch, at most once in [`READ_THROUGH_EVERY_US`], while nothing is written. A batch ends before a loss, and the
//! next one names it ([`IngestBatch::lost`]). A loss with no line after it yet is named by the batches without a
//! line, so `read_through` never passes a loss that ingest does not know.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::buffer::Buffer;
use crate::event::{Parsed, parse_line};
use crate::reader::{Line, Position, Reader};
use crate::retry::Backoff;

/// The most lines in one post.
pub const DEFAULT_BATCH_LINES: usize = 500;

/// The most bytes of lines in one post, as they are on the wire. The route takes 1 MiB; the rest is the envelope's.
pub const MAX_BATCH_BYTES: usize = 1_000_000;

/// A line's size in the body, with its comma.
fn wire_len(line: &Line) -> usize {
    serde_json::to_vec(line).map_or(usize::MAX, |v| v.len().saturating_add(1))
}

/// The least time between two empty batches that only say how far the file was read: a minute, in microseconds.
pub const READ_THROUGH_EVERY_US: i64 = 60_000_000;

/// Segments of the event file that are gone before they were read whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loss {
    /// The first segment after the loss; names it when a batch is sent again.
    pub generation: u64,
    /// How many are gone.
    pub segments: u64,
}

/// The body of `POST /internal/compute/v1/records:ingest`. The member is the token's, never the body's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestBatch {
    /// The `krishiv.event.v1` lines, in file order, with their ids.
    pub records: Vec<Line>,
    /// The id of the last line this batch covers (kept or skipped); ingest's position moves to it.
    pub through: Position,
    /// The member's last batch: ingest sets `ingest_positions.final_at` in the same transaction.
    #[serde(rename = "final")]
    pub final_batch: bool,
    /// Everything the member wrote before this time (microseconds since the epoch, the collector's clock) is in
    /// this batch or an earlier one. Absent when the batch does not complete a read of the file to its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_through: Option<i64>,
    /// What was lost between the batch before this one and this one's first line (its end, when it has no line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost: Option<Loss>,
    /// The buffer is full and reading has stopped: the member shows `records_buffer_full`. It stays set while
    /// the backlog refills the buffer after each accepted batch; a batch without it clears the member.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buffer_full: bool,
}

/// Why a post was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum PostError {
    /// `platformd` is away or answered with a retryable status: back off and post the same lines again.
    #[error("records ingest is unavailable: {0}")]
    Unavailable(String),
    /// Ingest refused the batch for good (`403`: a record names another member; `400`): stop, a person looks.
    #[error("records ingest refused the batch: {0}")]
    Refused(String),
}

/// Sends one batch to records ingest.
pub trait Post {
    /// Posts `batch`; `Ok` means ingest accepted it (a repeat, dropped as a duplicate, is accepted too).
    ///
    /// # Errors
    /// [`PostError`] when the batch was not accepted.
    fn post(&mut self, batch: &IngestBatch) -> Result<(), PostError>;
}

/// Why the loop stopped.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The event file or the buffer file could not be read or written.
    #[error("collector file error: {0}")]
    Io(#[from] io::Error),
    /// Ingest refused a batch for good.
    #[error(transparent)]
    Refused(PostError),
}

/// What a step did, and what the caller waits for before the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A batch of this many lines was accepted; step again at once.
    Posted(usize),
    /// Nothing to post: step again after the poll interval.
    Idle,
    /// The post failed: step (or finish) again after this delay.
    Retry(Duration),
    /// The final batch was accepted; the collector is done.
    Finished,
}

/// What the collector has counted since it started (the caller exports them as metrics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Segments the engine removed before they were read whole.
    pub lost_segments: u64,
    /// Accepted lines of an engine event major this collector does not know (a "Partial" compute).
    pub partial_lines: u64,
    /// Accepted lines that are not an engine event, a v1 line that does not parse, or a line too long to post.
    pub invalid_lines: u64,
    /// Times the buffer became full and reading stopped (`krishiv_collector_buffer_full`).
    pub buffer_full: u64,
}

/// Reads one member's event file into its buffer and posts the buffer to records ingest.
#[derive(Debug)]
pub struct Collector<P> {
    reader: Reader,
    buffer: Buffer,
    post: P,
    backoff: Backoff,
    batch_lines: usize,
    /// Lines read that the full buffer did not take; pushed again before anything else is read.
    pending: Vec<Line>,
    /// The oldest read to the file's end that no accepted batch covers yet: its last line and the time it began.
    read_end: Option<(Position, i64)>,
    /// The time of the step whose batch last carried a `read_through`.
    told_at: Option<i64>,
    counts: Counts,
}

impl<P: Post> Collector<P> {
    /// A collector of `prefix`'s segments that resumes after the last line in `buffer` (its acked id when empty),
    /// posting at most `batch_lines` lines at a time (at least 1).
    #[must_use]
    pub fn new(prefix: PathBuf, buffer: Buffer, post: P, batch_lines: usize) -> Self {
        Self {
            reader: Reader::new(prefix, buffer.last()),
            buffer,
            post,
            backoff: Backoff::default(),
            batch_lines: batch_lines.max(1),
            pending: Vec::new(),
            read_end: None,
            told_at: None,
            counts: Counts::default(),
        }
    }

    /// The counts so far.
    #[must_use]
    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// The buffer is full and reading has stopped: the member shows `records_buffer_full`.
    #[must_use]
    pub fn is_buffer_full(&self) -> bool {
        self.buffer.is_full()
    }

    /// The id of the last line ingest accepted.
    #[must_use]
    pub fn acked(&self) -> Position {
        self.buffer.acked()
    }

    /// The post (for the caller's own state, and for tests).
    #[must_use]
    pub fn post_ref(&self) -> &P {
        &self.post
    }

    /// Reads what the file holds into the buffer, then posts the oldest batch. `now` is the caller's clock, in
    /// microseconds since the epoch.
    ///
    /// # Errors
    /// [`RunError`] on a file error or a batch refused for good.
    pub fn step(&mut self, now: i64) -> Result<Step, RunError> {
        self.fill(now)?;
        if self.buffer.is_empty() && !self.read_through_due(now) {
            return Ok(Step::Idle);
        }
        self.post_next(now, false)
    }

    /// The member stopped: reads the file to its end and posts everything left, the last batch with
    /// `final: true`. Call it again after a [`Step::Retry`] or a [`Step::Posted`] until [`Step::Finished`].
    /// `now` as for [`Collector::step`].
    ///
    /// # Errors
    /// [`RunError`] on a file error or a batch refused for good.
    pub fn finish(&mut self, now: i64) -> Result<Step, RunError> {
        self.fill(now)?;
        self.post_next(now, true)
    }

    /// An empty batch should say how far the file was read. A clock that went back does not hold it up.
    fn read_through_due(&self, now: i64) -> bool {
        self.read_end.is_some()
            && self
                .told_at
                .is_none_or(|told| now < told || now - told >= READ_THROUGH_EVERY_US)
    }

    /// Pushes the pending lines, then reads until the file has no whole line left or the buffer is full.
    fn fill(&mut self, now: i64) -> io::Result<()> {
        if !self.pending.is_empty() {
            let taken = self.buffer.push(&self.pending)?;
            self.pending.drain(..taken);
            if !self.pending.is_empty() {
                return Ok(());
            }
        }
        loop {
            let batch = self.reader.read(self.batch_lines)?;
            self.counts.lost_segments += batch.lost_segments;
            let short = batch.lines.len() < self.batch_lines;
            let was_full = self.buffer.is_full();
            let taken = self.buffer.push(&batch.lines)?;
            if taken < batch.lines.len() {
                if !was_full {
                    self.counts.buffer_full += 1;
                }
                self.pending = batch.lines;
                self.pending.drain(..taken);
                return Ok(());
            }
            if batch.at_end {
                // A read that ended at the same line is later news of it. One that ended further on waits, or a
                // member that writes faster than batches leave would move the mark forever.
                let last = self.buffer.last();
                if self.read_end.is_none_or(|(line, _)| line == last) {
                    self.read_end = Some((last, now));
                }
            }
            if short {
                return Ok(());
            }
        }
    }

    /// The oldest lines that go in one batch: up to the line and byte limits, and not past a loss. A line that is
    /// over the byte limit by itself goes alone and is left out of the records.
    fn next_lines(&self) -> io::Result<Vec<Line>> {
        let mut lines = self.buffer.peek(self.batch_lines)?;
        if let Some(loss) = lines.iter().skip(1).position(|l| l.lost_before > 0) {
            lines.truncate(loss + 1);
        }
        let mut bytes = 0_usize;
        let fit = lines.iter().take_while(|l| {
            bytes = bytes.saturating_add(wire_len(l));
            bytes <= MAX_BATCH_BYTES
        });
        let fit = fit.count().max(1);
        lines.truncate(fit);
        Ok(lines)
    }

    fn post_next(&mut self, now: i64, finishing: bool) -> Result<Step, RunError> {
        let lines = self.next_lines()?;
        // A loss after the last line read: only a batch without a line may name it, or read past it.
        let open_loss = self.reader.lost();
        let before_open_loss = !lines.is_empty() && open_loss > 0;
        let final_batch = finishing
            && self.pending.is_empty()
            && !self.buffer.is_full()
            && lines.len() == self.buffer.len()
            && !before_open_loss;
        // Taken before the lines that are not records are left out: one of those can be the first after a loss.
        let (generation, segments) = lines
            .first()
            .map_or((self.reader.last_position().generation, open_loss), |l| {
                (l.generation, l.lost_before)
            });
        let lost = (segments > 0).then_some(Loss {
            generation,
            segments,
        });
        let through = lines.last().map_or_else(
            || self.buffer.acked(),
            |l| Position {
                generation: l.generation,
                line: l.line,
            },
        );
        let read_through = self
            .read_end
            .filter(|(line, _)| *line <= through && !before_open_loss)
            .map(|(_, began)| began);
        let mut partial = 0;
        let mut invalid = 0;
        let count = lines.len();
        let records = lines
            .into_iter()
            .filter(|l| match parse_line(&l.text) {
                // No post can carry it: counted, and passed by the position.
                _ if wire_len(l) > MAX_BATCH_BYTES => {
                    invalid += 1;
                    false
                }
                Ok(Parsed::V1(_)) => true,
                Ok(Parsed::Partial { .. }) => {
                    partial += 1;
                    false
                }
                Err(_) => {
                    invalid += 1;
                    false
                }
            })
            .collect();
        let batch = IngestBatch {
            records,
            through,
            final_batch,
            read_through,
            lost,
            buffer_full: self.buffer.is_full(),
        };
        match self.post.post(&batch) {
            Ok(()) => {
                self.buffer.ack(count)?;
                self.backoff.succeeded();
                if read_through.is_some() {
                    self.read_end = None;
                    self.told_at = Some(now);
                }
                self.counts.partial_lines += partial;
                self.counts.invalid_lines += invalid;
                Ok(if final_batch {
                    Step::Finished
                } else {
                    Step::Posted(count)
                })
            }
            Err(PostError::Unavailable(_)) => Ok(Step::Retry(self.backoff.failed())),
            Err(e @ PostError::Refused(_)) => Err(RunError::Refused(e)),
        }
    }
}
