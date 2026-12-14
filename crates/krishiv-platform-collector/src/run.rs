// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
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
    /// Accepted lines that are not an engine event, or a v1 line that does not parse.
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

    /// Reads what the file holds into the buffer, then posts the oldest batch.
    ///
    /// # Errors
    /// [`RunError`] on a file error or a batch refused for good.
    pub fn step(&mut self) -> Result<Step, RunError> {
        self.fill()?;
        if self.buffer.is_empty() {
            return Ok(Step::Idle);
        }
        self.post_next(false)
    }

    /// The member stopped: reads the file to its end and posts everything left, the last batch with
    /// `final: true`. Call it again after a [`Step::Retry`] or a [`Step::Posted`] until [`Step::Finished`].
    ///
    /// # Errors
    /// [`RunError`] on a file error or a batch refused for good.
    pub fn finish(&mut self) -> Result<Step, RunError> {
        self.fill()?;
        let last = self.pending.is_empty()
            && !self.buffer.is_full()
            && self.buffer.len() <= self.batch_lines;
        self.post_next(last)
    }

    /// Pushes the pending lines, then reads until the file has no whole line left or the buffer is full.
    fn fill(&mut self) -> io::Result<()> {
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
            if short {
                return Ok(());
            }
        }
    }

    fn post_next(&mut self, final_batch: bool) -> Result<Step, RunError> {
        let lines = self.buffer.peek(self.batch_lines)?;
        let through = lines.last().map_or_else(
            || self.buffer.acked(),
            |l| Position {
                generation: l.generation,
                line: l.line,
            },
        );
        let mut partial = 0;
        let mut invalid = 0;
        let count = lines.len();
        let records = lines
            .into_iter()
            .filter(|l| match parse_line(&l.text) {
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
        };
        match self.post.post(&batch) {
            Ok(()) => {
                self.buffer.ack(count)?;
                self.backoff.succeeded();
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
