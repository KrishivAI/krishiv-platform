// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one housekeeping loop (TN1-4): other areas register [`Work`] in it, and each piece runs once a period on
//! one worker of the install, through the queue's lease and fence.
//!
//! A pass claims every due piece of this loop's work in turn. Each step of a piece runs in its own fenced
//! cross-organization transaction ([`queue::fence`](super::fence)), so a worker that lost its claim writes
//! nothing; a piece that answers [`Step::More`] (a purge in batches) gets another fenced transaction, and the
//! renewal of each keeps its lease. The loop waits for the next pass on `LISTEN` ([`CHANNEL`])
//! and on its tick; with the listener cut, the tick alone still runs every due piece.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use super::{CHANNEL, Claim, Fenced};
use crate::clock::Clock;
use crate::listen::Wakes;
use crate::outbox::Hold;
use crate::{CrossOrgTx, Store, StoreError, session_grants};

/// A boxed future, so [`Work`] can be held as a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a step of a piece of work answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The piece is done for this period.
    Done,
    /// More is left: run another step now, in a new fenced transaction.
    More,
}

/// A piece of work run once a period. `run` makes its writes in `tx` only: the loop fenced it before the call
/// and commits it after, so a step's writes and the lease check commit together. A piece may instead only read
/// in `tx` and write in the application role's transactions, when every such write is guarded by the row's own
/// state so a worker that lost its fence writes nothing a current one has not (`tenancy.workspace_create`).
pub trait Work: Send + Sync {
    /// Its row's name in `queue_tasks`, `[a-z][a-z0-9_.]{0,62}`; by convention `<area>.<what>`.
    fn name(&self) -> &'static str;
    /// How long after a finished run it is due again.
    fn period(&self) -> SignedDuration;
    /// Called once for each claim, before its first step. Work that keeps a place between its steps starts over here: a
    /// run can end without a last call of [`run`](Self::run), when its claim is lost or a commit fails.
    fn begin(&self) {}
    /// Whether it also runs while the install is held after a restore ([`restore`](crate::restore)). Work that
    /// deletes, expires or starts something by itself does not.
    fn runs_while_held(&self) -> bool {
        false
    }
    /// One step, as of `now` (the loop's clock).
    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>>;
}

/// What one pass did, by work name.
#[derive(Debug, Default)]
pub struct PassReport {
    /// Pieces that ran and finished.
    pub finished: Vec<&'static str>,
    /// Pieces whose claim another worker took over before a step committed (nothing of that step was written).
    pub lost: Vec<&'static str>,
    /// Pieces whose step failed; each is due again after the loop's retry delay.
    pub failed: Vec<(&'static str, StoreError)>,
}

/// The store's own work, registered by every process that runs the loop: the removal of expired setup and
/// recovery links (`tenancy.md` section 5, `setup_links`), of ended sign-in steps, passkey ceremonies, consents to
/// MCP clients and API tokens ([`ExpiredSignIns`]), of the session grants long not renewed ([`ExpiredSessionGrants`])
/// and of the outbox's old rows
/// ([`OutboxRemoval`](crate::outbox::OutboxRemoval), which keeps what a webhook endpoint has not been sent:
/// [`EndpointHold`](crate::webhooks::EndpointHold)).
#[must_use]
pub fn store_work() -> Vec<Arc<dyn Work>> {
    store_work_holding(Vec::new())
}

/// [`store_work`], with the outbox's rows also kept for what `holds` still need: the subscribers this crate does
/// not know.
#[must_use]
pub fn store_work_holding(holds: Vec<Arc<dyn Hold>>) -> Vec<Arc<dyn Work>> {
    let removal =
        crate::outbox::OutboxRemoval::default().holding(Arc::new(crate::webhooks::EndpointHold));
    let removal = holds
        .into_iter()
        .fold(removal, crate::outbox::OutboxRemoval::holding);
    vec![
        Arc::new(ExpiredSetupLinks),
        Arc::new(ExpiredSignIns::default()),
        Arc::new(ExpiredSessionGrants::default()),
        Arc::new(removal),
        Arc::new(crate::webhooks::DeliveriesRemoval),
        Arc::new(crate::table_stats::StatsRetention::default()),
        Arc::new(crate::table_stats::ScanStatsRetention::default()),
    ]
}

/// Deletes the setup and recovery links past their expiry, every hour.
#[derive(Debug, Clone, Copy)]
pub struct ExpiredSetupLinks;

impl Work for ExpiredSetupLinks {
    fn name(&self) -> &'static str {
        "store.setup_links_expired"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            sqlx::query!(
                "DELETE FROM setup_links WHERE expires_at < to_timestamp($1::bigint / 1000000.0)",
                now.as_microsecond(),
            )
            .execute(&mut **tx)
            .await?;
            Ok(Step::Done)
        })
    }
}

/// Deletes the sign-in steps, passkey ceremonies, consents to MCP clients and API tokens past their expiry, every ten
/// minutes. A consent's refresh and access tokens go with it (`ON DELETE CASCADE`). An ended API token is already
/// refused and unlisted; the sweep only bounds the table, which the token exchange grows by a row per exchange. A token
/// without end is never swept. All three are organization tables: each
/// organization's rows go under its own settings, through the table's `tenancy` policy (as
/// [`OutboxRemoval`](crate::outbox::OutboxRemoval)). A step takes the organizations of the first `batch` ended rows
/// of each table and deletes all their ended rows; it answers [`Step::More`] while it deleted any. The read is
/// bounded by `batch`, the delete of one organization is not: that bound rests on the per-address limit (PL5) on the
/// public `/auth/passkey:begin` and on the password sign-in, the only writers of steps and ceremonies. A consent and a
/// token need a signed-in person or a service principal.
#[derive(Debug, Clone, Copy)]
pub struct ExpiredSignIns {
    batch: i64,
}

impl Default for ExpiredSignIns {
    fn default() -> Self {
        Self { batch: 1000 }
    }
}

impl ExpiredSignIns {
    /// A sweep whose step reads the organizations of at most `batch` ended rows of each table (at least one).
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self {
            batch: batch.max(1),
        }
    }

    /// One table's part of a step; whether it deleted any ended row.
    async fn sweep(
        &self,
        tx: &mut CrossOrgTx,
        table: SignInTable,
        micros: i64,
    ) -> Result<bool, StoreError> {
        let (orgs, delete) = table.queries();
        let orgs: Vec<Uuid> = sqlx::query_scalar(orgs)
            .bind(micros)
            .bind(self.batch)
            .fetch_all(&mut **tx)
            .await?;
        let mut any = false;
        for org in &orgs {
            sqlx::query("SELECT set_config('krishiv.org_id', $1, true)")
                .bind(org.to_string())
                .execute(&mut **tx)
                .await?;
            let deleted = sqlx::query(delete)
                .bind(micros)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            any |= deleted > 0;
            // None deleted is also an honest race (the rows went between the read and the delete). Only rows still
            // there, under the organization's own settings, are a refusal (a policy or grant): the step fails
            // instead of a sweep that answers `More` for ever.
            if deleted == 0
                && sqlx::query_scalar::<_, bool>(table.left())
                    .bind(micros)
                    .fetch_one(&mut **tx)
                    .await?
            {
                return Err(StoreError::Refused(format!(
                    "sign-in sweep: no ended row of {} was deleted for organization {org}",
                    table.name()
                )));
            }
        }
        sqlx::query("SELECT set_config('krishiv.org_id', '', true)")
            .execute(&mut **tx)
            .await?;
        Ok(any)
    }
}

/// How long after its last renewal a session grant can still be renewed (`ai-gateway.md` section 4.0).
pub const SESSION_GRANT_KEPT: SignedDuration = SignedDuration::from_hours(24);

/// Deletes the session grants not renewed for [`SESSION_GRANT_KEPT`], every ten minutes: `platformd` answers such a
/// grant as an unknown one already, so the sweep bounds the table and says that the sessions still open expired
/// (`session.changed`). A step takes the workspaces of the first
/// `batch` ended rows and deletes all their ended rows, each workspace's under its own settings; it answers
/// [`Step::More`] while it deleted any.
#[derive(Debug, Clone, Copy)]
pub struct ExpiredSessionGrants {
    batch: i64,
}

impl Default for ExpiredSessionGrants {
    fn default() -> Self {
        Self { batch: 1000 }
    }
}

impl ExpiredSessionGrants {
    /// A sweep whose step reads the workspaces of at most `batch` ended rows (at least one).
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self {
            batch: batch.max(1),
        }
    }
}

impl Work for ExpiredSessionGrants {
    fn name(&self) -> &'static str {
        "store.session_grants_expired"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        const HOLD: &str = "SELECT set_config('krishiv.org_id', $1, true), \
             set_config('krishiv.workspace_id', $2, true)";
        Box::pin(async move {
            let before = now
                .as_microsecond()
                .saturating_sub(SESSION_GRANT_KEPT.as_secs().saturating_mul(1_000_000));
            let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT DISTINCT org_id, workspace_id FROM (SELECT org_id, workspace_id FROM session_grants \
                 WHERE renewed_at < to_timestamp($1::bigint / 1000000.0) ORDER BY renewed_at LIMIT $2) ended",
            )
            .bind(before)
            .bind(self.batch)
            .fetch_all(&mut **tx)
            .await?;
            let mut any = false;
            for (org, workspace) in &workspaces {
                sqlx::query(HOLD)
                    .bind(org.to_string())
                    .bind(workspace.to_string())
                    .execute(&mut **tx)
                    .await?;
                session_grants::expire(tx, (*org, *workspace), before).await?;
                let deleted = sqlx::query(
                    "DELETE FROM session_grants WHERE org_id = $1 AND workspace_id = $2 \
                     AND renewed_at < to_timestamp($3::bigint / 1000000.0)",
                )
                .bind(org)
                .bind(workspace)
                .bind(before)
                .execute(&mut **tx)
                .await?
                .rows_affected();
                any |= deleted > 0;
                // As in `ExpiredSignIns`: rows that are still there were refused, not raced.
                if deleted == 0
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS (SELECT 1 FROM session_grants WHERE org_id = $1 AND workspace_id = $2 \
                         AND renewed_at < to_timestamp($3::bigint / 1000000.0))",
                    )
                    .bind(org)
                    .bind(workspace)
                    .bind(before)
                    .fetch_one(&mut **tx)
                    .await?
                {
                    return Err(StoreError::Refused(format!(
                        "session grant sweep: no ended row was deleted for workspace {workspace}"
                    )));
                }
            }
            sqlx::query(HOLD)
                .bind("")
                .bind("")
                .execute(&mut **tx)
                .await?;
            Ok(if any { Step::More } else { Step::Done })
        })
    }
}

/// A table [`ExpiredSignIns`] sweeps.
#[derive(Debug, Clone, Copy)]
enum SignInTable {
    Steps,
    Ceremonies,
    Consents,
    Tokens,
}

impl SignInTable {
    const fn name(self) -> &'static str {
        match self {
            Self::Steps => "sign_in_steps",
            Self::Ceremonies => "passkey_ceremonies",
            Self::Consents => "oauth_consents",
            Self::Tokens => "api_tokens",
        }
    }

    /// Whether ended rows of the organization the settings name are left (as of `$1`).
    const fn left(self) -> &'static str {
        match self {
            Self::Steps => {
                "SELECT EXISTS (SELECT 1 FROM sign_in_steps WHERE expires_at < to_timestamp($1::bigint / 1000000.0))"
            }
            Self::Ceremonies => {
                "SELECT EXISTS (SELECT 1 FROM passkey_ceremonies \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0))"
            }
            Self::Consents => {
                "SELECT EXISTS (SELECT 1 FROM oauth_consents \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0))"
            }
            Self::Tokens => {
                "SELECT EXISTS (SELECT 1 FROM api_tokens \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0))"
            }
        }
    }

    /// The organizations of the first `$2` ended rows, and the delete of the ended rows of the organization the
    /// settings name (both as of `$1`, microseconds since the epoch). The cross-organization role reads only the
    /// tenancy columns and `expires_at` of these tables, so the delete names no key.
    const fn queries(self) -> (&'static str, &'static str) {
        match self {
            Self::Steps => (
                "SELECT DISTINCT org_id FROM (SELECT org_id FROM sign_in_steps \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2) ended",
                "DELETE FROM sign_in_steps WHERE expires_at < to_timestamp($1::bigint / 1000000.0)",
            ),
            Self::Ceremonies => (
                "SELECT DISTINCT org_id FROM (SELECT org_id FROM passkey_ceremonies \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2) ended",
                "DELETE FROM passkey_ceremonies WHERE expires_at < to_timestamp($1::bigint / 1000000.0)",
            ),
            Self::Consents => (
                "SELECT DISTINCT org_id FROM (SELECT org_id FROM oauth_consents \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2) ended",
                "DELETE FROM oauth_consents WHERE expires_at < to_timestamp($1::bigint / 1000000.0)",
            ),
            Self::Tokens => (
                "SELECT DISTINCT org_id FROM (SELECT org_id FROM api_tokens \
                 WHERE expires_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2) ended",
                "DELETE FROM api_tokens WHERE expires_at < to_timestamp($1::bigint / 1000000.0)",
            ),
        }
    }
}

impl Work for ExpiredSignIns {
    fn name(&self) -> &'static str {
        "store.sign_in_expired"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let micros = now.as_microsecond();
            let steps = self.sweep(tx, SignInTable::Steps, micros).await?;
            let ceremonies = self.sweep(tx, SignInTable::Ceremonies, micros).await?;
            let consents = self.sweep(tx, SignInTable::Consents, micros).await?;
            let tokens = self.sweep(tx, SignInTable::Tokens, micros).await?;
            Ok(if steps || ceremonies || consents || tokens {
                Step::More
            } else {
                Step::Done
            })
        })
    }
}

/// The housekeeping loop of one process.
pub struct Housekeeping {
    store: Store,
    clock: Arc<dyn Clock>,
    holder: Uuid,
    lease: SignedDuration,
    retry: SignedDuration,
    tick: Duration,
    work: BTreeMap<&'static str, Arc<dyn Work>>,
}

impl fmt::Debug for Housekeeping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Housekeeping")
            .field("holder", &self.holder)
            .field("lease", &self.lease)
            .field("tick", &self.tick)
            .field("work", &self.work.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Housekeeping {
    /// The default lease of a claim (and the idle limit of a fenced transaction).
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default delay before a failed piece is due again.
    pub const RETRY: SignedDuration = SignedDuration::from_secs(60);
    /// The default tick: the longest a due piece waits when no notification comes.
    pub const TICK: Duration = Duration::from_secs(5);

    /// A loop with no work yet; `holder` names this worker in the lease rows (a fresh id per process run).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>, holder: Uuid) -> Self {
        Self {
            store,
            clock,
            holder,
            lease: Self::LEASE,
            retry: Self::RETRY,
            tick: Self::TICK,
            work: BTreeMap::new(),
        }
    }

    /// Sets the lease, the retry delay and the tick (tests shorten them).
    #[must_use]
    pub fn with_timing(
        mut self,
        lease: SignedDuration,
        retry: SignedDuration,
        tick: Duration,
    ) -> Self {
        self.lease = lease;
        self.retry = retry;
        self.tick = tick;
        self
    }

    /// Adds a piece of work. Call [`Housekeeping::start`] after the last one.
    ///
    /// # Errors
    /// A second piece with the same name.
    pub fn register(&mut self, work: Arc<dyn Work>) -> Result<(), StoreError> {
        let name = work.name();
        if self.work.insert(name, work).is_some() {
            return Err(StoreError::Refused(format!(
                "housekeeping: work `{name}` is registered twice"
            )));
        }
        Ok(())
    }

    /// Makes the rows of every registered piece that has none (due now); existing rows keep their due time.
    ///
    /// # Errors
    /// A bad name or period, or the database.
    pub async fn start(&self) -> Result<(), StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let now = self.clock.now();
        for work in self.work.values() {
            super::register(&mut tx, work.name(), work.period(), now).await?;
        }
        tx.commit().await
    }

    /// One pass: claims and runs every due piece of this loop's work, one at a time.
    ///
    /// # Errors
    /// The database refused a claim (a failing step is in the report instead).
    pub async fn pass(&self) -> Result<PassReport, StoreError> {
        let mut report = PassReport::default();
        loop {
            let mut tx = self.store.cross_organization().await?;
            // Asked for each claim. A hold starts only while no service runs, so a claimed piece needs no second look.
            let held = crate::restore::held(&mut tx).await?;
            let names: Vec<String> = self
                .work
                .iter()
                .filter(|(_, work)| !held || work.runs_while_held())
                .map(|(name, _)| (*name).to_owned())
                .collect();
            let claimed =
                super::claim(&mut tx, &names, self.holder, self.clock.now(), self.lease).await?;
            tx.commit().await?;
            let Some(claim) = claimed else {
                return Ok(report);
            };
            let Some((name, work)) = self.work.get_key_value(claim.name.as_str()) else {
                // `claim` only takes rows of `names`.
                return Err(StoreError::Refused(format!(
                    "housekeeping: claimed `{}`, which is not registered here",
                    claim.name
                )));
            };
            match self.run_claimed(&claim, work.as_ref()).await {
                Ok(true) => report.finished.push(name),
                Ok(false) => report.lost.push(name),
                Err(e) => {
                    self.release_failed(&claim).await?;
                    report.failed.push((name, e));
                }
            }
        }
    }

    /// Runs a claimed piece step by step; `false` when the claim was lost before a step committed.
    async fn run_claimed(&self, claim: &Claim, work: &dyn Work) -> Result<bool, StoreError> {
        work.begin();
        loop {
            let mut tx = self.store.cross_organization().await?;
            let now = self.clock.now();
            if super::fence(&mut tx, claim, now, self.lease).await? == Fenced::Lost {
                tx.rollback().await?;
                return Ok(false);
            }
            match work.run(&mut tx, now).await? {
                Step::More => tx.commit().await?,
                Step::Done => {
                    let finished = super::finish(&mut tx, claim, now).await?;
                    tx.commit().await?;
                    return Ok(finished);
                }
            }
        }
    }

    async fn release_failed(&self, claim: &Claim) -> Result<(), StoreError> {
        let mut tx = self.store.cross_organization().await?;
        super::give_up(&mut tx, claim, self.clock.now(), self.retry).await?;
        tx.commit().await
    }

    /// Runs passes until `shutdown` resolves: one at once, then one after each wake-up on the queue's channel or
    /// each tick, whichever comes first; notifications that arrive during a pass are folded into one wake-up.
    /// `on_pass` sees every pass's report or error (the caller logs). A cut listener is opened again by its task;
    /// the tick goes on meanwhile.
    pub async fn run<F>(&self, shutdown: impl Future<Output = ()>, mut on_pass: F)
    where
        F: FnMut(Result<PassReport, StoreError>),
    {
        tokio::pin!(shutdown);
        let wakes = Wakes::start(&self.store, CHANNEL, self.tick).await;
        loop {
            on_pass(self.pass().await);
            tokio::select! {
                () = &mut shutdown => return,
                () = tokio::time::sleep(self.tick) => {}
                () = wakes.notified() => {}
            }
        }
    }
}
