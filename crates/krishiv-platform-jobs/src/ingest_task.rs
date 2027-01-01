// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An `ingest` task: files of volumes into tables, one stream after another ([`IngestRunner`]).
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
//! - A cancel or a timeout starts no further stream. The engine finishes the load it was already sent, in one commit
//!   or none, and the next run finds it in the table.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_loads::definition::Stream;
use krishiv_platform_loads::load::{Load, Range, SourceKey};
use krishiv_platform_loads::next::{self, Step, Table};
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

/// The task stopped before the end of a load it had sent.
pub const OUTCOME_UNKNOWN: &str = "KRISHIV_LOAD_OUTCOME_UNKNOWN";

/// The file got a new version between the look and the load.
pub const FILE_CHANGED: &str = "KRISHIV_FILE_CHANGED";

/// How often a stream starts over because its file, its table or its issued loads changed under it.
const ROUNDS: u32 = 5;

/// How long a look that got no answer is asked for again.
const LOOK_FOR: Duration = Duration::from_secs(120);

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
    /// The volume, `catalog.schema.volume`.
    pub volume: String,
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

/// A stream's file and table, as they are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// What the stream reads.
    pub source: SourceKey,
    /// The file's newest version.
    pub file: FileVersion,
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
    /// The file version it reads.
    pub file: FileVersion,
    /// The key the table takes once.
    pub key: String,
    /// Its rows take the place of all rows.
    pub replace: bool,
}

/// The tables, the volumes' files and the computes, as an ingest task sees them.
///
/// Each call checks the rights of the run's principal. An error with a status below 500 is a refusal, which asking
/// again does not change.
pub trait VolumeLoads: Send + Sync + 'static {
    /// The stream's file and table now.
    fn look<'a>(&'a self, work: &'a StreamWork) -> RunnerFuture<'a, Result<Seen, ApiError>>;

    /// Makes the stream's empty table, with the columns of the file.
    fn make<'a>(
        &'a self,
        work: &'a StreamWork,
        file: &'a FileVersion,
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
        let Some((ingest, volume)) = started
            .ingest
            .and_then(|i| i.source.volume.clone().map(|volume| (i, volume)))
        else {
            return Err(End::Failed(failure(
                TASK_FAILED,
                "The task reads no volume; loads from a connection are not run yet.",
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
                volume: volume.clone(),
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
        for _ in 0..ROUNDS {
            let seen = self.look(work).await?;
            let Some(table) = seen.table else {
                let made = self.runner.loads.make(work, &seen.file);
                match self.held.renewing(made).await? {
                    Err(e) if e.class() != Some(FILE_CHANGED) => return Err(refusal(&e).into()),
                    Ok(()) | Err(_) => continue,
                }
            };
            let Some((load, file)) = self.choose(work, &seen.source, &table, seen.file).await?
            else {
                continue;
            };
            let Some(load) = load else {
                // The run's own load is in the table: an attempt before this one sent it.
                return Ok(self.loaded(name, Uuid::now_v7(), None).await?);
            };
            let order = Order {
                query_id: Uuid::now_v7(),
                table: table.id,
                file,
                key: seen.source.write_key(load.number),
                replace: load.range.replace,
            };
            self.sending(name, order.query_id).await?;
            let sent = self.runner.loads.send(work, &order);
            match self.held.renewing(sent).await? {
                Ok(rows) => return Ok(self.loaded(name, order.query_id, rows).await?),
                Err(e) if e.class() == Some(FILE_CHANGED) => {}
                Err(e) => return Err(refusal(&e).into()),
            }
        }
        Err(failure(
            FILE_CHANGED,
            "The file or the table kept changing while it was loaded.",
        )
        .into())
    }

    /// The load to run and the file version it reads. The outer `None` starts the stream over, the inner one says that
    /// the run's load is in the table.
    async fn choose(
        &mut self,
        work: &StreamWork,
        source: &SourceKey,
        table: &SeenTable,
        file: FileVersion,
    ) -> Result<Option<(Option<Load>, FileVersion)>, Broken> {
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
        let load = match decide(work, source, table, &issued, &file)? {
            Decision::Loaded => return Ok(Some((None, file))),
            Decision::Send(load) => return Ok(Some((Some(load), file))),
            Decision::Issue(load) => load,
        };
        let new = self
            .held
            .stored(|| ingest_loads::issue(&executor, claim, table.id, source, &load, Some(&file)))
            .await?;
        Ok(new.then_some((Some(load), file)))
    }

    /// The stream's file and table. A look with no answer is asked for again, for [`LOOK_FOR`].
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
                "The task stopped while the file was loaded. The next run looks whether its rows are in the table, \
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
    /// Nothing: the run's load is there.
    Loaded,
    /// Send a load that has its number.
    Send(Load),
    /// Give a load its number, then send it.
    Issue(Load),
}

fn decide(
    work: &StreamWork,
    source: &SourceKey,
    table: &SeenTable,
    issued: &[Issued],
    file: &FileVersion,
) -> Result<Decision, Failure> {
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
            source,
            settings: &settings,
            run: work.run,
            issued: &loads,
            highest: None,
            answer: None,
        },
    );
    match step {
        Step::Nothing => Ok(Decision::Loaded),
        Step::Issue { number, range, .. } => Ok(Decision::Issue(new(number, range))),
        Step::Resume(load) => {
            let same = issued
                .iter()
                .any(|i| i.load.number == load.number && i.file.as_ref() == Some(file));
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
        Step::Ask(_) => Err(failure(
            TARGET_NOT_EMPTY,
            "The table's history does not say what this stream has loaded: it has expired, or the table was changed \
             by hand. Empty the table or name another one.",
        )),
        Step::NoNumberLeft => Err(no_number()),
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
