// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/runs/{run}/logs`: the log of one attempt, as a page of lines or as a stream that follows it.
//!
//! An **offset** is the byte after a line's newline, so `after`, `Last-Event-ID` and a line's own offset are one value and
//! the next line starts there. A line is sent only once its newline is stored; what is left without one when the
//! attempt is final is the last line.
//!
//! **One look serves all.** The streams of one copy that follow the same log share one look at it (the attempt's state,
//! then the store's listing) every [`LOOK_EVERY`]. The state is read before the listing: a runner stores the last lines
//! before it ends the attempt, so the listing after a final state has them all.
//!
//! **A stream is bounded**: [`FollowLimits`], [`IDLE`], [`MAX_AGE`], and [`RunLogs::stop`] when the copy stops, which
//! ends it without an `end` event, so the reader reconnects to another copy. Whether the caller may read the run is
//! checked when it is opened, so [`MAX_AGE`] is also how long a right that was taken away lasts.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::{self, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error,
};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, RunId};
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use uuid::Uuid;

use crate::api::{LogLine, LogPage};
use crate::dbt_results::{GET_TASK_DBT_RESULTS, mount_dbt_results};
use crate::jobs::{Jobs, WORKSPACE_USE, bad_field, internal, signed_in, sql_error, workspace_of};
use crate::model::AttemptState;
use crate::output::{GET_TASK_OUTPUT, mount_output};
use crate::scheduler::{AttemptKey, Holder};
use crate::task_log::{Chunk, LogKey, LogStore, LogStoreError};

/// The error class of a request that names no task.
pub const KRISHIV_JOB_LOG_TASK_REQUIRED: &str = "KRISHIV_JOB_LOG_TASK_REQUIRED";
/// The error class of a request for an attempt the run does not have.
pub const KRISHIV_JOB_ATTEMPT_NOT_FOUND: &str = "KRISHIV_JOB_ATTEMPT_NOT_FOUND";

/// The time between two looks at a followed log.
pub const LOOK_EVERY: Duration = Duration::from_secs(2);
/// A stream with nothing to send says so after this long; a store that hangs can add [`STORE_WITHIN`] twice.
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// A stream without a new line ends after this long.
pub const IDLE: Duration = Duration::from_mins(10);
/// A stream ends after this long.
pub const MAX_AGE: Duration = Duration::from_hours(1);
/// The longest a look at a log, or the read of one chunk, takes; then it has failed.
pub const STORE_WITHIN: Duration = Duration::from_secs(10);
/// The most lines of one page.
const PAGE_LINES: usize = 1000;
/// A page or an event block takes no further line past this many bytes.
const PAGE_BYTES: usize = 1 << 20;
/// [`PAGE_BYTES`] of one block of events.
const BLOCK_BYTES: usize = 1 << 16;
/// `Retry-After` of a refused stream, in seconds.
const RETRY_AFTER: u32 = 10;

/// `GET /api/v1/w/{ws}/runs/{run}/logs`.
pub static GET_RUN_LOGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}/logs",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[
    QueryParam::optional("task", "The task's key. Needed: a run has one log for each attempt."),
    QueryParam::optional("repair_pass", "The repair pass; the newest that fits without it."),
    QueryParam::optional("attempt", "The attempt in the pass; the newest that fits without it."),
    QueryParam::optional("after", "The offset to read from: `0`, a line's `offset` or a page's `next_after`."),
    QueryParam::optional("follow", "`true` answers `text/event-stream` and goes on until the attempt has ended."),
])
.doc(Doc {
    operation_id: "get_run_logs",
    summary: "The log of one task attempt, as a page of lines. With `follow=true` it is a stream of server-sent \
              events: `line` (its id is the line's offset, and `Last-Event-ID` resumes there) and a last `end` with \
              the reason `final`, `idle` or `max_age` and, after `final`, the retry that follows.",
    request: None,
    answers: &[Answer::json(200, "Lines of the log.", schema::<LogPage>)],
});

/// Every route of this module.
#[must_use]
pub fn log_entries() -> Vec<&'static RouteEntry> {
    vec![&GET_RUN_LOGS, &GET_TASK_OUTPUT, &GET_TASK_DBT_RESULTS]
}

/// How many streams a copy serves at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowLimits {
    /// Of one person.
    pub per_person: usize,
    /// Of everyone.
    pub per_copy: usize,
}

impl Default for FollowLimits {
    fn default() -> Self {
        Self {
            per_person: 4,
            per_copy: 200,
        }
    }
}

/// The log route's state: the logs' store, and the streams this copy serves.
#[derive(Clone)]
pub struct RunLogs(Arc<Inner>);

struct Inner {
    jobs: Jobs,
    store: Option<Arc<dyn LogStore>>,
    limits: FollowLimits,
    open: Mutex<HashMap<(Uuid, Uuid), usize>>,
    files: Mutex<HashMap<LogKey, Weak<File>>>,
    stopped: watch::Sender<bool>,
}

impl fmt::Debug for RunLogs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunLogs")
            .field("limits", &self.0.limits)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The route's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogsQuery {
    task: Option<String>,
    pub(crate) repair_pass: Option<u32>,
    pub(crate) attempt: Option<u32>,
    after: Option<u64>,
    #[serde(default)]
    follow: bool,
}

impl LogsQuery {
    /// A query that names only an attempt.
    pub(crate) fn of_attempt(repair_pass: Option<u32>, attempt: Option<u32>) -> Self {
        Self {
            repair_pass,
            attempt,
            ..Self::default()
        }
    }
}

/// What the database says about an attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct State {
    /// The attempt is final.
    ended: bool,
    /// The retry that follows it.
    next: Option<(u32, u32)>,
}

/// One look at a log.
#[derive(Debug, Clone)]
struct Look {
    at: Instant,
    state: State,
    chunks: Arc<[Chunk]>,
}

/// A log some streams of this copy follow.
#[derive(Debug, Default)]
struct File(tokio::sync::Mutex<Option<Look>>);

/// A stream's place among the ones that are open; free again when it is dropped.
struct Seat {
    inner: Arc<Inner>,
    who: (Uuid, Uuid),
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut open = lock(&self.inner.open);
        if let Some(n) = open.get_mut(&self.who) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                open.remove(&self.who);
            }
        }
    }
}

/// How far a reader is in a log.
#[derive(Debug, Default)]
struct Place {
    /// The offset of the next line's first byte.
    at: u64,
    /// Stored bytes that were read; the ones before `used` were given out.
    held: Vec<u8>,
    used: usize,
}

impl Place {
    fn new(at: u64) -> Self {
        Self {
            at,
            ..Self::default()
        }
    }

    /// The offset after the last byte that was read.
    fn end(&self) -> u64 {
        self.at.saturating_add(count(self.held.len() - self.used))
    }

    fn unread(&self, chunks: &[Chunk]) -> Option<Chunk> {
        let end = self.end();
        chunks
            .iter()
            .find(|c| c.start.saturating_add(c.size) > end)
            .copied()
    }

    /// Reads the next chunk; `false` when there is none. Where a chunk is gone, the log goes on at the next one.
    async fn fill(
        &mut self,
        store: &dyn LogStore,
        key: &LogKey,
        chunks: &[Chunk],
    ) -> Result<bool, LogStoreError> {
        let Some(chunk) = self.unread(chunks) else {
            return Ok(false);
        };
        let mut body = timeout(STORE_WITHIN, store.read(key, chunk.start))
            .await
            .map_err(|_| LogStoreError("the read of a chunk took too long".into()))??;
        self.held.drain(..self.used);
        self.used = 0;
        match self.end().checked_sub(chunk.start) {
            Some(known) => {
                let known = usize::try_from(known).unwrap_or(usize::MAX);
                body.drain(..known.min(body.len()));
            }
            None => {
                self.held.clear();
                self.at = chunk.start;
            }
        }
        if body.is_empty() {
            return Err(LogStoreError("a chunk is shorter than its listing".into()));
        }
        self.held.append(&mut body);
        Ok(true)
    }

    /// The next complete line, without its newline.
    fn line(&mut self) -> Option<LogLine> {
        let rest = self.held.get(self.used..)?;
        let end = rest.iter().position(|b| *b == b'\n')?;
        Some(self.take(end, 1))
    }

    /// What is left without a newline, when there is any.
    fn tail(&mut self) -> Option<LogLine> {
        let left = self.held.len() - self.used;
        (left > 0).then(|| self.take(left, 0))
    }

    fn take(&mut self, bytes: usize, newline: usize) -> LogLine {
        let end = self.used + bytes;
        let text = self.held.get(self.used..end).unwrap_or_default();
        let line = String::from_utf8_lossy(text).into_owned();
        self.used = end + newline;
        self.at = self.at.saturating_add(count(bytes + newline));
        LogLine {
            offset: self.at,
            line,
        }
    }

    /// Lines until `max_lines` or `max_bytes`, the tail included when the log has `ended`; empty at the end of what
    /// `chunks` have.
    async fn lines(
        &mut self,
        store: &dyn LogStore,
        key: &LogKey,
        look: &Look,
        (max_lines, max_bytes): (usize, usize),
    ) -> Result<Vec<LogLine>, LogStoreError> {
        let mut lines = Vec::new();
        let mut bytes = 0;
        while lines.len() < max_lines && bytes < max_bytes {
            let line = match self.line() {
                Some(line) => line,
                None => match self.fill(store, key, &look.chunks).await {
                    Ok(true) => continue,
                    Ok(false) => match look.state.ended.then(|| self.tail()).flatten() {
                        Some(line) => line,
                        None => break,
                    },
                    // The place is after the lines that were taken, so they are given out; the next call fails.
                    Err(_) if !lines.is_empty() => break,
                    Err(e) => return Err(e),
                },
            };
            bytes += line.line.len();
            lines.push(line);
        }
        Ok(lines)
    }
}

fn count(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

pub(crate) fn unavailable() -> ApiError {
    ApiError::new(ErrorCode::Unavailable, "The log cannot be read right now.")
        .with_hint("Retry later.")
}

pub(crate) fn log_store_error(_logged_by_the_store: LogStoreError) -> ApiError {
    unavailable().with_cause(Cause::new("the task logs' store failed"))
}

fn attempt_not_found(task: &str) -> ApiError {
    ApiError::not_found()
        .with_class(KRISHIV_JOB_ATTEMPT_NOT_FOUND, None)
        .with_cause(Cause::new("no such attempt of the task ").length_of(task))
}

/// `look`, for [`STORE_WITHIN`] at most. The wait for another stream's look counts, so streams that share a log do not
/// wait for one another's failures in turn.
async fn look_within(look: impl Future<Output = Result<Look, ApiError>>) -> Result<Look, ApiError> {
    timeout(STORE_WITHIN, look).await.unwrap_or_else(|_| {
        Err(unavailable().with_cause(Cause::new("a look at a task's log took too long")))
    })
}

/// `Last-Event-ID`, which a browser sends when it opens a dropped stream again.
fn last_event_id(headers: &HeaderMap) -> Result<Option<u64>, ApiError> {
    let Some(value) = headers.get("last-event-id") else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|text| text.parse().ok())
        .map(Some)
        .ok_or_else(|| bad_field("Last-Event-ID", "is not the id of a line"))
}

impl RunLogs {
    /// Over `jobs`; without a `store` the route answers `503`.
    #[must_use]
    pub fn new(jobs: Jobs, store: Option<Arc<dyn LogStore>>, limits: FollowLimits) -> Self {
        Self(Arc::new(Inner {
            jobs,
            store,
            limits,
            open: Mutex::default(),
            files: Mutex::default(),
            stopped: watch::Sender::new(false),
        }))
    }

    /// Ends every stream, now and later ones: a listener that drains waits for their bodies.
    pub fn stop(&self) {
        self.0.stopped.send_replace(true);
    }

    async fn get(
        &self,
        caller: Caller,
        ws: Uuid,
        run: &str,
        query: &LogsQuery,
        headers: &HeaderMap,
    ) -> Result<Response, ApiError> {
        let Some(task) = query.task.as_deref() else {
            return Err(
                bad_field("task", "is needed: a run has one log for each attempt")
                    .with_class(KRISHIV_JOB_LOG_TASK_REQUIRED, None),
            );
        };
        let after = match last_event_id(headers)? {
            Some(id) if query.follow => id,
            _ => query.after.unwrap_or(0),
        };
        let key = self.attempt(&caller, ws, run, task, query).await?;
        let store = self.0.store.clone().ok_or_else(|| {
            unavailable().with_cause(Cause::new("this deployment has no store for task logs"))
        })?;
        if query.follow {
            return self.follow(&caller, store, key, after).await;
        }
        let look = look_within(self.0.look(store.as_ref(), &key)).await?;
        let mut place = Place::new(after);
        let items = place
            .lines(store.as_ref(), &key, &look, (PAGE_LINES, PAGE_BYTES))
            .await
            .map_err(log_store_error)?;
        let left = place.used < place.held.len() || place.unread(&look.chunks).is_some();
        Ok(ApiJson(LogPage {
            items,
            next_after: place.at,
            repair_pass: key.attempt.repair_pass,
            attempt: key.attempt.attempt,
            ended: look.state.ended && !left,
        })
        .into_response())
    }

    pub(crate) fn jobs(&self) -> &Jobs {
        &self.0.jobs
    }

    pub(crate) fn store(&self) -> Option<Arc<dyn LogStore>> {
        self.0.store.clone()
    }

    /// The attempt the query names, when the caller may read the run.
    pub(crate) async fn attempt(
        &self,
        caller: &Caller,
        ws: Uuid,
        run: &str,
        task: &str,
        query: &LogsQuery,
    ) -> Result<LogKey, ApiError> {
        let jobs = &self.0.jobs;
        let mut tx = jobs
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        jobs.readable_run(&mut tx, caller, ws, run).await?;
        let run_id = run
            .parse::<RunId>()
            .map_err(|_| internal("a run that was read has no id"))?
            .as_uuid();
        // A key no definition can have is no attempt's, and a NUL in it is no text for the database.
        let found = if crate::definition::attempt_key_ok(task) {
            sqlx::query(
                "SELECT repair_pass, attempt FROM task_attempts \
                 WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 AND task_key = $4 \
                   AND ($5::bigint IS NULL OR repair_pass = $5) AND ($6::bigint IS NULL OR attempt = $6) \
                 ORDER BY repair_pass DESC, attempt DESC LIMIT 1",
            )
            .bind(caller.org_id)
            .bind(ws)
            .bind(run_id)
            .bind(task)
            .bind(query.repair_pass.map(i64::from))
            .bind(query.attempt.map(i64::from))
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql_error)?
        } else {
            None
        };
        tx.rollback().await.map_err(store_error)?;
        let (repair_pass, attempt) = found
            .as_ref()
            .map(pass_and_attempt)
            .transpose()?
            .ok_or_else(|| attempt_not_found(task))?;
        Ok(LogKey {
            holder: Holder {
                org_id: caller.org_id,
                workspace_id: ws,
            },
            attempt: AttemptKey {
                run_id,
                task_key: task.to_owned(),
                repair_pass,
                attempt,
            },
        })
    }

    async fn follow(
        &self,
        caller: &Caller,
        store: Arc<dyn LogStore>,
        key: LogKey,
        after: u64,
    ) -> Result<Response, ApiError> {
        let seat = self.seat(caller)?;
        let file = self.file(&key);
        let look = look_within(self.0.shared_look(&file, store.as_ref(), &key)).await?;
        let now = Instant::now();
        let follow = Follow {
            stopped: self.0.stopped.subscribe(),
            seat,
            store,
            file,
            key,
            place: Place::new(after),
            look,
            opened: now,
            last_line: now,
            last_sent: now,
            done: false,
        };
        let events = futures_util::stream::unfold(follow, |mut follow| async move {
            // A stop ends the stream at once, also while the store hangs.
            let mut stopped = follow.stopped.clone();
            let block = tokio::select! {
                biased;
                _ = stopped.wait_for(|stopped| *stopped) => None,
                block = follow.block() => block,
            }?;
            Some((Ok::<_, Infallible>(Bytes::from(block)), follow))
        });
        let mut response = Response::new(Body::from_stream(events));
        let headers = response.headers_mut();
        for (name, value) in [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-store"),
            // nginx holds an answer back until its buffer is full.
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        Ok(response)
    }

    fn seat(&self, caller: &Caller) -> Result<Seat, ApiError> {
        let who = (caller.org_id, caller.principal_id);
        let limits = self.0.limits;
        let mut open = lock(&self.0.open);
        let own = open.get(&who).copied().unwrap_or(0);
        let problem = if own >= limits.per_person {
            "You follow as many logs as one person can at once."
        } else if open.values().sum::<usize>() >= limits.per_copy {
            "The server follows as many logs as it can at once."
        } else {
            open.insert(who, own + 1);
            return Ok(Seat {
                inner: Arc::clone(&self.0),
                who,
            });
        };
        Err(ApiError::new(ErrorCode::RateLimited, problem)
            .with_hint("Read the log without `follow`, or close another one.")
            .with_retry_after(RETRY_AFTER))
    }

    fn file(&self, key: &LogKey) -> Arc<File> {
        let mut files = lock(&self.0.files);
        if let Some(file) = files.get(key).and_then(Weak::upgrade) {
            return file;
        }
        files.retain(|_, file| file.strong_count() > 0);
        let file = Arc::new(File::default());
        files.insert(key.clone(), Arc::downgrade(&file));
        file
    }
}

fn pass_and_attempt(row: &sqlx::postgres::PgRow) -> Result<(u32, u32), ApiError> {
    let number = |column: &str| {
        let n: i32 = row.try_get(column).map_err(sql_error)?;
        u32::try_from(n).map_err(|_| internal("an attempt has a negative number"))
    };
    Ok((number("repair_pass")?, number("attempt")?))
}

impl Inner {
    /// The attempt's state, then its chunks (see the module's documentation for the order).
    async fn look(&self, store: &dyn LogStore, key: &LogKey) -> Result<Look, ApiError> {
        let at = Instant::now();
        let state = self.state(key).await?;
        let chunks = store.chunks(key).await.map_err(log_store_error)?;
        Ok(Look {
            at,
            state,
            chunks: chunks.into(),
        })
    }

    /// The file's last look, or a new one when that is [`LOOK_EVERY`] old.
    async fn shared_look(
        &self,
        file: &File,
        store: &dyn LogStore,
        key: &LogKey,
    ) -> Result<Look, ApiError> {
        let mut last = file.0.lock().await;
        if let Some(look) = last.as_ref().filter(|l| l.at.elapsed() < LOOK_EVERY) {
            return Ok(look.clone());
        }
        let look = self.look(store, key).await?;
        *last = Some(look.clone());
        Ok(look)
    }

    async fn state(&self, key: &LogKey) -> Result<State, ApiError> {
        let (holder, attempt) = (key.holder, &key.attempt);
        let mut tx = self
            .jobs
            .store
            .workspace(holder.org_id, holder.workspace_id)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query(
            "SELECT repair_pass, attempt, state FROM task_attempts \
             WHERE org_id = $1 AND workspace_id = $2 AND run_id = $3 AND task_key = $4 AND repair_pass = $5 \
               AND attempt IN ($6, $6 + 1) ORDER BY attempt",
        )
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .bind(attempt.run_id)
        .bind(&attempt.task_key)
        .bind(i64::from(attempt.repair_pass))
        .bind(i64::from(attempt.attempt))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        // An attempt that is gone writes no more.
        let mut found = State {
            ended: true,
            next: None,
        };
        for row in &rows {
            let (repair_pass, number) = pass_and_attempt(row)?;
            if number == attempt.attempt {
                let text: String = row.try_get("state").map_err(sql_error)?;
                found.ended = AttemptState::parse(&text)
                    .ok_or_else(|| internal("an attempt has a state this release does not know"))?
                    .is_final();
            } else {
                found.next = Some((repair_pass, number));
            }
        }
        Ok(found)
    }
}

/// One open stream.
struct Follow {
    seat: Seat,
    store: Arc<dyn LogStore>,
    file: Arc<File>,
    key: LogKey,
    place: Place,
    look: Look,
    stopped: watch::Receiver<bool>,
    opened: Instant,
    last_line: Instant,
    last_sent: Instant,
    done: bool,
}

impl Follow {
    /// The next events, as they are sent; `None` at the end.
    async fn block(&mut self) -> Option<String> {
        if self.done {
            return None;
        }
        loop {
            let now = Instant::now();
            if now.duration_since(self.opened) >= MAX_AGE {
                return Some(self.end("max_age", None));
            }
            let limits = (usize::MAX, BLOCK_BYTES);
            let read = self
                .place
                .lines(self.store.as_ref(), &self.key, &self.look, limits)
                .await;
            // A store that fails is asked again at the next look; the stream stays where it is.
            let whole = read.is_ok();
            let lines = read.unwrap_or_default();
            if !lines.is_empty() {
                self.last_line = Instant::now();
                self.last_sent = self.last_line;
                return Some(line_events(&lines));
            }
            if whole && self.look.state.ended {
                return Some(self.end("final", self.look.state.next));
            }
            if now.duration_since(self.last_line) >= IDLE {
                return Some(self.end("idle", None));
            }
            if now.duration_since(self.last_sent) >= KEEP_ALIVE {
                self.last_sent = now;
                return Some(": keep-alive\n\n".to_owned());
            }
            // The next look of the file, so its streams wake together and share it.
            let next = (self.look.at + LOOK_EVERY).max(now);
            let next = if next == now { now + LOOK_EVERY } else { next };
            let wake = next.min(self.last_sent + KEEP_ALIVE);
            sleep_until(wake).await;
            // A look that fails leaves the last one.
            let look = self
                .seat
                .inner
                .shared_look(&self.file, self.store.as_ref(), &self.key);
            if let Ok(look) = look_within(look).await {
                self.look = look;
            }
        }
    }

    fn end(&mut self, reason: &str, next: Option<(u32, u32)>) -> String {
        self.done = true;
        let next = next.map(|(pass, attempt)| json!({"repair_pass": pass, "attempt": attempt}));
        let data = json!({"reason": reason, "next": next});
        format!("event: end\ndata: {data}\n\n")
    }
}

fn line_events(lines: &[LogLine]) -> String {
    let mut text = String::new();
    for LogLine { offset, line } in lines {
        // A carriage return ends a line of an event stream too; a JSON line has none outside of its strings, where it
        // is escaped.
        let line = line.replace('\r', " ");
        // Writing to a `String` does not fail.
        let _ = write!(text, "event: line\nid: {offset}\ndata: {line}\n\n");
    }
    text
}

/// Mounts the routes of [`log_entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_logs<S>(router: ApiRouter<S>, logs: &RunLogs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = mount_output(router, logs)?;
    let router = mount_dbt_results(router, logs)?;
    let logs = logs.clone();
    router.mount(
        &GET_RUN_LOGS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, run)): Path<(String, String)>,
              ApiQuery(query): ApiQuery<LogsQuery>,
              headers: HeaderMap| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            logs.get(caller, ws, &run, &query, &headers)
                .await
                .map_err(HttpError)
        },
    )
}
