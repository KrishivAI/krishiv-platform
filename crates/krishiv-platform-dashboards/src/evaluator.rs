// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' own evaluations: [`AlertEvaluator`], a work of the housekeeping loop, so one process does it at a time.
//!
//! **A pass** first *starts* the alerts that are due, in every workspace that has one, oldest first. Then it *collects*
//! the statements that ended, workspace by workspace in no fixed order, and starts what that made room for. So a
//! statement that gives no answer holds up no other workspace's start, and no workspace is always the last. No pass
//! waits for a statement: the alert's row holds the statement's id (its claim), and a later pass, here or in another
//! process, reads the result.
//!
//! **Starting** is one transaction of the workspace: the alert's row, the question whether its run-as principal may
//! still run on the compute, the claim and the statement's row. So two passes at once start one statement, and a
//! process that ends before it submits the statement leaves a row that the statements' own housekeeping ends.
//!
//! **Refused**, the alert runs nothing: the evaluation is an `error` of the class [`KRISHIV_ALERT_RUN_AS_REFUSED`],
//! written only when nobody else handled the same due time, and the question is asked again a period later.
//!
//! **Collecting** compares the alert's version with the one that the claim is of. An alert that was saved, turned
//! off or deleted meanwhile has its statement cancelled and its result dropped. An evaluation past 15 minutes is
//! cancelled and is an `error` of the class [`KRISHIV_ALERT_TIMED_OUT`]. A statement's session is released only after
//! that is committed, so a process that ends in between loses no result.
//!
//! **Events** (`alert_events`) open and close in the transaction that keeps the evaluation or the claim: one while the
//! alert fires, one while its run-as principal is refused.
//!
//! Nothing here stores or logs a row of a result, a query's text or an engine's message.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::alert_statement::{AlertStatement, AlertStatements, Progress};
use krishiv_platform_api::run_as::{RunAs, RunAsRefused};
use krishiv_platform_api::statement_start::StartStatement;
use krishiv_platform_api::store_cause;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{PlatformId, StatementId};
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

use crate::alert_store::bound;
use crate::evaluate::KRISHIV_ALERT_TIMED_OUT;
use crate::judge::State;

mod rows;
mod sweep;

pub use sweep::EvaluationSweep;

use rows::{Claim, Due, Ended, Refusal};

/// The run-as principal may not run on the alert's compute, or there is no such compute: the two are not told apart.
pub const KRISHIV_ALERT_RUN_AS_REFUSED: &str = "KRISHIV_ALERT_RUN_AS_REFUSED";
/// The alert's kept copy of its query does not bind as it is.
pub const KRISHIV_ALERT_QUERY_INVALID: &str = "KRISHIV_ALERT_QUERY_INVALID";
/// The query names no compute and the workspace has no default one.
const KRISHIV_COMPUTE_NOT_FOUND: &str = "KRISHIV_COMPUTE_NOT_FOUND";

/// The work's name in `queue_tasks`.
pub const NAME: &str = "dashboards.alert_evaluator";
/// How often a pass starts, so an alert starts at most about this much late.
const PERIOD: SignedDuration = SignedDuration::from_secs(10);
/// A pass takes no new work after this long. With the last look at a statement it ends inside the housekeeping
/// lease of 30 seconds; what is left is the next pass's.
const PASS: Duration = Duration::from_secs(10);
/// The time for one answer about a statement.
const LOOK: Duration = Duration::from_secs(5);
/// The workspaces handled at a time.
const WORKSPACES_AT_ONCE: usize = 4;
/// The evaluations under way in one workspace. Their statements are looked at together, so a pass can want
/// [`WORKSPACES_AT_ONCE`] times this many application connections at once, each for [`LOOK`] at most: all 16 of
/// `platformd`'s pool. Until some are given back, the pass and the requests beside it wait. There is no lower limit
/// over all workspaces: statements without an answer in one would then hold up the others.
const PER_WORKSPACE: i64 = 4;

/// The housekeeping work that evaluates the alerts. Register it once in each `platformd` worker.
#[derive(Clone)]
pub struct AlertEvaluator {
    store: Store,
    run_as: Arc<dyn RunAs>,
    statements: Arc<dyn AlertStatements>,
    metrics: Arc<Metrics>,
}

impl fmt::Debug for AlertEvaluator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlertEvaluator").finish_non_exhaustive()
    }
}

impl Work for AlertEvaluator {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let due = rows::due_workspaces(tx).await?;
            let running = rows::running_workspaces(tx).await?;
            let until = Instant::now() + PASS;
            // A start asks only the database, so it comes before the first look, which can take all of `LOOK`.
            each(due, until, |at| {
                let evaluator = self.clone();
                async move { evaluator.start_first(at, until).await }
            })
            .await;
            each(running, until, |at| {
                let evaluator = self.clone();
                async move { evaluator.collect_all(at, until).await }
            })
            .await;
            self.metrics.alerts_firing(rows::firing(tx).await?);
            Ok(Step::Done)
        })
    }
}

/// Does `work` in each workspace, [`WORKSPACES_AT_ONCE`] at a time, and begins none after `until`.
async fn each<F>(workspaces: Vec<(Uuid, Uuid)>, until: Instant, work: impl Fn((Uuid, Uuid)) -> F)
where
    F: Future<Output = Result<(), StoreError>> + Send + 'static,
{
    let mut left = workspaces.into_iter();
    // Dropped with the pass, which ends its tasks.
    let mut tasks = JoinSet::new();
    loop {
        while tasks.len() < WORKSPACES_AT_ONCE && Instant::now() < until {
            let Some(at) = left.next() else { break };
            let done = work(at);
            tasks.spawn(async move {
                if let Err(error) = done.await {
                    tracing::warn!(cause = %store_cause(&error), "a workspace's alerts were not evaluated");
                }
            });
        }
        if tasks.join_next().await.is_none() {
            return;
        }
    }
}

/// What became of a claim.
enum Collected {
    /// The alert has none any more.
    Ended,
    /// Its statement still runs.
    Running,
}

/// Why an alert started nothing.
enum NotStarted {
    Refused(Refusal),
    Store(StoreError),
}

impl From<StoreError> for NotStarted {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl AlertEvaluator {
    /// The evaluator over `store`. It asks `run_as` before each evaluation and runs the statements by `statements`.
    #[must_use]
    pub fn new(
        store: Store,
        run_as: Arc<dyn RunAs>,
        statements: Arc<dyn AlertStatements>,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            run_as,
            statements,
            metrics,
        }
    }

    async fn begin(&self, at: (Uuid, Uuid)) -> Result<TenantTx, StoreError> {
        self.store.workspace(at.0, at.1).await
    }

    /// Starts what is due in a workspace beside the evaluations that it has under way.
    async fn start_first(&self, at: (Uuid, Uuid), until: Instant) -> Result<(), StoreError> {
        let mut tx = self.begin(at).await?;
        let running = rows::claims(&mut tx, at).await?.len();
        tx.rollback().await?;
        let running = i64::try_from(running).unwrap_or(PER_WORKSPACE);
        self.start_due(at, running, until).await
    }

    /// Looks at a workspace's evaluations under way, then starts what is due in the room of those that ended.
    async fn collect_all(&self, at: (Uuid, Uuid), until: Instant) -> Result<(), StoreError> {
        let mut tx = self.begin(at).await?;
        let claims = rows::claims(&mut tx, at).await?;
        tx.rollback().await?;
        // Together, so one that does not answer takes none of the others' time. At most `PER_WORKSPACE` are claimed.
        let mut looks = JoinSet::new();
        for claim in claims {
            let evaluator = self.clone();
            looks.spawn(async move { evaluator.collect(at, &claim).await });
        }
        let mut running = 0;
        while let Some(collected) = looks.join_next().await {
            match collected {
                Ok(Ok(Collected::Ended)) => {}
                Ok(Ok(Collected::Running)) => running += 1,
                Ok(Err(error)) => {
                    tracing::warn!(cause = %store_cause(&error), "an alert's evaluation was not collected");
                    running += 1;
                }
                // Its claim stands, and a later pass looks again.
                Err(_) => running += 1,
            }
        }
        self.start_due(at, running, until).await
    }

    /// Starts the alerts that are due while fewer than [`PER_WORKSPACE`] run. One alert's failure is logged and the
    /// next alert goes on.
    async fn start_due(
        &self,
        at: (Uuid, Uuid),
        running: i64,
        until: Instant,
    ) -> Result<(), StoreError> {
        if running >= PER_WORKSPACE {
            return Ok(());
        }
        let mut tx = self.begin(at).await?;
        let due = rows::due(&mut tx, at, PER_WORKSPACE - running).await?;
        tx.rollback().await?;
        for due in due {
            if Instant::now() >= until {
                return Ok(());
            }
            let started = match self.start(at, &due).await {
                Err(NotStarted::Refused(refusal)) => self.refuse(at, &due, &refusal).await,
                Err(NotStarted::Store(error)) => Err(error),
                Ok(()) => Ok(()),
            };
            if let Err(error) = started {
                tracing::warn!(cause = %store_cause(&error), "an alert that is due was not started");
            }
        }
        Ok(())
    }

    /// Starts the evaluation of an alert that is due.
    async fn start(&self, at: (Uuid, Uuid), due: &Due) -> Result<(), NotStarted> {
        let mut tx = self.begin(at).await?;
        // The alert's row first, as its routes lock it: what is asked about is what runs.
        let Some(alert) = rows::enabled(&mut tx, at, due.alert_id).await? else {
            return Ok(());
        };
        let refused = |class, reason, compute| {
            NotStarted::Refused(Refusal {
                version: alert.version,
                principal: alert.run_as,
                class,
                denied: compute,
                reason,
            })
        };
        let Some(copy) = alert.copy.as_ref() else {
            return Err(refused(KRISHIV_ALERT_QUERY_INVALID, "", None));
        };
        let Ok(parameters) = bound(&copy.document, &copy.query) else {
            return Err(refused(KRISHIV_ALERT_QUERY_INVALID, "", None));
        };
        let name = copy.query.compute.as_deref();
        let Some(compute) = self.statements.compute(&mut tx, at.1, name).await? else {
            let class = if name.is_some() {
                KRISHIV_ALERT_RUN_AS_REFUSED
            } else {
                KRISHIV_COMPUTE_NOT_FOUND
            };
            return Err(refused(class, "", None));
        };
        match self
            .run_as
            .still(&mut tx, alert.run_as, Some(compute))
            .await
        {
            Ok(()) => {}
            Err(RunAsRefused::NotAllowed(reason)) => {
                return Err(refused(KRISHIV_ALERT_RUN_AS_REFUSED, reason, Some(compute)));
            }
            Err(RunAsRefused::Store(error)) => return Err(error.into()),
        }
        let id = StatementId::from_uuid(Uuid::now_v7());
        let every = copy.document.every_minutes;
        let Some(late) = rows::claim(
            &mut tx,
            at,
            due,
            (id.as_uuid(), alert.version),
            every,
            PER_WORKSPACE,
        )
        .await?
        else {
            return Ok(());
        };
        let statement = AlertStatement {
            id,
            org_id: at.0,
            workspace_id: at.1,
            principal: alert.run_as,
            compute,
            statement: StartStatement {
                text: copy.query.sql.clone(),
                parameters,
            },
        };
        self.statements.insert(&mut tx, &statement).await?;
        tx.commit().await?;
        self.metrics.alert_started(late);
        self.statements.submit(statement);
        Ok(())
    }

    /// Records that a due alert may not run. The transaction that asked has been rolled back, so nothing of it is kept.
    async fn refuse(
        &self,
        at: (Uuid, Uuid),
        due: &Due,
        refusal: &Refusal,
    ) -> Result<(), StoreError> {
        let mut tx = self.begin(at).await?;
        if rows::refuse(&mut tx, at, due, refusal).await? {
            tx.commit().await?;
            self.metrics.alert_evaluated(State::Error.word());
        }
        Ok(())
    }

    /// Handles one claim. Without an answer in time the claim stands, as if its statement still ran.
    async fn collect(&self, at: (Uuid, Uuid), claim: &Claim) -> Result<Collected, StoreError> {
        let id = StatementId::from_uuid(claim.statement_id);
        if claim.stale {
            return self.drop_claim(at, claim, id).await;
        }
        let looked = tokio::time::timeout(LOOK, self.statements.look(at.0, at.1, id)).await;
        let ended = match looked {
            Ok(Ok(Progress::Rows(rows))) => Ended::Rows(rows),
            Ok(Ok(Progress::Failed { class })) => Ended::Failed(class),
            // An evaluation past its time ends even when nothing is known of its statement.
            _ if claim.late => {
                self.cancel_late(at, id).await;
                Ended::Failed(KRISHIV_ALERT_TIMED_OUT.to_owned())
            }
            Ok(Ok(Progress::Running)) => return Ok(Collected::Running),
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                return Err(StoreError::Refused(
                    "an alert's statement was not answered about in time".to_owned(),
                ));
            }
        };
        self.record(at, claim, ended).await
    }

    async fn record(
        &self,
        at: (Uuid, Uuid),
        claim: &Claim,
        ended: Ended,
    ) -> Result<Collected, StoreError> {
        let mut tx = self.begin(at).await?;
        let kept = rows::record(&mut tx, at, claim, ended).await?;
        tx.commit().await?;
        self.release(at, claim);
        if let Some(state) = kept {
            self.metrics.alert_evaluated(state.word());
        }
        Ok(Collected::Ended)
    }

    fn release(&self, at: (Uuid, Uuid), claim: &Claim) {
        let id = StatementId::from_uuid(claim.statement_id);
        self.statements.release(at.0, at.1, id);
    }

    /// Cancels the statement of an alert that is no longer the one it was started for, and frees the alert.
    async fn drop_claim(
        &self,
        at: (Uuid, Uuid),
        claim: &Claim,
        id: StatementId,
    ) -> Result<Collected, StoreError> {
        if claim.late {
            self.cancel_late(at, id).await;
        } else {
            self.cancel(at, id).await?;
        }
        let mut tx = self.begin(at).await?;
        rows::clear(&mut tx, at, claim).await?;
        tx.commit().await?;
        self.release(at, claim);
        Ok(Collected::Ended)
    }

    /// Cancels a statement past the evaluation's time; a failure does not hold the alert up any longer.
    async fn cancel_late(&self, at: (Uuid, Uuid), id: StatementId) {
        if let Err(error) = self.cancel(at, id).await {
            tracing::warn!(cause = %store_cause(&error), "an alert's statement past its time was not cancelled");
        }
    }

    async fn cancel(&self, at: (Uuid, Uuid), id: StatementId) -> Result<(), StoreError> {
        tokio::time::timeout(LOOK, self.statements.cancel(at.0, at.1, id))
            .await
            .unwrap_or_else(|_| {
                Err(StoreError::Refused(
                    "an alert's statement was not cancelled in time".to_owned(),
                ))
            })
    }
}
