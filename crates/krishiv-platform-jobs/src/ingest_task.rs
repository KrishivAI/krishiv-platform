// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An `ingest` task: files of volumes, or tables of a registered database, into tables, one stream after another
//! ([`IngestRunner`]).
//!
//! A stream's next load is chosen from its issued loads and from the table's own history
//! ([`krishiv_platform_loads::next`]), so a load that was sent and never answered for is neither lost nor in the table
//! twice. The module that has the tables, the files and the computes is behind [`VolumeLoads`].
//!
//! **Decisions of this module** *(mine)*:
//! - A stream that fails does not stop the others. The task fails when one of its streams did.
//! - An issued load whose file has changed since is not sent again: the file's newest version is a new load, which
//!   replaces the table as the old one would have.
//! - A stream does not replace rows that no load of it wrote ([`TARGET_NOT_EMPTY`]).
//! - An `append` that finds an earlier run's load sent and not in the table sends that one first, over the same rows,
//!   and then goes on to the rows that are new since.
//! - A cancel or a timeout starts no further stream. The engine finishes the load it was already sent, in one commit
//!   or none, and the next run finds it in the table.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_loads::definition::{Mode, Source, Stream};
use krishiv_platform_loads::load::{Load, Position, Range, SourceKey};
use krishiv_platform_loads::next::{self, Step, Table, Why};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::ApiError;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::{Ended, Executor};
use crate::held::{Held, Stop};
use crate::ingest_loads::{self, FileVersion, Issued};
use crate::ingest_streams::{self, State};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::TaskKind;
use crate::outcome::{End, Failure};
use crate::reaper::Work;
use crate::sandbox_task::TASK_FAILED;
use crate::scheduler::Holder;
use crate::sql_task::{Left, Timing};

/// The table has rows that no load of the stream wrote, as far as its history says.
pub const TARGET_NOT_EMPTY: &str = "KRISHIV_INGEST_TARGET_NOT_EMPTY";

/// The stream's mode or cursor is not the one its table was loaded with.
pub const SETTINGS_CHANGED: &str = "KRISHIV_INGEST_SETTINGS_CHANGED";

/// The task stopped before the end of a load it had sent.
pub const OUTCOME_UNKNOWN: &str = "KRISHIV_LOAD_OUTCOME_UNKNOWN";

/// The file got a new version between the look and the load.
pub const FILE_CHANGED: &str = "KRISHIV_FILE_CHANGED";

/// How often a stream starts over because its file, its table or its issued loads changed under it.
const ROUNDS: u32 = 5;

/// How long a look that got no answer is asked for again.
const LOOK_FOR: Duration = Duration::from_secs(120);

/// What the streams of a task read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Files of the volume `catalog.schema.volume`.
    Volume(String),
    /// Tables of the registered database with this catalog name.
    Catalog(String),
}

impl Origin {
    /// What `source` names; `None` for a source that no task loads from yet.
    fn of(source: &Source) -> Option<Self> {
        match (&source.volume, &source.catalog) {
            (Some(volume), None) => Some(Self::Volume(volume.clone())),
            (None, Some(catalog)) => Some(Self::Catalog(catalog.clone())),
            _ => None,
        }
    }
}

/// A stream of a task, and as whom and where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamWork {
    /// The job's organization and workspace.
    pub holder: Holder,
    /// The run.
    pub run: Uuid,
    /// The principal it runs as.
    pub run_as: Uuid,
    /// The compute.
    pub compute: Uuid,
    /// What it reads from.
    pub from: Origin,
    /// The schema it writes to, `catalog.schema`.
    pub into: String,
    /// The stream.
    pub stream: Stream,
}

/// A stream's table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenTable {
    /// Its id.
    pub id: Uuid,
    /// Its history.
    pub history: Table,
    /// It surely has no row.
    pub empty: bool,
}

/// What the values of a cursor column are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKind {
    /// Whole numbers.
    Number,
    /// Points in time.
    Time,
    /// Dates with a time of day and no zone.
    LocalTime,
}

/// A stream's cursor column in the source, as it is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// What its values are.
    pub kind: CursorKind,
    /// Its highest value; `None` when no row has one.
    pub highest: Option<Position>,
}

/// A stream's source and table, as they are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// What the stream reads.
    pub source: SourceKey,
    /// The file's newest version; `None` for a table of a database.
    pub file: Option<FileVersion>,
    /// The cursor of an `append` stream.
    pub cursor: Option<Cursor>,
    /// The table; `None` when it has to be made.
    pub table: Option<SeenTable>,
}

/// A load to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// The id of its statement, new for each try.
    pub query_id: Uuid,
    /// The table it was issued for.
    pub table: Uuid,
    /// The file version it reads; `None` for a table of a database.
    pub file: Option<FileVersion>,
    /// What the values of its cursor are; `None` without a cursor.
    pub cursor: Option<CursorKind>,
    /// The key the table takes once.
    pub key: String,
    /// The rows it covers, and whether they take the place of all rows.
    pub range: Range,
}

/// The tables, the volumes' files, the registered databases and the computes, as an ingest task sees them.
///
/// Each call checks the rights of the run's principal. An error with a status below 500 is a refusal, which asking
/// again does not change.
pub trait VolumeLoads: Send + Sync + 'static {
    /// The stream's source and table now.
    fn look<'a>(&'a self, work: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>>;

    /// Makes the stream's empty table, with the columns of the source.
    fn make<'a>(
        &'a self,
        work: &'a StreamWork,
        file: Option<&'a FileVersion>,
    ) -> RunnerFuture<'a, Result<(), ApiError>>;

    /// Runs a load and answers its rows, when the engine says. A load that was sent goes on when the answer is not
    /// awaited to the end.
    fn send<'a>(
        &'a self,
        work: &'a StreamWork,
        order: &'a Order,
    ) -> RunnerFuture<'a, Result<Option<u64>, ApiError>>;
}

/// Runs `ingest` tasks.
pub struct IngestRunner {
    store: Store,
    loads: Arc<dyn VolumeLoads>,
    copy: Uuid,
    timing: Timing,
    metrics: Arc<Metrics>,
}

impl IngestRunner {
    /// The runner of this `copy` of the control plane.
    #[must_use]
    pub fn new(
        store: Store,
        loads: Arc<dyn VolumeLoads>,
        copy: Uuid,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            loads,
            copy,
            timing: Timing::default(),
            metrics,
        }
    }

    /// With other periods, for tests.
    #[must_use]
    pub const fn with_periods(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            store: &self.store,
            copy: self.copy,
            metrics: &self.metrics,
        }
    }
}

impl fmt::Debug for IngestRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestRunner")
            .field("copy", &self.copy)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl TaskRunner for IngestRunner {
    fn kind(&self) -> TaskKind {
        TaskKind::Ingest
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            let mut attempt = Attempt {
                runner: self,
                claim,
                held: Held::new(self.executor(), claim, self.timing),
                sent: None,
            };
            let left = match attempt.drive().await {
                Ok(never) => match never {},
                Err(Stop::End(end, _)) => attempt.end(&end).await,
                Err(Stop::Left(left)) => left,
            };
            match left {
                Left::Ended => {}
                Left::TakenOver | Left::NotRenewed => self.metrics.job_lease_lost(),
            }
        })
    }

    /// Nothing of an attempt needs an end from outside: what the engine still runs is one commit or none.
    fn stop<'a>(
        &'a self,
        _holder: &'a Holder,
        _work: &'a Work,
        _budget: Duration,
    ) -> RunnerFuture<'a, bool> {
        Box::pin(async { true })
    }
}

/// One attempt on this copy.
struct Attempt<'a> {
    runner: &'a IngestRunner,
    claim: &'a Claim,
    held: Held<'a>,
    /// The stream whose load is sent and has no end yet, with its query id.
    sent: Option<(String, Uuid)>,
}

/// Why a stream is over: the attempt has to stop, or the stream failed.
enum Broken {
    Stop(Stop),
    Failed(Failure),
}

impl From<Stop> for Broken {
    fn from(stop: Stop) -> Self {
        Self::Stop(stop)
    }
}

impl From<Failure> for Broken {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

impl Attempt<'_> {
    /// Runs the streams, until all are over or the attempt has to stop.
    async fn drive(&mut self) -> Result<Infallible, Stop> {
        let (runner, claim) = (self.runner, self.claim);
        let executor = runner.executor();
        let started = self.held.stored(|| executor.started(claim)).await?;
        self.held.hold(None).await?;
        if started.deleted {
            return Err(End::Cancelled.into());
        }
        self.held.deadline = started
            .timeout
            .map(|limit| started.asked + limit.saturating_sub(started.running_for));
        let Some((ingest, from)) = started
            .ingest
            .and_then(|i| Origin::of(&i.source).map(|from| (i, from)))
        else {
            return Err(End::Failed(failure(
                TASK_FAILED,
                "The task names no volume and no catalog; loads from a connection are not run yet.",
            ))
            .into());
        };
        let before = self
            .held
            .stored(|| ingest_streams::streams(&executor, claim))
            .await?;
        let mut failed: Vec<(String, Failure)> = Vec::new();
        let count = ingest.streams.len();
        for stream in ingest.streams {
            let name = stream.target().to_owned();
            match before.iter().find(|s| s.name == name).map(|s| &s.state) {
                Some(State::Succeeded { .. }) => continue,
                Some(State::Failed(failure)) => {
                    failed.push((name, failure.clone()));
                    continue;
                }
                Some(State::Running) | None => {}
            }
            let work = StreamWork {
                holder: claim.holder,
                run: claim.attempt.run_id,
                run_as: started.run_as,
                compute: claim.compute_id,
                from: from.clone(),
                into: ingest.into.clone(),
                stream,
            };
            match self.stream(&name, &work).await {
                Ok(()) => {}
                Err(Broken::Stop(stop)) => return Err(stop),
                Err(Broken::Failed(failure)) => {
                    self.failed(&name, &failure).await?;
                    failed.push((name, failure));
                }
            }
        }
        Err(match summary(&failed, count) {
            None => End::Succeeded,
            Some(failure) => End::Failed(failure),
        }
        .into())
    }

    /// Loads one stream.
    async fn stream(&mut self, name: &str, work: &StreamWork) -> Result<(), Broken> {
        // The rows of an earlier run's load that this one brought to its end, and its number if it had none.
        let mut before: Option<u64> = None;
        let mut empty: Option<u64> = None;
        for _ in 0..ROUNDS {
            let seen = self.look(work).await?;
            let Some(table) = &seen.table else {
                let made = self.runner.loads.make(work, seen.file.as_ref());
                match self.held.renewing(made).await? {
                    Err(e) if e.class() != Some(FILE_CHANGED) => return Err(refusal(&e).into()),
                    Ok(()) | Err(_) => continue,
                }
            };
            let Some(load) = self.choose(work, &seen, table, empty).await? else {
                continue;
            };
            let Some(load) = load else {
                // The run's own load is in the table, as an attempt before this one sent it, or nothing is new.
                return Ok(self.loaded(name, Uuid::now_v7(), before).await?);
            };
            let order = Order {
                query_id: Uuid::now_v7(),
                table: table.id,
                file: seen.file.clone(),
                cursor: seen.cursor.map(|cursor| cursor.kind),
                key: seen.source.write_key(load.number),
                range: load.range,
            };
            self.sending(name, order.query_id).await?;
            let sent = self.runner.loads.send(work, &order);
            match self.held.renewing(sent).await? {
                Ok(rows) => {
                    let all = match (before, rows) {
                        (Some(a), Some(b)) => Some(a.saturating_add(b)),
                        (a, b) => a.or(b),
                    };
                    if work.stream.mode == Mode::Full || load.run == work.run {
                        return Ok(self.loaded(name, order.query_id, all).await?);
                    }
                    before = all;
                    empty = (rows == Some(0)).then_some(load.number);
                }
                Err(e) if e.class() == Some(FILE_CHANGED) => {}
                Err(e) => return Err(refusal(&e).into()),
            }
        }
        Err(failure(
            FILE_CHANGED,
            "The source or the table kept changing while it was loaded.",
        )
        .into())
    }

    /// The load to run. The outer `None` starts the stream over, the inner one says that there is none: the run's load
    /// is in the table, or the source has nothing new. `empty` is the load this run sent that had no rows.
    async fn choose(
        &mut self,
        work: &StreamWork,
        seen: &Seen,
        table: &SeenTable,
        empty: Option<u64>,
    ) -> Result<Option<Option<Load>>, Broken> {
        let source = &seen.source;
        let (runner, claim) = (self.runner, self.claim);
        let executor = runner.executor();
        let issued = self
            .held
            .stored(|| ingest_loads::issued(&executor, claim, table.id, source))
            .await?;
        if !table.empty && !wrote(&table.history, source) {
            return Err(failure(
                TARGET_NOT_EMPTY,
                "The table has rows that no load of this stream wrote, or whose history has expired. Empty the table \
                 or name another one.",
            )
            .into());
        }
        let load = match decide(work, seen, table, &issued, empty)? {
            Decision::Loaded => return Ok(Some(None)),
            Decision::Send(load) => return Ok(Some(Some(load))),
            Decision::Issue(load) => load,
        };
        let new = self
            .held
            .stored(|| {
                let file = seen.file.as_ref();
                ingest_loads::issue(&executor, claim, table.id, source, &load, file)
            })
            .await?;
        Ok(new.then_some(Some(load)))
    }

    /// The stream's source and table. A look with no answer is asked for again, for [`LOOK_FOR`].
    async fn look(&mut self, work: &StreamWork) -> Result<Seen, Broken> {
        let runner = self.runner;
        let until = Instant::now() + LOOK_FOR;
        loop {
            match self.held.renewing(runner.loads.look(work)).await? {
                Ok(seen) => return Ok(seen),
                Err(e) if e.status() < 500 || Instant::now() >= until => {
                    return Err(refusal(&e).into());
                }
                Err(_) => self.held.renewing(sleep(runner.timing.retry)).await?,
            }
        }
    }

    /// Stores that the stream's load is about to be sent.
    async fn sending(&mut self, name: &str, query_id: Uuid) -> Result<(), Stop> {
        let (executor, claim) = (self.runner.executor(), self.claim);
        let held = self
            .held
            .stored(|| ingest_streams::sending(&executor, claim, name, query_id))
            .await?;
        if !held {
            return Err(Stop::Left(Left::TakenOver));
        }
        self.sent = Some((name.to_owned(), query_id));
        Ok(())
    }

    /// Stores how the stream ended.
    async fn ended(
        &mut self,
        name: &str,
        query_id: Uuid,
        outcome: Result<Option<u64>, &Failure>,
    ) -> Result<(), Stop> {
        let (executor, claim) = (self.runner.executor(), self.claim);
        let held = self
            .held
            .stored(|| ingest_streams::ended(&executor, claim, name, query_id, outcome))
            .await?;
        self.sent = None;
        if held {
            Ok(())
        } else {
            Err(Stop::Left(Left::TakenOver))
        }
    }

    async fn loaded(&mut self, name: &str, id: Uuid, rows: Option<u64>) -> Result<(), Stop> {
        if self.sent.is_none() {
            self.sending(name, id).await?;
        }
        let id = self.sent.as_ref().map_or(id, |(_, sent)| *sent);
        self.ended(name, id, Ok(rows)).await
    }

    async fn failed(&mut self, name: &str, failure: &Failure) -> Result<(), Stop> {
        if self.sent.is_none() {
            self.sending(name, Uuid::now_v7()).await?;
        }
        let id = self.sent.as_ref().map_or_else(Uuid::now_v7, |(_, id)| *id);
        self.ended(name, id, Err(failure)).await
    }

    /// Writes how the attempt ended.
    async fn end(&mut self, end: &End) -> Left {
        if let Some((name, _)) = self.sent.clone() {
            let stopped = failure(
                OUTCOME_UNKNOWN,
                "The task stopped while a load ran. The next run looks whether its rows are in the table, \
                 and loads them only if they are not.",
            );
            if let Err(Stop::Left(left)) = self.failed(&name, &stopped).await {
                return left;
            }
        }
        let (executor, claim) = (self.runner.executor(), self.claim);
        match self.held.stored(|| executor.finish(claim, end, None)).await {
            Ok(Ended::Written) => Left::Ended,
            Ok(Ended::TakenOver) => Left::TakenOver,
            Err(_) => Left::NotRenewed,
        }
    }
}

/// What a stream does with its table.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Nothing: the run's load is there, or nothing is new.
    Loaded,
    /// Send a load that has its number.
    Send(Load),
    /// Give a load its number, then send it.
    Issue(Load),
}

fn decide(
    work: &StreamWork,
    seen: &Seen,
    table: &SeenTable,
    issued: &[Issued],
    empty: Option<u64>,
) -> Result<Decision, Failure> {
    let highest = seen.cursor.and_then(|cursor| cursor.highest);
    let settings = work.stream.settings();
    let loads: Vec<Load> = issued.iter().map(|i| i.load.clone()).collect();
    let new = |number, range| Load {
        number,
        settings: settings.clone(),
        range,
        run: work.run,
        base: table.history.current,
    };
    let step = next::next(
        &table.history,
        &next::Stream {
            source: &seen.source,
            settings: &settings,
            run: work.run,
            issued: &loads,
            highest,
            answer: None,
        },
    );
    match step {
        Step::Nothing => Ok(Decision::Loaded),
        Step::Issue { number, range, .. } => Ok(Decision::Issue(new(number, range))),
        // The engine commits nothing for a load without rows, so the next one covers its range too.
        Step::Resume(load) if empty == Some(load.number) => {
            if highest.is_none_or(|new| load.range.to.is_some_and(|to| new <= to)) {
                return Ok(Decision::Loaded);
            }
            let number = load.number.checked_add(1).ok_or_else(no_number)?;
            let range = Range {
                to: highest,
                ..load.range
            };
            Ok(Decision::Issue(new(number, range)))
        }
        Step::Resume(load) => {
            let same = issued
                .iter()
                .any(|i| i.load.number == load.number && i.file == seen.file);
            if same {
                return Ok(Decision::Send(load));
            }
            let number = load.number.checked_add(1).ok_or_else(no_number)?;
            let range = Range {
                from: None,
                to: None,
                replace: true,
            };
            Ok(Decision::Issue(new(number, range)))
        }
        Step::Ask(question) => Err(asked(&question.why)),
        Step::NoNumberLeft => Err(no_number()),
    }
}

/// Why a stream does not go on by itself, and what lets it.
fn asked(why: &Why) -> Failure {
    match why {
        Why::SettingsChanged { .. } => failure(
            SETTINGS_CHANGED,
            "The stream's mode or cursor has changed since it last loaded the table, so what the table lacks is not \
             known. Set them back, drop the table so that the next run makes it again, or name another one.",
        ),
        Why::CursorType => failure(
            SETTINGS_CHANGED,
            "The cursor column has another type than when the table was last loaded, so what the table lacks is not \
             known. Drop the table so that the next run makes it again, or name another one.",
        ),
        Why::HistoryCut | Why::UnknownLoad(_) => failure(
            TARGET_NOT_EMPTY,
            "The table's history does not say what this stream has loaded: it has expired, or the table was changed \
             by hand. Empty the table or name another one.",
        ),
    }
}

fn no_number() -> Failure {
    failure(TASK_FAILED, "The stream has no number left for a load.")
}

/// Whether a snapshot of the table is a load of the stream's.
fn wrote(table: &Table, source: &SourceKey) -> bool {
    let prefix = source.prefix();
    table
        .snapshots
        .iter()
        .filter_map(|s| s.write_key.as_deref())
        .any(|key| key.starts_with(&prefix))
}

fn failure(class: &str, message: &str) -> Failure {
    Failure {
        class: class.to_owned(),
        message: message.to_owned(),
    }
}

fn refusal(error: &ApiError) -> Failure {
    failure(error.class().unwrap_or(TASK_FAILED), error.message())
}

/// The task's failure over its streams' own; `None` when none failed.
fn summary(failed: &[(String, Failure)], count: usize) -> Option<Failure> {
    let (name, first) = failed.first()?;
    let class = if failed.iter().all(|(_, f)| f.class == first.class) {
        &first.class
    } else {
        TASK_FAILED
    };
    let message = format!(
        "{} of {count} streams failed. `{name}`: {}",
        failed.len(),
        first.message
    );
    Some(failure(class, &message))
}
