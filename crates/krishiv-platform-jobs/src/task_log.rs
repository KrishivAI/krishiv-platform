// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log of one attempt: JSON lines, stored as a row of create-only chunks.
//!
//! A chunk is named by the offset of its first byte in the log, so one listing gives the chunks' order and the log's
//! length, and no writer can change what another one stored. `TaskLog` is the writer. A copy that takes an attempt over
//! goes on at the end of what is stored.
//!
//! **The log never decides the task.** What cannot be stored is tried again at the next pass and is given up at the
//! attempt's end: no failure here fails the task, delays its lease or is written on the attempt.
//!
//! **The lines come before the end.** A runner calls `TaskLog::close` before it writes the attempt's final state, so
//! who reads a final attempt finds its last line, unless the store did not take it in [`CLOSE_WITHIN`].

use std::convert::Infallible;
use std::fmt;
use std::pin::{Pin, pin};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_sandbox_protocol::FileName;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

use crate::outcome::End;
use crate::scheduler::{AttemptKey, Holder};

/// The most bytes one chunk holds.
pub const CHUNK_BYTES: usize = 1 << 20;
/// The time between two passes of the writer: a line is stored at most this long after it was written.
pub const FLUSH_EVERY: Duration = Duration::from_secs(5);
/// The most bytes the log of one attempt holds, without the line that says that it was cut.
pub const LOG_BYTES: u64 = 1 << 30;
/// How long the last lines of an attempt may take.
pub const CLOSE_WITHIN: Duration = Duration::from_secs(5);
/// What the log says where it was cut.
pub(crate) const TOO_LARGE: &str = "the log reached its largest size; later lines are not stored";
/// The most bytes that wait for a store that does not answer; later lines are dropped and counted.
const WAITING_BYTES: usize = 8 * CHUNK_BYTES;
/// How often one pass moves behind chunks another copy wrote before it gives up.
const MOVES: u32 = 5;

/// The answer of a [`LogStore`].
pub type LogFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, LogStoreError>> + Send + 'a>>;

/// The store of the logs did not do what it was asked; after a write, the chunk may be there or not.
#[derive(Debug, thiserror::Error)]
#[error("the task log's store failed: {0}")]
pub struct LogStoreError(pub String);

/// Whose log it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LogKey {
    /// The workspace.
    pub holder: Holder,
    /// The attempt.
    pub attempt: AttemptKey,
}

/// A stored chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// The offset of its first byte in the log.
    pub start: u64,
    /// Its bytes.
    pub size: u64,
}

/// What a write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrote {
    /// The chunk is stored.
    Written,
    /// A chunk was there and is unchanged.
    Exists,
}

/// Where the logs lie.
pub trait LogStore: fmt::Debug + Send + Sync + 'static {
    /// The chunks of a log in the order of their starts; none when nothing was logged.
    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>>;

    /// The bytes of the chunk that starts at `start`.
    fn read<'a>(&'a self, key: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>>;

    /// Stores `body` as the chunk that starts at `start`, unless one is there.
    fn write<'a>(&'a self, key: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote>;

    /// Stores `body` as the attempt's output ([`crate::output`]), beside its log, unless one is there.
    fn write_output<'a>(&'a self, key: &'a LogKey, body: Vec<u8>) -> LogFuture<'a, Wrote>;

    /// The attempt's stored output; `None` when none is.
    fn read_output<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>>;

    /// The file the attempt's sandbox left under `name`; `None` when none is kept or it has more than `most` bytes.
    /// Only a file the sandbox manager recorded as kept counts: a write it gave up on can still land later.
    fn read_result<'a>(
        &'a self,
        _key: &'a LogKey,
        _name: &'a FileName,
        _most: u64,
    ) -> LogFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
}

/// The length of a log of these chunks.
#[must_use]
pub fn length(chunks: &[Chunk]) -> u64 {
    chunks.last().map_or(0, |c| c.start.saturating_add(c.size))
}

/// One line the platform writes.
#[derive(Debug, Default, Serialize)]
pub(crate) struct Line<'a> {
    /// `info` or `error`.
    pub(crate) level: &'static str,
    pub(crate) message: &'a str,
    /// The statement's place in the task, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) statement: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) query_id: Option<&'a str>,
    /// The statement as it was written: no parameter's value is in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sql: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error_class: Option<&'a str>,
    /// It says how the attempt ended. Output can still come behind it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) closing: bool,
}

#[derive(Serialize)]
struct Stamped<'a> {
    time: String,
    source: &'static str,
    #[serde(flatten)]
    line: &'a Line<'a>,
}

fn text(line: &Line<'_>) -> Vec<u8> {
    let stamped = Stamped {
        time: jiff::Timestamp::now().to_string(),
        source: "platform",
        line,
    };
    // Strings and a number: nothing in it can fail to serialize.
    let mut text = serde_json::to_vec(&stamped).unwrap_or_default();
    text.push(b'\n');
    text
}

/// A log's last line.
#[derive(Deserialize)]
struct LastLine {
    source: String,
    #[serde(default)]
    level: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    error_class: Option<String>,
    #[serde(default)]
    closing: bool,
    /// Of a line of a sandbox's output: the chunk of the newest closing line in front of it.
    #[serde(default)]
    closed_at: Option<u64>,
}

/// What the end of a log says about the line that is to close it.
enum Closed {
    /// An earlier writer closed it with the same line.
    Same,
    /// An earlier writer closed it with another outcome, and nothing is behind that.
    Other,
    /// The newest closing line is in this chunk, with output behind it.
    At(u64),
    /// Its last line does not tell.
    Open,
}

impl LastLine {
    /// Whether the platform wrote it and it says what `line` says.
    fn says(&self, line: &Line<'_>) -> bool {
        self.source == "platform"
            && self.level == line.level
            && self.message == line.message
            && self.error_class.as_deref() == line.error_class
    }
}

/// The lines that are not known to be stored.
#[derive(Default)]
struct Waiting {
    bytes: Vec<u8>,
    dropped: u64,
    /// The log reached [`LOG_BYTES`], or says that it was cut: it takes no more lines.
    full: bool,
}

/// The writer of one attempt's log; without a store it takes the lines and keeps none.
pub(crate) struct TaskLog<'a> {
    store: Option<&'a dyn LogStore>,
    key: LogKey,
    waiting: Mutex<Waiting>,
    /// A chunk's worth of lines waits.
    enough: Notify,
    /// The log's end; `None` until the store was asked. A pass that is dropped in a write leaves it before that chunk.
    end: tokio::sync::Mutex<Option<u64>>,
}

impl<'a> TaskLog<'a> {
    pub(crate) fn new(store: Option<&'a dyn LogStore>, key: LogKey) -> Self {
        Self {
            store,
            key,
            waiting: Mutex::default(),
            enough: Notify::new(),
            end: tokio::sync::Mutex::new(None),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a line; it is stored by a later pass.
    pub(crate) fn line(&self, line: &Line<'_>) {
        if self.store.is_none() {
            return;
        }
        let text = text(line);
        let mut waiting = self.waiting();
        if waiting.full {
            return;
        }
        if waiting.bytes.len() + text.len() > WAITING_BYTES {
            waiting.dropped += 1;
            return;
        }
        if waiting.dropped > 0 {
            let message = format!("{} lines were not stored", waiting.dropped);
            waiting.dropped = 0;
            waiting.bytes.extend(self::text(&Line {
                level: "error",
                message: &message,
                ..Line::default()
            }));
        }
        waiting.bytes.extend(text);
        if waiting.bytes.len() >= CHUNK_BYTES {
            self.enough.notify_one();
        }
    }

    /// `work` to its end, the lines it writes stored meanwhile.
    pub(crate) async fn beside<T>(&self, work: impl Future<Output = T>) -> T {
        if self.store.is_none() {
            return work.await;
        }
        let (mut work, mut passes) = (pin!(work), pin!(self.passes()));
        tokio::select! {
            biased;
            done = &mut work => done,
            never = &mut passes => match never {},
        }
    }

    async fn passes(&self) -> Infallible {
        loop {
            tokio::select! {
                () = sleep(FLUSH_EVERY) => {}
                () = self.enough.notified() => {}
            }
            // What was not stored waits for the next pass.
            let _ = self.store_waiting().await;
        }
    }

    /// Writes how the attempt ends and stores what waits, for no longer than `within`.
    ///
    /// A runner that ended between this and the attempt's final state leaves the line behind, and the next runner comes
    /// here again: a line that says the same is not written twice, and another outcome goes behind it, so the last
    /// line is the one that counts.
    ///
    /// The output of a sandbox can come behind the line of the earlier runner. With `again`, for a runner that took the
    /// attempt over, the newest closing line counts then, however much output is behind it. The search for it has half of
    /// the time that is left: when it fails or takes longer, the line is written, if need be a second time.
    pub(crate) async fn close(&self, end: &End, again: bool, within: Duration) {
        let (level, message, class) = match end {
            End::Succeeded => ("info", "the task succeeded", None),
            End::Cancelled => ("info", "the task was cancelled", None),
            End::Failed(f) | End::TimedOut(f) | End::Lost(f) => {
                ("error", f.message.as_str(), Some(f.class.as_str()))
            }
        };
        let line = Line {
            level,
            message,
            error_class: class,
            closing: true,
            ..Line::default()
        };
        let within = within.min(CLOSE_WITHIN);
        let until = Instant::now() + within;
        let all = async {
            let closed = self.closed_with(&line).await?;
            let search = until.saturating_duration_since(Instant::now()) / 2;
            let closed = match closed {
                Closed::Same => true,
                Closed::At(start) if again => found(search, self.closed_in(start, &line)).await,
                Closed::Open if again => found(search, self.closed_before(&line)).await,
                _ => false,
            };
            if !closed {
                self.line(&line);
                self.store_waiting().await?;
            }
            Ok::<_, LogStoreError>(())
        };
        let _ = timeout(within, all).await;
    }

    /// How the log ends, for a writer that closes it with `line`. A writer that has lines of its own does not ask.
    async fn closed_with(&self, line: &Line<'_>) -> Result<Closed, LogStoreError> {
        let Some(store) = self.store else {
            return Ok(Closed::Other);
        };
        let mut end = self.end.lock().await;
        if !self.waiting().bytes.is_empty() {
            return Ok(Closed::Other);
        }
        if end.is_some() {
            return Ok(Closed::Open);
        }
        let (at, last) = self.find_end(store).await?;
        *end = Some(at);
        Ok(match last {
            Some(last) if last.says(line) => Closed::Same,
            Some(last) if last.source == "platform" && last.closing => Closed::Other,
            Some(LastLine {
                closed_at: Some(start),
                ..
            }) => Closed::At(start),
            _ => Closed::Open,
        })
    }

    /// Whether the newest closing line says what `line` says, with output behind it, for a log whose last line does not
    /// tell where that one is.
    async fn closed_before(&self, line: &Line<'_>) -> Result<bool, LogStoreError> {
        let Some(store) = self.store else {
            return Ok(false);
        };
        match crate::sandbox_output::end_of(store, &self.key)
            .await?
            .closed_at
        {
            Some(start) => self.closed_in(start, line).await,
            None => Ok(false),
        }
    }

    /// Whether the last closing line of the chunk at `start` says what `line` says.
    async fn closed_in(&self, start: u64, line: &Line<'_>) -> Result<bool, LogStoreError> {
        let Some(store) = self.store else {
            return Ok(false);
        };
        let body = store.read(&self.key, start).await?;
        let closing = body.rsplit(|byte| *byte == b'\n').find_map(|stored| {
            let stored = serde_json::from_slice::<LastLine>(stored).ok()?;
            (stored.source == "platform" && stored.closing).then_some(stored)
        });
        Ok(closing.is_some_and(|closing| closing.says(line)))
    }

    /// The end of what is stored, and its last line when that can be read. A log that says that it was cut takes no
    /// more lines, whoever cut it.
    async fn find_end(
        &self,
        store: &dyn LogStore,
    ) -> Result<(u64, Option<LastLine>), LogStoreError> {
        let chunks = store.chunks(&self.key).await?;
        let Some(chunk) = chunks.last() else {
            return Ok((0, None));
        };
        let body = store.read(&self.key, chunk.start).await?;
        let body = body.strip_suffix(b"\n").unwrap_or(&body);
        let last = body.rsplit(|byte| *byte == b'\n').next();
        let last = last.and_then(|line| serde_json::from_slice::<LastLine>(line).ok());
        if let Some(last) = &last
            && last.source == "platform"
            && last.message == TOO_LARGE
        {
            let mut waiting = self.waiting();
            waiting.full = true;
            waiting.bytes.clear();
        }
        Ok((length(&chunks), last))
    }

    /// Stores what waits, chunk after chunk.
    async fn store_waiting(&self) -> Result<(), LogStoreError> {
        let Some(store) = self.store else {
            return Ok(());
        };
        let mut end = self.end.lock().await;
        let mut moves = 0;
        loop {
            if self.waiting().bytes.is_empty() {
                return Ok(());
            }
            let Some(at) = *end else {
                *end = Some(self.find_end(store).await?.0);
                continue;
            };
            let Some(body) = self.next_chunk(at) else {
                return Ok(());
            };
            let size = body.len();
            let stored = match store.write(&self.key, at, body).await? {
                Wrote::Written => size,
                // Either an earlier write of these lines whose answer did not arrive, or another copy's chunk.
                Wrote::Exists => {
                    let there = store.read(&self.key, at).await?;
                    if there.is_empty() || !self.waiting().bytes.starts_with(&there) {
                        moves += 1;
                        if moves > MOVES {
                            return Err(LogStoreError("another copy writes this log".to_owned()));
                        }
                        *end = None;
                        continue;
                    }
                    there.len()
                }
            };
            self.waiting().bytes.drain(..stored);
            *end = Some(at + stored as u64);
        }
    }

    /// The first chunk of what waits, for the offset `at`: whole lines, or a part of one that is longer than a chunk.
    /// `None` when the log takes no more.
    fn next_chunk(&self, at: u64) -> Option<Vec<u8>> {
        let mut waiting = self.waiting();
        let first = &waiting.bytes[..waiting.bytes.len().min(CHUNK_BYTES)];
        let cut = first
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(first.len(), |newline| newline + 1);
        if waiting.full || at + cut as u64 <= LOG_BYTES {
            return Some(waiting.bytes[..cut].to_vec());
        }
        waiting.full = true;
        waiting.bytes = if at < LOG_BYTES {
            text(&Line {
                level: "error",
                message: TOO_LARGE,
                ..Line::default()
            })
        } else {
            Vec::new()
        };
        (!waiting.bytes.is_empty()).then(|| waiting.bytes.clone())
    }
}

/// Whether `search` found the line in time. One that failed found nothing.
async fn found(
    within: Duration,
    search: impl Future<Output = Result<bool, LogStoreError>>,
) -> bool {
    matches!(timeout(within, search).await, Ok(Ok(true)))
}

#[cfg(test)]
pub(crate) mod tests;
