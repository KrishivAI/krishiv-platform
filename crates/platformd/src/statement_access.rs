// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement routes' access decisions in `platformd` (HQ1-1; queue row J6-C):
//! [`DecisionStatements`], their [`StatementAccess`] over ID1-6's decision.
//!
//! **`RUN` on the compute** ([`StatementAccess::run`]): the compute's path is its workspace's node and its own
//! (`compute/<id>`, owner `owner_principal`), decided by [`decide_many_in`] with [`Verb::Run`]. A workspace `viewer`
//! or above runs (the role gives `RUN` on a compute), as do the compute's owner and a member holding a `RUN` grant
//! on the compute or above it, directly or through a team. An organization admin holds `USE` and `MANAGE` only, so
//! one without a workspace role sees the compute and is refused `403` with the decision's chain, whose last link
//! names the missing `RUN` on `compute/cmp_…`. A member with none of these holds nothing on the compute, so it is
//! not visible (rule 5): `404`, with no chain and no compute id, as for a caller who does not see the workspace or a
//! compute deleted since the route found it by name (hidden means absent). An inactive principal is refused `403`
//! with an empty chain: the authenticator refuses such a principal first, so this is the fallback only, and
//! [`RunDecision`] has no field for the state rule 4 names.
//!
//! **Whether its statements may write** (WR1-a): the caller holds `CREATE CATALOG` on the workspace, which the roles
//! `operator` and `admin` give and `viewer` does not. A service principal is decided by its roles as a person is. The
//! organization admin has no data right, and the decision counts neither role nor row of an agent for it (rule 8),
//! so both only read. It picks the kind of session only: what the statement may write is the grants' decision at the
//! catalog's commit. A viewer with a `WRITE` row on one table writes it through the catalog's own API, not in SQL.
//!
//! **One transaction** *(mine)*: the owner is read `FOR SHARE` and the grants are read in the same workspace
//! transaction. An ownership transfer updates the compute's row, so it cannot commit between the two reads: a
//! transfer to the caller committed with a revoke of its `RUN` row is seen whole or not at all. No route changes
//! `owner_principal` yet (only the insert writes it), so the lock guards the transfer route to come. It also makes
//! the reconcile loop's writes to that compute's row (`claims.rs`, `start.rs`) wait for the length of one decision,
//! once per statement: a short wait, never a refusal. The lock is taken inside a savepoint, and a refusal rolls back
//! to it before its record is counted: the count queues on the caller's counter row of the minute, one row per
//! principal for the whole organization, and a caller looping refused runs would otherwise keep the compute's row
//! share-locked from one refusal to the next and hold off the reconcile loop's start and stop of that compute. A row
//! lock taken in a savepoint is released when the transaction rolls back to it; the decision is already in hand, so
//! the transaction, and with it rule 1's single commit, stay one.
//!
//! **A refusal is recorded** (queue row J6-C-AU): a `403` writes one `denied` record of [`RUN_ACTION`] in the
//! workspace's `audit_records`, in the decision's own transaction, so it commits before the answer is sent; when it
//! cannot be written the answer is `unavailable`, never the `403`. The record names the caller (its kind read from
//! `principals`), the compute (object and `compute_id`), the privilege `RUN`, the answer's code as `reason_class`
//! and the decision's chain, the same JSON the `403` carries. It is counted first ([`count_denial`], the caller,
//! the action, the compute and the reason, cap 10 a minute; then the caller over all objects, cap 100), so a client
//! retrying a refused statement in a loop leaves at most 10 records a minute and one summary. An allowed decision
//! is no record (rule 4: the run is its `query_history` row). A hidden one is recorded by the route's access check
//! ([`krishiv_platform_types::ApiError::hidden_object`]), not here: the caller is told that nothing is there, the
//! workspace's admins that it was refused. An engine's `access:check` is the exception: its caller is a compute, not
//! the refused person, so its hidden decisions are recorded here (`record_hidden`). The record carries the
//! request's token, client, address and support id, as every record of a request does, so the person's report
//! finds its row.
//! An inactive principal's fallback refusal (above) is recorded the same way, reason `permission_denied` and an
//! empty chain: the record cannot tell it from a missing grant, as the answer cannot.
//!
//! **Uncached** *(mine)*: a statement is one decision, read now; neither an allowed nor a refused answer is
//! kept, so a revoke holds from the next statement. A statement that waited for its compute is decided again when the
//! compute serves ([`StatementAccess::run_again`]), before it is submitted, and so is what its request rested on: its
//! token, an agent's settings, a load's volume ([`StatementAccess::still_rests`], `rests`). The replica's 5-second
//! cache ([`krishiv_platform_access::cache::Cache`]) needs the outbox subscription that `serve` does not make yet.
//!
//! **Outside causes**, as the compute routes' (CM-T11): an open install has no plan, spending cap or quota and no
//! organization certificate rows (cloud), so those causes never hold; the operations organization is read again
//! at each call.
//!
//! **Replaced when:** the cloud's admin run state and `org_certificates` answer [`StatementAccess::outside`].
//!
//! **The MCP statements** (`crate::mcp_statements`) ask the same decision through
//! [`DecisionStatements::decide_unrecorded`]: their own record of the statement carries the refusal and its chain, so
//! one refusal is one record. So does the gateway token (`crate::gateway_token`).

use jiff::Timestamp;
use std::sync::Arc;

use krishiv_platform_access::decision::{Decision, Kind, Node, Outcome, Verb};
use krishiv_platform_access::explain::chain;
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::principal_party;
use krishiv_platform_access::read::{decide_many_in, read_in};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, store_cause};
use krishiv_platform_catalog::names;
use krishiv_platform_computes::compute_api::StatementsUnavailable;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    RUN_ACTION, RefusalRecord, RefusedAgain, RestsOn, RunDecision, StatementAccess,
};
use krishiv_platform_computes::statement_token::{capability, unavailable};
use krishiv_platform_computes::statements::{Owner, compute_named};
use krishiv_platform_identity::compute_token::ComputeRun;
use krishiv_platform_identity::statement_token::StatementCompute;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Outcome as RecordOutcome, Party, RecordTable,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, HiddenObject, PlatformId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use crate::run_as::compute_owner;

mod rests;

pub(crate) use rests::{DESCRIBE_TABLE, EXPLAIN};

/// The privilege a refused run lacked.
const RUN_PRIVILEGE: &str = "RUN";

/// The privilege a load lacked on the volume it reads.
const READ_PRIVILEGE: &str = "READ";

/// The right on the workspace whose holder's statements may write.
const MAY_WRITE: Verb = Verb::Create(Kind::Catalog);

/// The statement routes' access over the decision function (see the module documentation).
#[derive(Debug, Clone)]
pub(crate) struct DecisionStatements {
    store: Store,
    clock: Arc<dyn Clock>,
}

impl DecisionStatements {
    /// Over `store`, counting denials in the minutes of `clock` (`serve`'s; a test pins it).
    pub(crate) fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    /// The minute a denial is counted in: the start of the clock's current minute (`count_denial` takes the
    /// caller's clock, not the database's).
    fn denial_minute(&self) -> Timestamp {
        let now = self.clock.now();
        Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now)
    }

    /// The answer to `RUN` as [`StatementAccess::run`] gives it, but nothing is recorded: for a caller that asks
    /// the same question again and again, and records only the first refusal.
    pub(crate) async fn may_run(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let Some((decision, path)) =
            decide_in(&mut tx, caller.principal_id, workspace_id, compute_id)
                .await
                .map_err(|e| failure(&e))?
        else {
            return Ok(RunDecision::Hidden);
        };
        run_decision(&decision, &path)
    }

    /// Whether `caller` is active and holds `RUN` on the workspace's computes at large, so on one that nobody
    /// owns: a workspace role, directly or through a team, or a grant on the workspace.
    pub(crate) async fn runs_in(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let path = compute_path(workspace_id, Uuid::nil(), Uuid::nil());
        let nodes: Vec<Node> = path.iter().map(|named| named.node.clone()).collect();
        let mut decided = decide_many_in(
            &mut tx,
            workspace_id,
            caller.principal_id,
            Verb::Run,
            &[nodes.as_slice()],
        )
        .await
        .map_err(|e| failure(&e))?;
        let Some(decision) = decided.pop() else {
            return Ok(false);
        };
        Ok(matches!(
            run_decision(&decision, &path)?,
            RunDecision::Allowed { .. }
        ))
    }

    /// Records that [`DecisionStatements::runs_in`] refused `caller`. No compute exists yet, so the record names the
    /// workspace and carries no chain.
    pub(crate) async fn record_no_run_in(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        record_denial(
            &mut tx,
            caller.principal_id,
            &Recorder::default(),
            None,
            ErrorCode::PermissionDenied.as_str(),
            Refused::Workspace(workspace_id),
            Some(&serde_json::json!([])),
            self.denial_minute(),
        )
        .await?;
        tx.commit().await.map_err(|e| unrecorded(&e))
    }

    /// The answer to `RUN` for `caller` on the compute `compute_id` of `workspace_id`; hidden when the compute
    /// is gone (deleted since the route found it). A denial's record is written and committed with the decision.
    async fn decide(
        &self,
        caller: &Caller,
        recorder: &Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let mut answer = self
            .decide_and_record(
                &mut tx,
                caller.principal_id,
                recorder,
                None,
                workspace_id,
                compute_id,
            )
            .await?;
        if let RunDecision::Allowed { may_write: writes } = &mut answer {
            *writes = may_write(&mut tx, caller.principal_id, workspace_id)
                .await
                .map_err(|e| failure(&e))?;
        }
        commit(tx, matches!(answer, RunDecision::Denied { .. })).await?;
        Ok(answer)
    }

    /// The answer to `RUN` for the principal `principal_id`, read in `tx`, with a denial's record written there too;
    /// the caller commits with [`commit`] before it answers. `asked` is the session a compute asked about, for the
    /// record.
    pub(crate) async fn decide_and_record(
        &self,
        tx: &mut TenantTx,
        principal_id: Uuid,
        recorder: &Recorder,
        asked: Option<&SessionAsked<'_>>,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        execute(tx, "SAVEPOINT run_decision").await?;
        let decided = decide_in(tx, principal_id, workspace_id, compute_id)
            .await
            .map_err(|e| failure(&e))?;
        self.recorded(tx, decided, principal_id, recorder, asked, compute_id)
            .await
    }

    /// The answer `decided` gives, with a denial's record written in `tx`, which has the savepoint `run_decision` from
    /// before the decision was read.
    async fn recorded(
        &self,
        tx: &mut TenantTx,
        decided: Option<(Decision, Vec<Named>)>,
        principal_id: Uuid,
        recorder: &Recorder,
        asked: Option<&SessionAsked<'_>>,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let Some((decision, path)) = decided else {
            return Ok(RunDecision::Hidden);
        };
        let answer = run_decision(&decision, &path)?;
        if let RunDecision::Denied { chain } = &answer {
            // Release the compute's row before the counter rows are locked (see the module documentation).
            execute(tx, "ROLLBACK TO SAVEPOINT run_decision")
                .await
                .map_err(|e| unrecorded_answer(&e))?;
            record_denial(
                tx,
                principal_id,
                recorder,
                asked,
                ErrorCode::PermissionDenied.as_str(),
                Refused::Compute(compute_id),
                Some(chain),
                self.denial_minute(),
            )
            .await?;
        }
        Ok(answer)
    }

    /// Writes the record of a [`RunDecision::Hidden`] that [`Self::decide_and_record`] answered in `tx`, for a route
    /// whose access check does not write it: as a denial's, with no chain, as the access check writes it.
    pub(crate) async fn record_hidden(
        &self,
        tx: &mut TenantTx,
        principal_id: Uuid,
        recorder: &Recorder,
        asked: Option<&SessionAsked<'_>>,
        compute_id: Uuid,
    ) -> Result<(), ApiError> {
        execute(tx, "ROLLBACK TO SAVEPOINT run_decision")
            .await
            .map_err(|e| unrecorded_answer(&e))?;
        self.record_refused(
            tx,
            principal_id,
            recorder,
            asked,
            ErrorCode::PermissionDenied.as_str(),
            compute_id,
        )
        .await
    }

    /// Writes the record of a `RUN` refused for `reason` before it was decided, in `tx`, which holds no lock yet: as a
    /// denial's, with no chain.
    pub(crate) async fn record_refused(
        &self,
        tx: &mut TenantTx,
        principal_id: Uuid,
        recorder: &Recorder,
        asked: Option<&SessionAsked<'_>>,
        reason: &'static str,
        compute_id: Uuid,
    ) -> Result<(), ApiError> {
        record_denial(
            tx,
            principal_id,
            recorder,
            asked,
            reason,
            Refused::Compute(compute_id),
            None,
            self.denial_minute(),
        )
        .await
    }

    /// The answer to `RUN` for the principal `principal_id` in work that no request asked for, such as a pipeline's
    /// checks: a refusal's record is written and committed with it. No request checked first that the principal is in
    /// the workspace, so this does ([`decide_for_pipeline_in`]).
    pub(crate) async fn decide_for_pipeline(
        &self,
        org_id: Uuid,
        principal_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        execute(&mut tx, "SAVEPOINT run_decision").await?;
        let decided = decide_for_pipeline_in(&mut tx, principal_id, workspace_id, compute_id)
            .await
            .map_err(|e| failure(&e))?;
        let recorder = Recorder::default();
        let answer = self
            .recorded(&mut tx, decided, principal_id, &recorder, None, compute_id)
            .await?;
        self.without_request(tx, answer, principal_id, workspace_id, compute_id)
            .await
    }

    /// The answer to `RUN` for the principal `principal_id` whose request is over, such as a statement that waited for
    /// its compute: the decision its request got, read again, with a refusal's record written and committed with it.
    async fn decide_background(
        &self,
        org_id: Uuid,
        principal_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let recorder = Recorder::default();
        let answer = self
            .decide_and_record(
                &mut tx,
                principal_id,
                &recorder,
                None,
                workspace_id,
                compute_id,
            )
            .await?;
        self.without_request(tx, answer, principal_id, workspace_id, compute_id)
            .await
    }

    /// Ends `tx`, in which `answer` was decided with no request to answer: says whether an allowed principal may write,
    /// and writes the record of a hidden compute.
    async fn without_request(
        &self,
        mut tx: TenantTx,
        mut answer: RunDecision,
        principal_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        match &mut answer {
            RunDecision::Allowed { may_write: writes } => {
                *writes = may_write(&mut tx, principal_id, workspace_id)
                    .await
                    .map_err(|e| failure(&e))?;
            }
            RunDecision::Hidden => {
                self.record_hidden(
                    &mut tx,
                    principal_id,
                    &Recorder::default(),
                    None,
                    compute_id,
                )
                .await?;
            }
            RunDecision::Denied { .. } => {}
        }
        commit(tx, !matches!(answer, RunDecision::Allowed { .. })).await?;
        Ok(answer)
    }

    /// The answer to `RUN` for the principal `principal_id`, with no record of a refusal: the caller writes one.
    pub(crate) async fn decide_unrecorded(
        &self,
        org_id: Uuid,
        principal_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let decision =
            Self::decide_unrecorded_in(&mut tx, principal_id, workspace_id, compute_id).await?;
        tx.commit().await.map_err(|e| failure(&e))?;
        Ok(decision)
    }

    /// [`Self::decide_unrecorded`] in `tx`, a transaction of the workspace.
    pub(crate) async fn decide_unrecorded_in(
        tx: &mut TenantTx,
        principal_id: Uuid,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let decided = decide_in(tx, principal_id, workspace_id, compute_id)
            .await
            .map_err(|e| failure(&e))?;
        match decided {
            Some((decision, path)) => run_decision(&decision, &path),
            None => Ok(RunDecision::Hidden),
        }
    }

    /// The outside causes of the start gate for the organization `org_id` (see the module documentation).
    pub(crate) async fn outside_of(&self, org_id: Uuid) -> Result<Outside, ApiError> {
        let operations = read_operations(&self.store, org_id)
            .await
            .map_err(|e| failure(&e))?;
        Ok(Outside {
            plan: false,
            spending_cap: false,
            quota: false,
            org_certificate_issued: true,
            in_operations_workspace: operations,
        })
    }
}

/// Commits a decision's transaction. `recorded` says that it holds a refusal's record: the record commits before the
/// refusal is sent, and one that did not commit is no refusal.
pub(crate) async fn commit(tx: TenantTx, recorded: bool) -> Result<(), ApiError> {
    tx.commit().await.map_err(|e| {
        if recorded {
            unrecorded(&e)
        } else {
            failure(&e)
        }
    })
}

/// Runs one statement of no result in `tx`.
async fn execute(tx: &mut TenantTx, sql: &'static str) -> Result<(), ApiError> {
    sqlx::query(sql)
        .execute(&mut **tx)
        .await
        .map_err(|e| failure(&StoreError::Database(e)))?;
    Ok(())
}

/// The decision of `RUN` for the principal on the compute, read in `tx`, and the path it was decided on; `None` when
/// the compute is gone.
async fn decide_in(
    tx: &mut TenantTx,
    principal_id: Uuid,
    workspace_id: Uuid,
    compute_id: Uuid,
) -> Result<Option<(Decision, Vec<Named>)>, StoreError> {
    let Some(owner) = compute_owner(tx, compute_id).await? else {
        return Ok(None);
    };
    let path = compute_path(workspace_id, compute_id, owner);
    let nodes: Vec<Node> = path.iter().map(|named| named.node.clone()).collect();
    let mut decided = decide_many_in(
        tx,
        workspace_id,
        principal_id,
        Verb::Run,
        &[nodes.as_slice()],
    )
    .await?;
    Ok(decided.pop().map(|decision| (decision, path)))
}

/// [`decide_in`] for work that no request asked for. A person must be in the workspace, by a membership of their own or
/// a team's, and what an organization's administrator may do by that role is for managing, not for running work: it
/// counts for nothing here. `None` also for a person who is not in the workspace. Another principal has no membership
/// and goes by its grants.
async fn decide_for_pipeline_in(
    tx: &mut TenantTx,
    principal_id: Uuid,
    workspace_id: Uuid,
    compute_id: Uuid,
) -> Result<Option<(Decision, Vec<Named>)>, StoreError> {
    let Some(owner) = compute_owner(tx, compute_id).await? else {
        return Ok(None);
    };
    let path = compute_path(workspace_id, compute_id, owner);
    let nodes: Vec<Node> = path.iter().map(|named| named.node.clone()).collect();
    let mut read = read_in(tx, workspace_id, principal_id, &[nodes.as_slice()]).await?;
    if read.subject.person && !read.subject.member {
        return Ok(None);
    }
    read.subject.org_admin = false;
    let decision = read.decide(workspace_id, &nodes, Verb::Run);
    Ok(Some((decision, path)))
}

/// Whether the principal's statements may write: it holds [`MAY_WRITE`] on the workspace (see the module documentation).
async fn may_write(
    tx: &mut TenantTx,
    principal_id: Uuid,
    workspace_id: Uuid,
) -> Result<bool, StoreError> {
    let root = [Node {
        kind: Kind::Workspace,
        id: workspace_id.to_string(),
        owner: None,
    }];
    let decided = decide_many_in(tx, workspace_id, principal_id, MAY_WRITE, &[&root]).await?;
    Ok(decided
        .first()
        .is_some_and(|d| d.outcome == Outcome::Allowed))
}

/// The session a compute asked about, as the record of its refusal names it. The request's own token is the
/// compute's, so the record holds `token_id` in its place, or none.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionAsked<'a> {
    /// The token the program named; `None` when the compute proved the subject itself.
    pub(crate) token_id: Option<&'a str>,
    /// The session that was about to open.
    pub(crate) session_id: &'a str,
    /// The asking program's certificate fingerprint, as the compute gave it.
    pub(crate) program_sha256: Option<&'a str>,
}

/// What a refused `RUN` was asked on.
#[derive(Debug, Clone, Copy)]
enum Refused {
    Compute(Uuid),
    /// No compute yet: the workspace's computes at large ([`DecisionStatements::runs_in`]).
    Workspace(Uuid),
    /// The volume whose file a load on the compute would read.
    Source {
        volume: Uuid,
        compute: Uuid,
    },
}

/// Counts the refusal and, unless its key's cap is reached this minute, writes its `denied` record, in `tx`
/// (see the module documentation). Any failure is `unavailable`: the `403` is not sent unrecorded.
#[expect(
    clippy::too_many_arguments,
    reason = "the parts of one record; each caller has them apart"
)]
async fn record_denial(
    tx: &mut TenantTx,
    principal_id: Uuid,
    recorder: &Recorder,
    asked: Option<&SessionAsked<'_>>,
    reason: &'static str,
    object: Refused,
    chain: Option<&serde_json::Value>,
    minute: Timestamp,
) -> Result<(), ApiError> {
    let (principal, kind) = principal_party(tx, principal_id)
        .await
        .map_err(|e| unrecorded_answer(&e))?;
    let (object_kind, object_id, privilege, compute) = match object {
        Refused::Compute(id) => {
            let id = ComputeId::from_uuid(id).to_string();
            ("compute", id.clone(), RUN_PRIVILEGE, Some(id))
        }
        Refused::Workspace(id) => {
            let id = WorkspaceId::from_uuid(id).to_string();
            ("workspace", id, RUN_PRIVILEGE, None)
        }
        Refused::Source { volume, compute } => {
            let id = VolumeId::from_uuid(volume).to_string();
            let compute = ComputeId::from_uuid(compute).to_string();
            ("volume", id, READ_PRIVILEGE, Some(compute))
        }
    };
    let id = Uuid::now_v7();
    let denial = Denial::Data {
        principal_id: &principal,
        action: RUN_ACTION,
        object_id: &object_id,
        reason_class: reason,
    };
    if count_denial(tx, &denial, minute, id)
        .await
        .map_err(|e| unrecorded(&e))?
        == Verdict::CountOnly
    {
        return Ok(());
    }
    let chain = chain.map(ToString::to_string);
    let mut record = AuditRecord::new(
        id,
        RecordTable::Workspace,
        RUN_ACTION,
        RecordOutcome::Denied {
            chain: chain.as_deref(),
            reason_class: Some(reason),
        },
    );
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    record.object = Some(audit::Object {
        kind: object_kind,
        id: Some(&object_id),
        name: None,
    });
    record.privilege = Some(privilege);
    record.compute_id = compute.as_deref();
    recorder.fill(&mut record);
    let fingerprint = asked
        .and_then(|asked| asked.program_sha256)
        .map(|sha256| [("program_sha256", sha256)]);
    if let Some(asked) = asked {
        record.token_id = asked.token_id;
        record.session_id = Some(asked.session_id);
    }
    if let Some(details) = &fingerprint {
        record.details = details;
    }
    audit::write_record(tx, &record)
        .await
        .map_err(|e| unrecorded(&e))?;
    Ok(())
}

/// A refusal whose record could not be written: `unavailable`.
fn unrecorded(e: &StoreError) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The service cannot record this refusal right now; try again.",
    )
    .with_cause(store_cause(e))
}

/// [`unrecorded`] for a step that answered an [`ApiError`]: its cause is kept, its text is not.
fn unrecorded_answer(e: &ApiError) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The service cannot record this refusal right now; try again.",
    )
    .with_cause(
        e.cause()
            .cloned()
            .unwrap_or_else(|| Cause::new("a step answered no cause")),
    )
}

/// The path of the compute `compute_id` of `workspace_id`, owned by `owner`, with the nodes' wire ids.
pub(crate) fn compute_path(workspace_id: Uuid, compute_id: Uuid, owner: Uuid) -> Vec<Named> {
    vec![
        Named {
            node: Node {
                kind: Kind::Workspace,
                id: workspace_id.to_string(),
                owner: None,
            },
            wire: WorkspaceId::from_uuid(workspace_id).to_string(),
        },
        Named {
            node: Node {
                kind: Kind::Compute,
                id: compute_id.to_string(),
                owner: Some(owner),
            },
            wire: ComputeId::from_uuid(compute_id).to_string(),
        },
    ]
}

/// The route's answer for a decision over `path`.
pub(crate) fn run_decision(decision: &Decision, path: &[Named]) -> Result<RunDecision, ApiError> {
    match decision.outcome {
        // Whether it may write is asked apart: the compute's path does not say it.
        Outcome::Allowed => Ok(RunDecision::Allowed { may_write: false }),
        Outcome::Hidden => Ok(RunDecision::Hidden),
        // An inactive principal's state is dropped here: the authenticator refuses it first, so this arm is the
        // fallback only, and `RunDecision` carries no field for the state.
        Outcome::Denied | Outcome::Inactive(_) => {
            let links = chain(decision, path);
            let chain = serde_json::to_value(links).map_err(|_| {
                ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
                    .with_cause("the denial chain cannot be written as JSON")
            })?;
            Ok(RunDecision::Denied { chain })
        }
    }
}

pub(crate) fn failure(e: &StoreError) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(store_cause(e))
}

impl StatementAccess for DecisionStatements {
    fn name_key(&self, name: &str) -> String {
        names::name_key(name)
    }

    fn run<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(self.decide(caller, recorder, workspace_id, compute_id))
    }

    fn record_hidden<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            let mut tx = self
                .store
                .workspace(caller.org_id, workspace_id)
                .await
                .map_err(|e| failure(&e))?;
            record_denial(
                &mut tx,
                caller.principal_id,
                recorder,
                None,
                ErrorCode::PermissionDenied.as_str(),
                Refused::Compute(compute_id),
                Some(&serde_json::json!([])),
                self.denial_minute(),
            )
            .await?;
            tx.commit().await.map_err(|e| unrecorded(&e))
        })
    }

    fn run_again<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        let (org, principal, workspace) = (owner.org_id, owner.principal, owner.workspace_id);
        match record {
            RefusalRecord::Decision => {
                Box::pin(self.decide_background(org, principal, workspace, compute_id))
            }
            // Only a read-only call records its own end, so nothing asks here whether it may write.
            RefusalRecord::Caller => {
                Box::pin(self.decide_unrecorded(org, principal, workspace, compute_id))
            }
        }
    }

    fn still_rests<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        rests: &'a RestsOn,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>> {
        Box::pin(self.refused_since(owner, compute_id, rests, record))
    }

    fn record_refusal<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        reason: &'static str,
        chain: Option<&'a serde_json::Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            let mut tx = self
                .store
                .workspace(owner.org_id, owner.workspace_id)
                .await
                .map_err(|e| unrecorded(&e))?;
            record_denial(
                &mut tx,
                owner.principal,
                &Recorder::default(),
                None,
                reason,
                Refused::Compute(compute_id),
                chain,
                self.denial_minute(),
            )
            .await?;
            commit(tx, true).await
        })
    }

    fn outside(&self, org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(self.outside_of(org_id))
    }
}

/// The `404` of a compute the path names: no live one has the name, or the caller may not see it.
fn unseen() -> ApiError {
    ApiError::unseen_name(ComputeId::KIND.name, "RUN")
}

/// The compute token route's `RUN` (identity section 3a rule 4): the same decision and the same record of a refusal
/// as a statement's, on the compute the path names.
impl ComputeRun for DecisionStatements {
    fn run<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute: &'a str,
    ) -> BoxFuture<'a, Result<Uuid, ApiError>> {
        Box::pin(async move {
            let key = names::name_key(compute);
            let (id, _) = compute_named(&self.store, caller.org_id, workspace_id, &key)
                .await
                .map_err(|e| failure(&e))?
                .ok_or_else(unseen)?;
            match self.require_run(caller, recorder, workspace_id, id).await {
                Ok(()) => Ok(id),
                // The path gave a name, so the refusal does not say that a compute has it.
                Err(refused) if refused.hides().is_some() => Err(unseen()),
                Err(refused) => Err(refused),
            }
        })
    }
}

/// The statement token route's `RUN` and statement surface (HQ14-1): the decision as [`ComputeRun`]'s, on the
/// compute's id, then the compute's `statements` as its read words it ([`capability`]). No member reports a
/// statement surface yet, so an allowed caller is answered `409` with the reason; the endpoint comes with the
/// member's statement surface (RT2-g).
impl StatementCompute for DecisionStatements {
    fn surface<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<String, ApiError>> {
        Box::pin(async move {
            self.require_run(caller, recorder, workspace_id, compute_id)
                .await?;
            let (kind, backend, serving) =
                read_surface(&self.store, caller.org_id, workspace_id, compute_id)
                    .await
                    .map_err(|e| failure(&e))?
                    .ok_or_else(ApiError::not_found)?;
            // `capability` names a reason for every compute until a member reports its statement surface.
            let reason = capability(&kind, &backend, serving)
                .reason
                .unwrap_or(StatementsUnavailable::EngineHasNoStatements);
            Err(unavailable(reason))
        })
    }
}

impl DecisionStatements {
    /// `RUN` for `caller` on the compute `id`: `404` when hidden, `403` with the decision's chain when refused.
    async fn require_run(
        &self,
        caller: &Caller,
        recorder: &Recorder,
        workspace_id: Uuid,
        id: Uuid,
    ) -> Result<(), ApiError> {
        match self.decide(caller, recorder, workspace_id, id).await? {
            RunDecision::Allowed { .. } => Ok(()),
            RunDecision::Hidden => Err(ApiError::hidden_object(HiddenObject {
                kind: ComputeId::KIND.name,
                id: Some(ComputeId::from_uuid(id).to_string()),
                privilege: "RUN",
            })),
            RunDecision::Denied { chain } => Err(ApiError::permission_denied(
                "You cannot run queries on this compute. Ask your admin for access to it.",
                chain,
            )),
        }
    }
}

/// The live compute's `kind` and `backend`, and whether a running member takes sessions; `None` when it is gone.
async fn read_surface(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    compute_id: Uuid,
) -> Result<Option<(String, String, bool)>, StoreError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT c.kind, c.backend, EXISTS (SELECT 1 FROM compute_members m \
             WHERE m.org_id = c.org_id AND m.workspace_id = c.workspace_id AND m.compute_id = c.id \
               AND m.state = 'running' AND m.accepts_new) \
         FROM computes c \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3 AND c.deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(compute_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(row)
}

/// Whether the organization is the operations organization.
async fn read_operations(store: &Store, org_id: Uuid) -> Result<bool, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM organizations WHERE id = $1")
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(kind.as_deref() == Some("operations"))
}

#[cfg(test)]
mod tests {
    use krishiv_platform_access::decision::{How, Link, Role, State, Subject, decide};

    use super::*;
    use krishiv_platform_types::clock::SystemClock;

    fn ids() -> (Uuid, Uuid, Uuid) {
        (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7())
    }

    #[test]
    fn allowed_and_hidden_carry_no_chain() -> Result<(), ApiError> {
        let (ws, cmp, owner) = ids();
        let path = compute_path(ws, cmp, owner);
        for (outcome, want) in [
            (Outcome::Allowed, RunDecision::Allowed { may_write: false }),
            (Outcome::Hidden, RunDecision::Hidden),
        ] {
            let decision = Decision {
                outcome,
                chain: Vec::new(),
            };
            assert_eq!(run_decision(&decision, &path)?, want);
        }
        Ok(())
    }

    /// Operators and admins write, and a member with the right by name; viewers, plain members, organization admins and
    /// agents, whatever role the store holds for them, do not.
    #[test]
    fn only_an_operators_or_admins_statements_write() {
        let (ws, principal, _) = ids();
        let root = [Node {
            kind: Kind::Workspace,
            id: ws.to_string(),
            owner: None,
        }];
        let subject = |role: Option<Role>, agent: bool, org_admin: bool| Subject {
            id: principal,
            state: State::Active,
            teams: Vec::new(),
            org_admin,
            member: true,
            own_member: true,
            roles: role.map(|r| (r, principal)).into_iter().collect(),
            agent,
            person: !agent,
        };
        for (role, agent, org_admin, writes) in [
            (Some(Role::Admin), false, false, true),
            (Some(Role::Operator), false, false, true),
            (Some(Role::Viewer), false, false, false),
            (None, false, false, false),
            (None, false, true, false),
            (Some(Role::Admin), true, false, false),
            (Some(Role::Operator), true, false, false),
        ] {
            let decision = decide(&subject(role, agent, org_admin), &root, &[], MAY_WRITE);
            assert_eq!(
                decision.outcome == Outcome::Allowed,
                writes,
                "{role:?}, agent {agent}, organization admin {org_admin}"
            );
        }
    }

    /// The refusal names the right: the missing link is `RUN` on the compute, by its wire id.
    #[test]
    fn a_denial_names_run_on_the_compute() -> Result<(), ApiError> {
        let (ws, cmp, owner) = ids();
        let path = compute_path(ws, cmp, owner);
        let decision = Decision {
            outcome: Outcome::Denied,
            chain: vec![
                Link {
                    on: 0,
                    verb: Verb::Use,
                    at: 0,
                    how: How::Member,
                    expires_at: None,
                },
                Link {
                    on: 1,
                    verb: Verb::Run,
                    at: 1,
                    how: How::Missing,
                    expires_at: None,
                },
            ],
        };
        let chain = match run_decision(&decision, &path)? {
            RunDecision::Denied { chain } => chain,
            other => {
                return Err(ApiError::new(
                    ErrorCode::Internal,
                    format!("a denial answered {other:?}"),
                ));
            }
        };
        assert_eq!(
            chain,
            serde_json::json!([
                {"object": format!("workspace/{}", WorkspaceId::from_uuid(ws)), "verb": "USE", "held_by": "member"},
                {"object": format!("compute/{}", ComputeId::from_uuid(cmp)), "verb": "RUN", "held_by": "missing"},
            ])
        );
        Ok(())
    }

    /// A compute that is not there (deleted since the route found it by name) is hidden, without a decision;
    /// an organization with no row is not the operations one, and no other outside cause holds.
    #[tokio::test]
    async fn a_missing_compute_is_hidden_and_nothing_outside_holds()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let access = DecisionStatements::new(db.store.clone(), Arc::new(SystemClock));
        let caller = Caller {
            org_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
        };
        let decided = StatementAccess::run(
            &access,
            &caller,
            &Recorder::default(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(decided, RunDecision::Hidden);
        let outside = access.outside(caller.org_id).await?;
        assert_eq!(
            outside,
            Outside {
                plan: false,
                spending_cap: false,
                quota: false,
                org_certificate_issued: true,
                in_operations_workspace: false,
            }
        );
        Ok(())
    }

    /// The second answer for a statement that waited is the rights of that moment: an operator's may write, a
    /// viewer's only reads, and with no role left the compute is hidden and the refusal is recorded.
    #[tokio::test]
    async fn a_statement_that_waited_is_asked_again_with_the_rights_of_now()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let (org, ws, compute, person) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let owner = Owner {
            org_id: org,
            workspace_id: ws,
            principal: person,
        };
        let label = format!("w{}", ws.simple());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', 'Mira', 'mira', 'mira@example.com', 'mira@example.com', 'active')",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, 'etl', 'etl', 'etlaaaaaaaaaaaaaaaaaaaaaaa', 'shared', 'small', 'sql', 'local', \
             '4.1', $4, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(compute)
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let access = DecisionStatements::new(db.store.clone(), Arc::new(SystemClock));
        for (role, expected) in [
            (Some("operator"), RunDecision::Allowed { may_write: true }),
            (Some("viewer"), RunDecision::Allowed { may_write: false }),
            (None, RunDecision::Hidden),
        ] {
            let mut tx = db.store.workspace(org, ws).await?;
            sqlx::query("DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2")
                .bind(ws)
                .bind(person)
                .execute(&mut *tx)
                .await?;
            if let Some(role) = role {
                sqlx::query(
                    "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                     VALUES ($1, $2, $3, $4, $3)",
                )
                .bind(org)
                .bind(ws)
                .bind(person)
                .bind(role)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            let decided = access
                .run_again(&owner, compute, RefusalRecord::Decision)
                .await?;
            assert_eq!(decided, expected, "{role:?}");
            // The same answer, without a record and without the right to write.
            let unrecorded = access
                .run_again(&owner, compute, RefusalRecord::Caller)
                .await?;
            let expected = match expected {
                RunDecision::Allowed { .. } => RunDecision::Allowed { may_write: false },
                refused => refused,
            };
            assert_eq!(unrecorded, expected, "{role:?}");
        }
        let mut admin = db.connect_admin().await?;
        let refused: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_records \
             WHERE workspace_id = $1 AND action = 'compute.run' AND outcome = 'denied'",
        )
        .bind(ws)
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(refused, 1);

        // A kept refusal is recorded as it was, with no role read again.
        let chain = serde_json::json!([{"missing": "RUN"}]);
        access
            .record_refusal(&owner, compute, "kept", Some(&chain))
            .await?;
        let kept: Vec<(String, Option<serde_json::Value>)> = sqlx::query_as(
            "SELECT outcome, chain FROM audit_records \
             WHERE workspace_id = $1 AND action = 'compute.run' AND reason_class = 'kept'",
        )
        .bind(ws)
        .fetch_all(&mut admin)
        .await?;
        assert_eq!(kept, [("denied".to_owned(), Some(chain))]);
        // It names the person and the compute that the decision's own record names.
        let named: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT (principal_id, object_kind, object_id)) FROM audit_records \
             WHERE workspace_id = $1 AND action = 'compute.run'",
        )
        .bind(ws)
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(named, 1);

        // An administrator of the organization who is no member, with `RUN` on the compute: their statement that waited
        // still runs. Work that no request asked for does not go by that role.
        let mut tx = db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
            .bind(person)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'compute', $3, 'RUN', '', $4, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(compute.to_string())
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let again = access
            .run_again(&owner, compute, RefusalRecord::Decision)
            .await?;
        assert_eq!(again, RunDecision::Allowed { may_write: false });
        let unasked = access.decide_for_pipeline(org, person, ws, compute).await?;
        assert_eq!(unasked, RunDecision::Hidden);
        Ok(())
    }

    /// A refusal whose record cannot be written (no day partition of `audit_records` takes it) is `unavailable`,
    /// never a `403` sent unrecorded.
    #[tokio::test]
    async fn an_unrecorded_refusal_is_unavailable() -> Result<(), Box<dyn std::error::Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        let label = format!("w{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut admin = db.connect_admin().await?;
        let days: Vec<String> = sqlx::query_scalar(
            "SELECT inhrelid::regclass::text FROM pg_inherits WHERE inhparent = 'audit_records'::regclass",
        )
        .fetch_all(&mut admin)
        .await?;
        for day in days {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE audit_records DETACH PARTITION {day}"
            )))
            .execute(&mut admin)
            .await?;
        }
        let mut tx = db.store.workspace(org, ws).await?;
        let refused = record_denial(
            &mut tx,
            Uuid::new_v4(),
            &Recorder::default(),
            None,
            ErrorCode::PermissionDenied.as_str(),
            Refused::Compute(Uuid::new_v4()),
            Some(&serde_json::json!([])),
            DecisionStatements::new(db.store.clone(), Arc::new(SystemClock)).denial_minute(),
        )
        .await;
        // The insert is the step that failed: no day partition takes the row (Postgres answers 23514).
        assert!(
            matches!(&refused, Err(e) if e.code() == ErrorCode::Unavailable
                && e.cause().is_some_and(|c| c.as_str().contains("SQLSTATE 23514"))),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn an_inactive_principal_is_refused_with_an_empty_chain() -> Result<(), ApiError> {
        let (ws, cmp, owner) = ids();
        let decision = Decision {
            outcome: Outcome::Inactive(State::Deactivated),
            chain: Vec::new(),
        };
        assert_eq!(
            run_decision(&decision, &compute_path(ws, cmp, owner))?,
            RunDecision::Denied {
                chain: serde_json::json!([])
            }
        );
        Ok(())
    }

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = failure(&StoreError::Database(sqlx::Error::RowNotFound));
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("database: no row where one was expected")
        );
    }
}
