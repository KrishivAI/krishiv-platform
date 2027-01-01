// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The role `external`: the one process that connects to customers' databases and catalogs. It asks `platformd` for a
//! task, gets the address and the password of that task once, makes the test or reads what the database has, and
//! reports it.
//!
//! It is a process of its own, with a user id of its own, by which `platformd` knows it. It listens nowhere but on its
//! loopback ops address, keeps no state, and decides no right: who may test a connection was checked when they asked.
//! It logs the task, the check, our word for the failure and the SQLSTATE, and never the host, the database, the user,
//! a name that a listing read or what a server said.

mod iceberg;
mod listing;
mod platformd;
mod probe;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::log::Cause;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use self::iceberg::Net;
use self::listing::Tree;
use self::platformd::{Failure, ICEBERG_REST, POSTGRES, Platformd, Resolved, Task, Told};
use self::probe::{Found, Rules};
use crate::config::ExternalConfig;
use crate::listener::serve;
use crate::ops;
use crate::server::{BindError, OPS_LIMITS, listen};

/// What is kept of a task's time for the report: a task that takes longer ends, and its session with it.
const TO_REPORT: Duration = Duration::from_secs(3);

/// The pause between two tries of a report.
const REPORT_AGAIN: Duration = Duration::from_millis(500);

/// How often `platformd` is asked at most when it has no task, or cannot be asked.
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// The least time from one claim without a task to the next. `platformd` lets a claim wait, and answers at once
    /// while it stops.
    idle: Duration,
    /// After the first claim that failed; doubled each time up to `slowest_retry`.
    first_retry: Duration,
    /// The longest pause between claims that fail.
    slowest_retry: Duration,
}

impl Pace {
    const PROGRAM: Self = Self {
        idle: Duration::from_secs(1),
        first_retry: Duration::from_secs(1),
        slowest_retry: Duration::from_secs(30),
    };
}

/// Why the process may not hold passwords.
#[derive(Debug, thiserror::Error)]
pub enum HardenError {
    /// The system refused.
    #[error("this process cannot be made unreadable to others: {0}")]
    Refused(std::io::Error),
    /// Another system than Linux.
    #[error("the role external runs on Linux only")]
    NotLinux,
}

/// Makes this process write no core file, and its memory unreadable to the other processes of its user. To be called
/// before anything else: the buffers of HTTP and of the Postgres driver keep copies of a password that are not zeroed.
///
/// # Errors
/// [`HardenError`]; the program does not start then.
pub fn harden() -> Result<(), HardenError> {
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{DumpableBehavior, set_dumpable_behavior};
        set_dumpable_behavior(DumpableBehavior::NotDumpable)
            .map_err(|e| HardenError::Refused(e.into()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(HardenError::NotLinux)
    }
}

/// The role, bound to its ops address and not working yet.
pub struct External {
    config: ExternalConfig,
    ops: (TcpListener, SocketAddr),
}

impl std::fmt::Debug for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("External")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl External {
    /// Binds the ops listener.
    ///
    /// # Errors
    /// [`BindError`]: the address is taken.
    pub async fn bind(config: ExternalConfig) -> Result<Self, BindError> {
        Ok(Self {
            ops: listen(config.ops_listen).await?,
            config,
        })
    }

    /// Where the ops routes are served.
    #[must_use]
    pub const fn ops_address(&self) -> SocketAddr {
        self.ops.1
    }

    /// Takes tasks until `shutdown` ends, and then lets the running ones end, or the stop timeout. The role is ready
    /// while `platformd` answers it.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let config = self.config;
        let (ready, is_ready) = watch::channel(false);
        let (stop, stopping) = watch::channel(false);
        let (stop_ops, stopping_ops) = watch::channel(false);
        let ops = ops::routes(is_ready, stopping.clone(), Arc::new(Metrics::default()));
        let worker = Arc::new(Worker {
            platformd: Platformd::new(config.platformd_socket.clone()),
            rules: Rules::new(config.egress_deny.clone(), config.allow_host),
            net: Net::system(),
            ready,
            pace: Pace::PROGRAM,
        });
        let mut workers = JoinSet::new();
        for _ in 0..config.max_tests {
            workers.spawn(Arc::clone(&worker).run(stopping.clone()));
        }
        let working = async {
            shutdown.await;
            let _ = stop.send(true);
            let all = async { while workers.join_next().await.is_some() {} };
            if timeout(config.stop_timeout(), all).await.is_err() {
                // Dropped with their sessions. `platformd` ends their tasks at the deadline.
                workers.shutdown().await;
                tracing::warn!("the stop did not wait for a running task");
            }
            let _ = stop_ops.send(true);
        };
        tokio::join!(serve(self.ops.0, ops, OPS_LIMITS, stopping_ops), working);
    }
}

/// What a task asks for.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Test,
    Listing,
    /// What one table of a catalog has.
    Table,
}

struct Worker {
    platformd: Platformd,
    rules: Rules,
    net: Net,
    ready: watch::Sender<bool>,
    pace: Pace,
}

async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // An error is a sender that is gone, which is a stop too.
    drop(stopping.wait_for(|stop| *stop).await);
}

impl Worker {
    /// Does one task after the other until the stop.
    async fn run(self: Arc<Self>, mut stopping: watch::Receiver<bool>) {
        let mut retry = self.pace.first_retry;
        while !*stopping.borrow() {
            let asked = Instant::now();
            let claimed = tokio::select! {
                () = stopped(&mut stopping) => return,
                claimed = self.platformd.claim() => claimed,
            };
            self.ready.send_replace(claimed.is_ok());
            let next = match claimed {
                Ok(Some(task)) => {
                    retry = self.pace.first_retry;
                    self.work(&task).await;
                    continue;
                }
                Ok(None) => {
                    retry = self.pace.first_retry;
                    asked + self.pace.idle
                }
                Err(failure) => {
                    tracing::warn!(cause = %failure.cause(), "platformd gave no answer about its tasks");
                    let next = Instant::now() + retry;
                    retry = (retry * 2).min(self.pace.slowest_retry);
                    next
                }
            };
            tokio::select! {
                () = stopped(&mut stopping) => return,
                () = sleep_until(next) => {}
            }
        }
    }

    async fn work(&self, task: &Task) {
        let id = task.id.to_string();
        let mut deadline = Instant::now() + Duration::from_secs(task.expires_in_seconds);
        let kind = match (task.kind.as_str(), task.connector.as_str()) {
            ("test", POSTGRES | ICEBERG_REST) => Kind::Test,
            ("listing", POSTGRES | ICEBERG_REST) => Kind::Listing,
            ("table", ICEBERG_REST) => Kind::Table,
            // A kind of a later version. Its deadline ends it.
            _ => {
                tracing::warn!(cause = %Cause::new("task ").plain(&id), "a task is of a kind this version does not know");
                return;
            }
        };
        let target = match timeout_at(deadline, self.platformd.resolve(task)).await {
            Ok(Ok(target)) => target,
            failed => {
                // `platformd` has ended the task, or ends it at the deadline.
                let why = match failed {
                    Ok(Err(failure)) => failure.cause(),
                    _ => Cause::new("no answer in time"),
                };
                let cause = Cause::new("task ").plain(&id).words(": ").cause(&why);
                tracing::warn!(cause = %cause, "a task did not get its connection");
                return;
            }
        };
        // By the database's clock. An answer that took long makes this too late by that time, and never the other.
        if let Ok(left) = Duration::try_from_secs_f64(target.expires_in_seconds()) {
            deadline = deadline.min(Instant::now() + left);
        }
        let until = deadline.checked_sub(TO_REPORT).unwrap_or(deadline);
        let reported = match self.told(kind, target, until, &id).await {
            Ok(told) => self.report(task, &told, deadline).await,
            Err(failure) => Err(failure),
        };
        if let Err(failure) = reported {
            let cause = Cause::new("task ")
                .plain(&id)
                .words(": ")
                .cause(&failure.cause());
            tracing::warn!(cause = %cause, "platformd did not take a task's result");
        }
    }

    /// Does the task until `until`, logs how it ended, and writes its report. The password is zeroed by then: sending
    /// the report may take a while.
    async fn told(
        &self,
        kind: Kind,
        target: Resolved,
        until: Instant,
        id: &str,
    ) -> Result<Told, Failure> {
        let mut found = match &target {
            Resolved::Database(_) => Found::default(),
            Resolved::Catalog(_) => Found::of(iceberg::NAMES),
        };
        let mut read = None;
        let task = self.done(kind, &target, until, &mut found, &mut read);
        if timeout_at(until, task).await.is_err() {
            found.out_of_time();
        }
        drop(target);
        if matches!(kind, Kind::Test) {
            found.log(id);
            return self.platformd.tested(&found.report());
        }
        let listed = listing::outcome(read, &found);
        listing::log(&listed, id);
        self.platformd.listed(&listed)
    }

    /// The task itself. The caller ends it at `until`, and keeps what `found` and `read` have then.
    async fn done(
        &self,
        kind: Kind,
        target: &Resolved,
        until: Instant,
        found: &mut Found,
        read: &mut Option<Tree>,
    ) {
        match (target, kind) {
            (Resolved::Database(target), Kind::Test) => {
                probe::test(target, &self.rules, found).await;
            }
            (Resolved::Database(target), _) => {
                listing::read(target, &self.rules, found, read).await;
            }
            (Resolved::Catalog(target), Kind::Test) => {
                iceberg::test(target, &self.rules, &self.net, found).await;
            }
            (Resolved::Catalog(target), Kind::Listing) => {
                let names = iceberg::list(target, &self.rules, &self.net, until, found).await;
                *read = names.map(Tree::Names);
            }
            (Resolved::Catalog(target), Kind::Table) => {
                // Without the table's name nothing is connected to.
                if let Some(at) = &target.table {
                    let schema = iceberg::table(target, at, &self.rules, &self.net, found).await;
                    *read = schema.map(|schema| Tree::Full(vec![schema]));
                }
            }
        }
    }

    /// Reports until `platformd` has answered or the task's time is over.
    async fn report(&self, task: &Task, told: &Told, deadline: Instant) -> Result<(), Failure> {
        loop {
            let failure = match timeout_at(deadline, self.platformd.finish(task, told)).await {
                Ok(Ok(())) => return Ok(()),
                // It may have taken a report whose answer was lost; then it says `404`, and that is the end as well.
                Ok(Err(failure)) if failure.is_final() => return Err(failure),
                Ok(Err(failure)) => failure,
                Err(_) => return Err(Failure::Lost(Cause::new("no answer in time"))),
            };
            if Instant::now() + REPORT_AGAIN >= deadline {
                return Err(failure);
            }
            sleep(REPORT_AGAIN).await;
        }
    }
}

#[cfg(test)]
mod tests;
