// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that finds out what the views read (LI-1e), over [`krishiv_platform_records::view_lineage`].
//!
//! Each view that is due is planned by the engine, never run: `EXPLAIN FORMAT JSON` of the stored query, as the view's
//! owner, in the view's catalog and schema, in a read-only session. It uses a compute of the workspace that is already
//! running and that the owner may use, and never starts one. A view whose plan cannot be had stays incomplete and is
//! looked at again later, after a pause that grows with each failure (a missing compute is no failure of the view: that
//! pause stays the same). A plan counts as use of the compute, so it can keep one running a little longer; the pauses
//! bound how often.
//!
//! Every copy of `platformd` runs the loop: a view belongs to the copy that claimed it until the claim ends.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_computes::statement_api::{
    McpRefused, McpStatement, ReadFor, RunDecision, StatementApi, is_one_query, run_read_only,
};
use krishiv_platform_records::view_lineage::{
    self, ClaimedView, DueView, LEASE, Stored, ViewReads, running_computes,
};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::clock::Clock;
use tokio::task::JoinSet;

use crate::log_text::log_error;
use crate::serve::log;
use crate::statement_access::DecisionStatements;

/// The pause between two looks for due views.
const POLL: Duration = Duration::from_secs(5);

/// The most views that one look takes, and that are planned at a time.
const AT_A_TIME: i64 = 4;

/// The most time for one plan. A claim lasts [`LEASE`], so an answer is stored well before another copy may claim.
const PLAN_TIME: Duration = Duration::from_mins(1);

const _: () = assert!(PLAN_TIME.as_secs() * 2 < LEASE.as_secs());

/// The most bytes of a plan. A longer one is cut by the runner and is not used.
const PLAN_BYTES: u64 = 4 * 1024 * 1024;

/// Why there is no plan of a view now.
#[derive(Debug, thiserror::Error)]
pub(crate) enum NoPlan {
    /// The platform's own failure.
    #[error(transparent)]
    Api(#[from] ApiError),
    /// No compute serves now that the view's owner may use.
    #[error("no compute serves now that the view's owner may use")]
    NoCompute,
    /// The engine, or the way to it, refused.
    #[error("no plan of the engine: {0}")]
    Refused(String),
    /// The stored text is not one query, so it is not put behind `EXPLAIN`.
    #[error("the view's text is not one query")]
    NotAQuery,
    /// The plan did not fit the limits.
    #[error("the plan was cut by its limits")]
    Cut,
}

/// Where the plans come from.
pub(crate) trait Plans: Send + Sync {
    /// The engine's plan document of the view's query.
    fn plan<'a>(&'a self, view: &'a ClaimedView) -> BoxFuture<'a, Result<String, NoPlan>>;
}

/// The plans of the computes that run.
pub(crate) struct ComputePlans {
    /// The store.
    pub store: Store,
    /// The statement routes' parts, which reach a compute.
    pub statements: Arc<StatementApi>,
    /// Decides whether the owner may use a compute.
    pub access: DecisionStatements,
}

impl ComputePlans {
    async fn explain(&self, view: &ClaimedView) -> Result<String, NoPlan> {
        let DueView {
            org_id,
            workspace_id,
            ..
        } = view.view;
        if !is_one_query(&view.query) {
            return Err(NoPlan::NotAQuery);
        }
        let outside = self.access.outside_of(org_id).await?;
        for compute_id in running_computes(&self.store, org_id, workspace_id).await? {
            let decision = self
                .access
                .decide_unrecorded(org_id, view.owner, workspace_id, compute_id)
                .await?;
            if !matches!(decision, RunDecision::Allowed { .. }) {
                continue;
            }
            let statement = McpStatement {
                org_id,
                workspace_id,
                principal: view.owner,
                read_for: ReadFor::Lineage {
                    catalog: view.catalog.clone(),
                    schema: view.schema.clone(),
                },
                compute_id,
                text: format!("EXPLAIN FORMAT JSON {}", view.query),
                outside,
                max_rows: 1,
                max_bytes: PLAN_BYTES,
                time: PLAN_TIME,
            };
            let answer = match run_read_only(&self.statements, statement).await {
                // It is meant to run but no member serves now: the next one may.
                Err(McpRefused::Starting | McpRefused::NotServing) => continue,
                Err(refused) => return Err(NoPlan::Refused(reason(refused))),
                Ok(answer) => answer,
            };
            if answer.more || answer.bytes_cut || answer.timed_out {
                return Err(NoPlan::Cut);
            }
            let cell = answer
                .rows
                .into_iter()
                .next()
                .and_then(|row| row.into_iter().next());
            return cell
                .flatten()
                .ok_or_else(|| NoPlan::Refused("an answer without a plan".to_owned()));
        }
        Err(NoPlan::NoCompute)
    }
}

/// The log's words for a refusal. An engine's message can quote the view's text, so only its class is named.
fn reason(refused: McpRefused) -> String {
    match refused {
        McpRefused::Starting | McpRefused::NotServing => "the compute does not serve".to_owned(),
        McpRefused::NotReadOnly => "the engine has no read-only session".to_owned(),
        McpRefused::NotAllowed(e) | McpRefused::Engine(e) => e.class,
        McpRefused::NotShown(_) => "the plan cannot be shown as text".to_owned(),
        McpRefused::Api(e) => e.to_string(),
        // Not its `Display`, which starts with the mark of a log call.
        McpRefused::NoAnswer(e) => format!("the member's engine did not answer: {}", e.as_str()),
    }
}

impl Plans for ComputePlans {
    fn plan<'a>(&'a self, view: &'a ClaimedView) -> BoxFuture<'a, Result<String, NoPlan>> {
        Box::pin(self.explain(view))
    }
}

/// The loop.
pub(crate) struct ViewLineage {
    /// The store.
    pub store: Store,
    /// Where the plans come from.
    pub plans: Arc<dyn Plans>,
}

impl ViewLineage {
    /// The loop over the computes that run, which it reaches as the statement routes do.
    pub(crate) fn over(
        store: &Store,
        statements: &Arc<StatementApi>,
        clock: &Arc<dyn Clock>,
    ) -> Self {
        Self {
            store: store.clone(),
            plans: Arc::new(ComputePlans {
                store: store.clone(),
                statements: Arc::clone(statements),
                access: DecisionStatements::new(store.clone(), Arc::clone(clock)),
            }),
        }
    }

    /// Runs until `stop` ends. A view that is being analysed then is left; its claim ends by itself.
    pub(crate) async fn run(self, stop: impl Future<Output = ()> + Send) {
        tokio::pin!(stop);
        let work = async {
            while let Err(e) = view_lineage::register(&self.store).await {
                log_error("view_lineage_register_failed", None, &e);
                tokio::time::sleep(POLL).await;
            }
            log("view_lineage", "running");
            loop {
                match self.pass().await {
                    // More may be due.
                    Ok(taken) if taken > 0 => {}
                    Ok(_) => tokio::time::sleep(POLL).await,
                    Err(e) => {
                        log_error("view_lineage_failed", None, &e);
                        tokio::time::sleep(POLL).await;
                    }
                }
            }
        };
        tokio::select! {
            () = &mut stop => {}
            () = work => {}
        }
    }
}

impl ViewLineage {
    /// Takes the views that are due, a few at a time, and answers how many it took. One view's failure is logged and
    /// does not hold up the others.
    async fn pass(&self) -> Result<usize, ApiError> {
        let mut running = JoinSet::new();
        for due in view_lineage::due(&self.store, AT_A_TIME).await? {
            let (store, plans) = (self.store.clone(), Arc::clone(&self.plans));
            running.spawn(async move {
                let view = due.view_id.to_string();
                match analyse(&store, &*plans, due).await {
                    Ok(taken) => taken,
                    Err(e) => {
                        log_error("view_lineage_failed", Some(&view), &e);
                        // Not counted: with the database away, the next look waits.
                        false
                    }
                }
            });
        }
        let mut taken = 0;
        while let Some(ended) = running.join_next().await {
            match ended {
                Ok(true) => taken += 1,
                Ok(false) => {}
                Err(e) => log_error("view_lineage_failed", None, &e),
            }
        }
        Ok(taken)
    }
}

/// Claims, plans and stores one view. `false` when there was nothing to claim.
async fn analyse(store: &Store, plans: &dyn Plans, due: DueView) -> Result<bool, ApiError> {
    let Some(claimed) = view_lineage::claim(store, due).await? else {
        return Ok(false);
    };
    let view = due.view_id.to_string();
    let reads = match plans.plan(&claimed).await {
        Ok(document) => match ViewReads::from_plan(&document) {
            Ok(reads) => reads,
            Err(e) => {
                log_error("view_lineage_no_plan", Some(&view), &e);
                view_lineage::store_failure(store, &claimed).await?;
                return Ok(true);
            }
        },
        Err(e) => {
            log_error("view_lineage_no_plan", Some(&view), &e);
            if matches!(e, NoPlan::NoCompute) {
                view_lineage::store_no_compute(store, &claimed).await?;
            } else {
                view_lineage::store_failure(store, &claimed).await?;
            }
            return Ok(true);
        }
    };
    match view_lineage::store_reads(store, &claimed, &reads).await? {
        // Incomplete is an answer: the row says why, and the view is due again later.
        Stored::Complete | Stored::Incomplete(_) | Stored::Outdated => {}
        Stored::Busy => log("view_lineage_busy", &view),
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
