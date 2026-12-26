// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the housekeeping loop does about suspended and removed agents: it ends the engine sessions their old tokens
//! opened ([`SuspendedSessions`]), and it removes what is kept only until an agent's last token has ended: its limits
//! in a workspace it left ([`LeftLimits`]) and the row of a deleted agent ([`DrainedAgents`]).
//!
//! Suspending an agent stops new tokens at once, but a compute checks a token without asking the platform, so one
//! minted before still opens sessions until it ends, 15 minutes at most. The sweep looks at every member that runs
//! until then. It reaches the engines through [`EndSessions`], which `platformd` implements.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};

/// How long past an agent's last token the sweep and the rows it needs stay: a compute's clock may be behind, and a
/// session opened in a token's last second is ended too.
pub const GRACE: SignedDuration = SignedDuration::from_mins(5);

/// How often the sessions of suspended agents are looked for. A session is ended within 30 seconds when every member
/// answers: members that do not can use up a sweep's [`SWEEP_TIMEOUT`], and the ones it did not reach are asked in a
/// later sweep, whose order differs.
const SESSIONS_PERIOD: SignedDuration = SignedDuration::from_secs(15);

/// How often the rows of agents that are gone are looked for.
const REMOVAL_PERIOD: SignedDuration = SignedDuration::from_mins(5);

/// The longest one sweep takes. It runs inside the loop's transaction, whose lease is 30 seconds; what it did not
/// reach is the next one's.
const SWEEP_TIMEOUT: Duration = Duration::from_secs(15);

/// How many members are asked at once.
const MEMBERS_AT_ONCE: usize = 16;

/// The rows one step removes.
const REMOVAL_BATCH: i64 = 100;

/// A running member of a compute, as its row tells where it is.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EngineMember {
    /// The member.
    pub id: Uuid,
    /// The address its sessions connect to.
    pub address: Option<String>,
    /// What its backend keeps about it.
    pub backend_ref: Option<Value>,
    /// The program certificates it takes, as its row records them; the one who connects reads the word.
    pub admin_trust: Option<String>,
}

/// Ends sessions on an engine.
pub trait EndSessions: Send + Sync {
    /// Ends every open session on `member` that runs as, or for, one of `agents` (principal ids as text), and cancels
    /// its statements. A member that does not answer is reported by the implementation and asked again by the next
    /// sweep; the implementation bounds the time it spends on one.
    fn end<'a>(
        &'a self,
        member: &'a EngineMember,
        agents: &'a HashSet<String>,
    ) -> BoxFuture<'a, ()>;
}

/// Ends the engine sessions of suspended agents until their last token has ended, every 15 seconds. A deleted agent is
/// suspended too.
pub struct SuspendedSessions {
    ender: Arc<dyn EndSessions>,
}

impl SuspendedSessions {
    /// The work over `ender`.
    #[must_use]
    pub fn new(ender: Arc<dyn EndSessions>) -> Self {
        Self { ender }
    }
}

impl std::fmt::Debug for SuspendedSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SuspendedSessions").finish_non_exhaustive()
    }
}

#[derive(sqlx::FromRow)]
struct MemberOf {
    org_id: Uuid,
    #[sqlx(flatten)]
    member: EngineMember,
}

impl Work for SuspendedSessions {
    fn name(&self) -> &'static str {
        "agent.suspended_sessions"
    }

    fn period(&self) -> SignedDuration {
        SESSIONS_PERIOD
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let suspended: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT org_id, agent_id FROM agent_suspensions \
                 WHERE resumed_at IS NULL AND tokens_end_at > to_timestamp($1::bigint / 1000000.0)",
            )
            .bind(past_grace(now))
            .fetch_all(&mut **tx)
            .await?;
            if suspended.is_empty() {
                return Ok(Step::Done);
            }
            let mut agents: BTreeMap<Uuid, HashSet<String>> = BTreeMap::new();
            for (org_id, agent) in suspended {
                agents.entry(org_id).or_default().insert(agent.to_string());
            }
            let organizations: Vec<Uuid> = agents.keys().copied().collect();
            // In another order each time: members that do not answer can use up a sweep's time, and what it did not reach
            // a later one should.
            let members: Vec<MemberOf> = sqlx::query_as(
                "SELECT org_id, id, address, backend_ref, admin_trust FROM compute_members \
                 WHERE org_id = ANY($1) AND state IN ('running', 'draining') \
                 ORDER BY random()",
            )
            .bind(&organizations)
            .fetch_all(&mut **tx)
            .await?;
            let agents: BTreeMap<Uuid, Arc<HashSet<String>>> = agents
                .into_iter()
                .map(|(org_id, ids)| (org_id, Arc::new(ids)))
                .collect();

            let turns = Arc::new(Semaphore::new(MEMBERS_AT_ONCE));
            let mut calls = JoinSet::new();
            for MemberOf { org_id, member } in members {
                let Some(agents) = agents.get(&org_id).map(Arc::clone) else {
                    continue;
                };
                let (ender, turns) = (Arc::clone(&self.ender), Arc::clone(&turns));
                calls.spawn(async move {
                    // The semaphore is never closed.
                    let _turn = turns.acquire_owned().await;
                    ender.end(&member, &agents).await;
                });
            }
            // Past the time, dropping the set ends the calls that still run.
            let _ = tokio::time::timeout(SWEEP_TIMEOUT, async {
                while calls.join_next().await.is_some() {}
            })
            .await;
            Ok(Step::Done)
        })
    }
}

/// Told why one row could not be removed. The rest of the batch goes on, and the row comes again.
pub type Held = Arc<dyn Fn(&str) + Send + Sync>;

/// The removal of what is kept only until an agent's last token has ended, over `store`. `held` is told of each row
/// that could not be removed.
#[must_use]
pub fn removal_work(store: &Store, held: &Held) -> Vec<Arc<dyn Work>> {
    vec![
        Arc::new(LeftLimits {
            store: store.clone(),
            held: Arc::clone(held),
        }),
        Arc::new(DrainedAgents {
            store: store.clone(),
            held: Arc::clone(held),
        }),
    ]
}

/// Removes an agent's limits in a workspace it left, once its last token for it has ended. Until then a compute may
/// still start its statements, and they run under these limits. An agent that was admitted again, or never left, keeps
/// its limits and only loses the time.
#[derive(Clone)]
pub struct LeftLimits {
    store: Store,
    held: Held,
}

impl std::fmt::Debug for LeftLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeftLimits").finish_non_exhaustive()
    }
}

impl LeftLimits {
    /// Settles the limits of `agent` in one workspace, whose time is before `before`. Returns the rows it changed.
    async fn settle(
        &self,
        (org_id, workspace_id, agent): (Uuid, Uuid, Uuid),
        before: i64,
    ) -> Result<u64, StoreError> {
        let mut tenant = self.store.workspace(org_id, workspace_id).await?;
        let mut changed = 0;
        // An admission since the read made a new row, and a later end moved the time: neither matches here.
        for sql in [
            "UPDATE agent_workspace_limits l SET leaves_at = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3 \
               AND leaves_at <= to_timestamp($4::bigint / 1000000.0) \
               AND EXISTS (SELECT FROM role_bindings r WHERE r.org_id = l.org_id \
                             AND r.workspace_id = l.workspace_id AND r.principal_id = l.agent_id)",
            "DELETE FROM agent_workspace_limits \
             WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3 \
               AND leaves_at <= to_timestamp($4::bigint / 1000000.0)",
        ] {
            changed += sqlx::query(sql)
                .bind(org_id)
                .bind(workspace_id)
                .bind(agent)
                .bind(before)
                .execute(&mut *tenant)
                .await?
                .rows_affected();
        }
        tenant.commit().await?;
        Ok(changed)
    }
}

impl Work for LeftLimits {
    fn name(&self) -> &'static str {
        "agent.left_limits"
    }

    fn period(&self) -> SignedDuration {
        REMOVAL_PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let left: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
                "SELECT org_id, workspace_id, agent_id FROM agent_workspace_limits \
                 WHERE leaves_at <= to_timestamp($1::bigint / 1000000.0) \
                 ORDER BY leaves_at LIMIT $2",
            )
            .bind(past_grace(now))
            .bind(REMOVAL_BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let mut removed = 0;
            for row in &left {
                match self.settle(*row, past_grace(now)).await {
                    Ok(changed) => removed += changed,
                    Err(error) => (self.held)(&format!("limits of agent {}: {error}", row.2)),
                }
            }
            Ok(more(left.len(), removed))
        })
    }
}

/// Removes a deleted agent's row for good, with its credentials, limits and suspensions, once its last token has ended.
/// Its principal stays, deactivated: records and other rows name it.
#[derive(Clone)]
pub struct DrainedAgents {
    store: Store,
    held: Held,
}

impl std::fmt::Debug for DrainedAgents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrainedAgents").finish_non_exhaustive()
    }
}

impl DrainedAgents {
    /// Removes one deleted agent. Returns the rows it removed.
    async fn take(&self, org_id: Uuid, agent: Uuid) -> Result<u64, StoreError> {
        let mut tenant = self.store.organization(org_id).await?;
        // A delete is never undone, so what the read found still holds.
        let removed = sqlx::query(
            "DELETE FROM agents WHERE org_id = $1 AND id = $2 AND deleted_at IS NOT NULL",
        )
        .bind(org_id)
        .bind(agent)
        .execute(&mut *tenant)
        .await?
        .rows_affected();
        tenant.commit().await?;
        Ok(removed)
    }
}

impl Work for DrainedAgents {
    fn name(&self) -> &'static str {
        "agent.drained"
    }

    fn period(&self) -> SignedDuration {
        REMOVAL_PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // The limits are asked here, where every workspace's rows show: an organization's transaction sees none.
            let drained: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT a.org_id, a.id FROM agents a \
                 WHERE a.deleted_at IS NOT NULL \
                   AND NOT EXISTS (SELECT FROM agent_suspensions s \
                                   WHERE s.org_id = a.org_id AND s.agent_id = a.id AND s.resumed_at IS NULL \
                                     AND s.tokens_end_at > to_timestamp($1::bigint / 1000000.0)) \
                   AND NOT EXISTS (SELECT FROM agent_workspace_limits l \
                                   WHERE l.org_id = a.org_id AND l.agent_id = a.id) \
                 ORDER BY a.deleted_at LIMIT $2",
            )
            .bind(past_grace(now))
            .bind(REMOVAL_BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let mut removed = 0;
            for (org_id, agent) in &drained {
                match self.take(*org_id, *agent).await {
                    Ok(gone) => removed += gone,
                    Err(error) => (self.held)(&format!("agent {agent}: {error}")),
                }
            }
            Ok(more(drained.len(), removed))
        })
    }
}

/// `now` less [`GRACE`], in microseconds since the epoch: a time before it is past for good.
fn past_grace(now: Timestamp) -> i64 {
    now.as_microsecond() - i64::try_from(GRACE.as_micros()).unwrap_or(0)
}

/// Another step follows a full batch, unless it removed nothing: the same rows would come again.
fn more(found: usize, removed: u64) -> Step {
    if removed > 0 && i64::try_from(found).is_ok_and(|n| n >= REMOVAL_BATCH) {
        Step::More
    } else {
        Step::Done
    }
}
