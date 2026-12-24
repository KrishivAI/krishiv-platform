// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping task `records.diagnoses` (OP-1 piece 6, slice 2): every 30 seconds it takes the due rows of
//! `query_diagnoses_due` and stores the diagnosis of each failed or cancelled end in `query_diagnoses`.
//!
//! The cross-organization role only finds the workspaces with due rows (it may read `org_id`, `workspace_id`,
//! `due_at` and `tries` of the queue, nothing else): at most [`WORKSPACES_PER_STEP`], those with a row that never
//! failed first, then the longest waiting. A step that met a full list and made progress anywhere asks for another,
//! so the workspace after the first hundred does not wait for the next period, and workspaces whose rows keep failing
//! do not hold the others back. The rest runs in the application role's workspace transaction, under that
//! workspace's settings:
//!
//! 1. It reads at most [`DUE_BATCH`] due rows whose `due_at` has passed, fewest `tries` first, then oldest `due_at`,
//!    **before** the history rows: a replace that commits in between has then always left a due row this pass did
//!    not read and does not delete.
//! 2. For each due query, in a savepoint of its own, it reads the history row, deletes every diagnosis of that query
//!    that is not of exactly this row (its `ended_at` and `insert_order`), stores one when the row is failed or
//!    cancelled (`ON CONFLICT DO NOTHING`, so a second worker on the same rows changes nothing) and deletes the due
//!    rows it read. When the history row is gone (retention, a purge under way) it deletes every diagnosis of the
//!    query and the due rows.
//! 3. A database error rolls back that query's savepoint only: its due rows stay, with one more in `tries` and the
//!    same `due_at`, so the others go first.
//!
//! After a pass in which no workspace read a full batch, the task takes one step of each active workspace's
//! first pass (`diagnoses/first_pass.rs`) over the failures written before the queue existed (and those an old copy of `platformd` writes
//! during an upgrade).
//!
//! The workspace's transaction is outside the loop's fence; the `ON CONFLICT DO NOTHING` and the deletes keyed by the
//! exact row are the guard, as for the alert evaluator (design section 5).
//!
//! A rule whose condition panics is answered `unknown` with the rule `rule_failed` ([`crate::diagnosis`]), stored, and
//! handed to the hook with the failing rule's name. A diagnosis stored for a query that had none counts once into
//! `krishiv_platform_diagnoses_total{cause}` ([`RecordsCounts::diagnoses_stored`]), after its transaction committed:
//! not again when the row is replaced and diagnosed again.
//!
//! [`RecordsCounts::diagnoses_stored`]: krishiv_platform_store::records::counters::RecordsCounts::diagnoses_stored

mod first_pass;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use uuid::Uuid;

use crate::diagnosis::{self, EndState, EndedBy, Facts};

/// The task's name in the housekeeping loop.
pub const NAME: &str = "records.diagnoses";

/// How often the task runs.
pub const PERIOD: SignedDuration = SignedDuration::from_secs(30);

/// Due rows one workspace's transaction reads at most.
pub const DUE_BATCH: i64 = 500;

/// Workspaces with due rows one step visits at most.
pub const WORKSPACES_PER_STEP: i64 = 100;

/// Compute events around an end the facts keep at most (the oldest first).
pub const EVENTS_KEPT: i64 = 50;

/// What the task hands to the process's log; never a row's content.
#[derive(Debug)]
pub enum DiagnosesFailure<'a> {
    /// A rule's condition panicked; the query was stored as `unknown` with the rule `rule_failed`.
    RuleFailed {
        /// The rule whose condition panicked.
        rule: &'static str,
    },
    /// A database error on one query: its savepoint was rolled back and its due rows got one more `tries`.
    Query {
        /// The query's organization.
        org_id: Uuid,
        /// The query's workspace.
        workspace_id: Uuid,
        /// The database's error.
        error: &'a StoreError,
    },
    /// A workspace's transaction failed as a whole; its due rows stay as they were and the step goes on with the
    /// next workspace.
    Workspace {
        /// The workspace's organization.
        org_id: Uuid,
        /// The workspace.
        workspace_id: Uuid,
        /// The database's error.
        error: &'a StoreError,
    },
}

/// The hook the task calls for each [`DiagnosesFailure`] (`platformd` logs it).
pub type DiagnosesHook = Arc<dyn Fn(&DiagnosesFailure<'_>) + Send + Sync>;

/// The memory of a member of the given size name (`compute_intervals.size`), `None` for a name the install's size
/// list no longer has. The sizes are `platformd`'s configuration, not the store's, so the process passes it in.
pub type MemoryOfSize = Arc<dyn Fn(&str) -> Option<i64> + Send + Sync>;

/// The task: holds the store for the workspace transactions, the size lookup, the counters and the hook.
pub struct Diagnoses {
    store: Store,
    memory_of: MemoryOfSize,
    counters: Arc<RecordsCounters>,
    on_failure: DiagnosesHook,
    /// The last workspace the first pass visited in this pass of the loop, when more may follow.
    first_pass_after: Mutex<Option<(Uuid, Uuid)>>,
}

impl fmt::Debug for Diagnoses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Diagnoses").finish_non_exhaustive()
    }
}

impl Diagnoses {
    /// The task over `store`; `memory_of` answers a size name's memory, stored diagnoses count into `counters` and
    /// every failure goes to `on_failure`.
    #[must_use]
    pub fn new(
        store: Store,
        memory_of: MemoryOfSize,
        counters: Arc<RecordsCounters>,
        on_failure: DiagnosesHook,
    ) -> Self {
        Self {
            store,
            memory_of,
            counters,
            on_failure,
            first_pass_after: Mutex::new(None),
        }
    }
}

impl Work for Diagnoses {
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
            let workspaces = due_workspaces(tx).await?;
            let listed_all =
                i64::try_from(workspaces.len()).unwrap_or(i64::MAX) < WORKSPACES_PER_STEP;
            let mut more = false;
            for (org_id, workspace_id) in workspaces {
                match self.workspace(org_id, workspace_id).await {
                    // Another step only when progress was made and something may be left (a full batch, or a full
                    // list of workspaces), so rows that keep failing do not loop.
                    Ok(pass) => more |= pass.taken > 0 && (pass.read >= DUE_BATCH || !listed_all),
                    Err(error) => (self.on_failure)(&DiagnosesFailure::Workspace {
                        org_id,
                        workspace_id,
                        error: &error,
                    }),
                }
            }
            if more {
                return Ok(Step::More);
            }
            // The first pass only after a pass that took fewer than a full batch anywhere, so new failures wait
            // behind one first-pass step at most.
            let after = *self
                .first_pass_after
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let visited = first_pass::workspaces(tx, after).await?;
            for &(org_id, workspace_id) in &visited {
                if let Err(error) = self.first_pass_step(org_id, workspace_id).await {
                    (self.on_failure)(&DiagnosesFailure::Workspace {
                        org_id,
                        workspace_id,
                        error: &error,
                    });
                }
            }
            let full = i64::try_from(visited.len()).unwrap_or(i64::MAX) >= first_pass::WORKSPACES;
            *self
                .first_pass_after
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                if full { visited.last().copied() } else { None };
            Ok(if full { Step::More } else { Step::Done })
        })
    }
}

/// The workspaces with a due row whose `due_at` has passed: those whose rows failed fewest times first, then the
/// longest waiting (the database's clock: the writers set `due_at` from it). A workspace whose every due row keeps
/// meeting a database error so goes behind every workspace with a fresh row.
async fn due_workspaces(tx: &mut CrossOrgTx) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT org_id, workspace_id FROM query_diagnoses_due WHERE due_at <= now() \
         GROUP BY org_id, workspace_id ORDER BY min(tries), min(due_at), org_id, workspace_id LIMIT $1",
    )
    .bind(WORKSPACES_PER_STEP)
    .fetch_all(&mut **tx)
    .await?)
}

/// What one workspace's transaction did.
#[derive(Debug, Default, Clone, Copy)]
struct Pass {
    /// Due rows read.
    read: i64,
    /// Due queries handled without a database error.
    taken: usize,
}

/// A query's key within its workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct QueryKey {
    compute_id: String,
    session_id: String,
    query_id: String,
}

/// The history row's columns a diagnosis reads.
#[derive(Debug, sqlx::FromRow)]
struct HistoryRow {
    /// `ended_at` in microseconds since the epoch.
    ended_us: i64,
    insert_order: i64,
    /// Null on a row the platform ended before a member was known (CO1-6a).
    member_id: Option<String>,
    state: String,
    error_class: Option<String>,
    cancel_reason: Option<String>,
    ended_by: String,
    statement_class: Option<String>,
    peak_memory_bytes: Option<i64>,
    spill_bytes: Option<i64>,
    wall_ns: Option<i64>,
}

impl Diagnoses {
    /// One workspace: the due rows, then each due query in its own savepoint; the stored causes count once the
    /// transaction committed.
    async fn workspace(&self, org_id: Uuid, workspace_id: Uuid) -> Result<Pass, StoreError> {
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let due: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT id, compute_id, session_id, query_id FROM query_diagnoses_due \
             WHERE org_id = $1 AND workspace_id = $2 AND due_at <= now() \
             ORDER BY tries, due_at, id LIMIT $3",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(DUE_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let mut pass = Pass {
            read: i64::try_from(due.len()).unwrap_or(i64::MAX),
            taken: 0,
        };
        let mut queries: BTreeMap<QueryKey, Vec<i64>> = BTreeMap::new();
        for (id, compute_id, session_id, query_id) in due {
            queries
                .entry(QueryKey {
                    compute_id,
                    session_id,
                    query_id,
                })
                .or_default()
                .push(id);
        }
        let mut stored = Vec::new();
        for (key, ids) in &queries {
            sqlx::query("SAVEPOINT diagnosis").execute(&mut *tx).await?;
            match self.one(&mut tx, (org_id, workspace_id), key, ids).await {
                Ok(cause) => {
                    sqlx::query("RELEASE SAVEPOINT diagnosis")
                        .execute(&mut *tx)
                        .await?;
                    stored.extend(cause);
                    pass.taken += 1;
                }
                Err(error) => {
                    sqlx::query("ROLLBACK TO SAVEPOINT diagnosis")
                        .execute(&mut *tx)
                        .await?;
                    (self.on_failure)(&DiagnosesFailure::Query {
                        org_id,
                        workspace_id,
                        error: &error,
                    });
                    sqlx::query(
                        "UPDATE query_diagnoses_due SET tries = tries + 1 \
                         WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3)",
                    )
                    .bind(org_id)
                    .bind(workspace_id)
                    .bind(ids)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        tx.commit().await?;
        self.counters.add_diagnoses_stored(&stored);
        Ok(pass)
    }

    /// One due query: answers the cause of a diagnosis stored for a query that had none, which is what counts.
    async fn one(
        &self,
        tx: &mut TenantTx,
        (org_id, workspace_id): (Uuid, Uuid),
        key: &QueryKey,
        ids: &[i64],
    ) -> Result<Option<&'static str>, StoreError> {
        let row: Option<HistoryRow> = sqlx::query_as(
            "SELECT (extract(epoch FROM ended_at) * 1000000)::bigint AS ended_us, insert_order, member_id, state, error_class, cancel_reason, ended_by, \
             statement_class, peak_memory_bytes, spill_bytes, wall_ns FROM query_history \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND session_id = $4 AND query_id = $5 \
             ORDER BY insert_order DESC LIMIT 1",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(&key.compute_id)
        .bind(&key.session_id)
        .bind(&key.query_id)
        .fetch_optional(&mut **tx)
        .await?;
        // Every diagnosis of the query but one of exactly this row; all of them when the row is gone.
        let (ended_at, order) = row
            .as_ref()
            .map_or((None, None), |r| (Some(r.ended_us), Some(r.insert_order)));
        let deleted = sqlx::query(
            "DELETE FROM query_diagnoses WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
             AND session_id = $4 AND query_id = $5 \
             AND (ended_at, history_order) IS DISTINCT FROM (timestamptz 'epoch' + $6::bigint * interval '1 microsecond', $7::bigint)",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(&key.compute_id)
        .bind(&key.session_id)
        .bind(&key.query_id)
        .bind(ended_at)
        .bind(order)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        let mut counted = None;
        if let Some(row) = row
            && let Some(state) = EndState::parse(&row.state)
        {
            let facts = self
                .facts(tx, (org_id, workspace_id), key, &row, state)
                .await?;
            let (answer, failed_rule) = diagnosis::diagnose(&facts);
            if let Some(rule) = failed_rule {
                (self.on_failure)(&DiagnosesFailure::RuleFailed { rule });
            }
            let facts = serde_json::to_value(&facts)
                .map_err(|e| StoreError::Refused(format!("diagnosis facts: {e}")))?;
            let inserted = sqlx::query(
                "INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 history_order, cause, rule, rules_version, facts) \
                 VALUES ($1, $2, $3, $4, $5, timestamptz 'epoch' + $6 * interval '1 microsecond', $7, $8, $9, $10, $11) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(org_id)
            .bind(workspace_id)
            .bind(&key.compute_id)
            .bind(&key.session_id)
            .bind(&key.query_id)
            .bind(row.ended_us)
            .bind(row.insert_order)
            .bind(answer.cause.as_str())
            .bind(answer.rule)
            .bind(answer.rules_version)
            .bind(facts)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if inserted == 1 && deleted == 0 {
                counted = Some(answer.cause.as_str());
            }
        }
        sqlx::query(
            "DELETE FROM query_diagnoses_due WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3)",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(ids)
        .execute(&mut **tx)
        .await?;
        Ok(counted)
    }

    /// The facts of a failed or cancelled history row: its own columns, the memory of its member at the time (from
    /// the member's interval that began last before the end) and the reasons of the compute's events from 2 minutes
    /// before the end to 2 minutes after. A compute or member id that is not a UUID (none the platform writes) has
    /// no interval and no events.
    async fn facts(
        &self,
        tx: &mut TenantTx,
        (org_id, workspace_id): (Uuid, Uuid),
        key: &QueryKey,
        row: &HistoryRow,
        state: EndState,
    ) -> Result<Facts, StoreError> {
        let compute = Uuid::parse_str(&key.compute_id).ok();
        let member = row
            .member_id
            .as_deref()
            .and_then(|m| Uuid::parse_str(m).ok());
        let mut member_memory_bytes = None;
        let mut events = Vec::new();
        if let Some(compute) = compute {
            if let Some(member) = member {
                let size: Option<String> = sqlx::query_scalar(
                    "SELECT size FROM compute_intervals WHERE org_id = $1 AND workspace_id = $2 \
                     AND compute_id = $3 AND member_id = $4 \
                     AND started_at <= timestamptz 'epoch' + $5 * interval '1 microsecond' \
                     ORDER BY started_at DESC LIMIT 1",
                )
                .bind(org_id)
                .bind(workspace_id)
                .bind(compute)
                .bind(member)
                .bind(row.ended_us)
                .fetch_optional(&mut **tx)
                .await?;
                member_memory_bytes = size.as_deref().and_then(|s| (self.memory_of)(s));
            }
            events = sqlx::query_scalar(
                "SELECT reason FROM compute_events WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
                 AND at BETWEEN timestamptz 'epoch' + $4 * interval '1 microsecond' - interval '2 minutes' \
                 AND timestamptz 'epoch' + $4 * interval '1 microsecond' + interval '2 minutes' \
                 ORDER BY at, seq LIMIT $5",
            )
            .bind(org_id)
            .bind(workspace_id)
            .bind(compute)
            .bind(row.ended_us)
            .bind(EVENTS_KEPT)
            .fetch_all(&mut **tx)
            .await?;
        }
        Ok(Facts {
            state: Some(state),
            error_class: row.error_class.clone(),
            cancel_reason: row.cancel_reason.clone(),
            ended_by: match row.ended_by.as_str() {
                "engine" => Some(EndedBy::Engine),
                "platform" => Some(EndedBy::Platform),
                _ => None,
            },
            statement_class: row.statement_class.clone(),
            peak_memory_bytes: row.peak_memory_bytes,
            spill_bytes: row.spill_bytes,
            wall_ns: row.wall_ns,
            member_memory_bytes,
            // Who cancelled is not on the history row; the rules then answer the admin (a later slice reads it).
            cancelled_by_author: None,
            events,
        })
    }
}
