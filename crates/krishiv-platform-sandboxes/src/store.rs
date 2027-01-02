// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the manager writes down: the callers' side in a workspace's transaction, the loop's under a claim.
//!
//! A pass of the loop reads, acts and writes. It **claims** a row for [`CLAIM`] ([`claim`]), acts on the backend with
//! no transaction open, and writes under a **fence** ([`fence`]): the write happens only while the claim's epoch is
//! still the row's, so a manager that was away for longer than its claim changes nothing. The fence locks the row and
//! reads it again, because a caller may have stopped or kept the sandbox in between.
//!
//! `check_at` says when a row is next looked at. The loop finds its rows through the cross-organization role with no
//! holder set; every write sets the row's own organization and workspace first.

use std::collections::BTreeSet;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::operation::{self, Outcome, Scope};
use krishiv_platform_api::sandboxes::{
    CreateSandbox, RequestedBy, SandboxKey, SandboxOwner, SandboxProblem, StopReason,
};
use krishiv_platform_sandbox_backend::{Profile, SandboxRef};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as AuditOutcome, Party, PrincipalKind, RecordTable,
    write_held_record, write_record,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, OperationId, OrgId, PlatformId, SandboxId, WorkspaceId,
};
use krishiv_sandbox_protocol::{End, FileName};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::row::{self, Row, micros};
use crate::state::{self, Event, NotTaken};

/// How long a claim holds without a write that renews it. Longer than the slowest call to a backend.
pub const CLAIM: SignedDuration = SignedDuration::from_secs(60);

/// How long a checked insert may wait for its commit.
const COMMIT_WITHIN: Duration = Duration::from_secs(5);

/// How many due rows one look tries for a claim, before it says that there is none.
const CANDIDATES: i64 = 16;

/// A sandbox and the caller's decisions about it, ready to be written down.
#[derive(Debug)]
pub struct NewRow<'a> {
    /// The request.
    pub request: &'a CreateSandbox,
    /// The network policy it resolved to.
    pub network_policy: &'a Value,
    /// How long it may idle.
    pub idle_limit_s: Option<i32>,
    /// When it ends whatever it does.
    pub hard_limit_at: Timestamp,
    /// Whether that is the task's own timeout.
    pub deadline: bool,
    /// The end of the first lease.
    pub lease_until: Timestamp,
    /// The manager that took the request. It alone has the request's secrets, so its claim starts with the row.
    pub manager: Uuid,
}

/// What became of an insert.
#[derive(Debug)]
pub enum Inserted {
    /// The row is written and claimed by the manager that wrote it.
    New(Claim, Box<Row>),
    /// The id is the same request's, made before.
    Known(Box<Row>),
    /// The id belongs to something else.
    Taken,
    /// The caller's hold ended first: nothing is written.
    Late,
}

/// Writes a requested sandbox, its audit record and the claim of the manager that took the request, in one
/// transaction.
///
/// # Errors
/// [`StoreError`]; nothing is written then.
pub async fn insert(
    store: &Store,
    new: &NewRow<'_>,
    now: Timestamp,
) -> Result<Inserted, StoreError> {
    let request = new.request;
    let key = request.key();
    let owner = row::owner(&request.owner);
    let (owner_id, kind) = match request.owner {
        SandboxOwner::Person(id) => (id.to_string(), PrincipalKind::Person),
        SandboxOwner::ServicePrincipal(id) => (id.to_string(), PrincipalKind::Service),
    };
    let by = row::requested_by(&request.requested_by);
    let mut tx = store
        .workspace(key.org.as_uuid(), key.workspace.as_uuid())
        .await?;
    let written = sqlx::query!(
        r#"INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, compute_id,
               cpu_millis, memory_bytes, disk_bytes, network_policy, state_since, lease_until, last_activity_at,
               idle_limit_s, hard_limit_at, hard_limit_is_deadline, check_at, claim_owner, claim_until, claim_epoch,
               created_at, updated_at, results)
           VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7, $8, $9, $10, $11::text::jsonb,
               to_timestamp($12::bigint / 1000000.0), to_timestamp($13::bigint / 1000000.0),
               to_timestamp($12::bigint / 1000000.0), $14, to_timestamp($15::bigint / 1000000.0), $16,
               to_timestamp($12::bigint / 1000000.0), $17,
               to_timestamp(($12::bigint + $18::bigint) / 1000000.0), 1,
               to_timestamp($12::bigint / 1000000.0), to_timestamp($12::bigint / 1000000.0), $19::text::jsonb)
           ON CONFLICT DO NOTHING"#,
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
        row::profile_word(request.profile),
        owner,
        by.to_string(),
        request.compute.map(|c| c.as_uuid()),
        i64::from(request.size.cpu_millis),
        bytes(request.size.memory_bytes)?,
        bytes(request.size.disk_bytes)?,
        new.network_policy.to_string(),
        now.as_microsecond(),
        new.lease_until.as_microsecond(),
        new.idle_limit_s,
        new.hard_limit_at.as_microsecond(),
        new.deadline,
        new.manager,
        micros(CLAIM)?,
        row::results(&request.results).to_string(),
    )
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    // An id of another workspace conflicts too, and is not seen here: it is taken, and no more is said.
    let Some(row) = row::read(&mut tx, &key).await? else {
        tx.rollback().await?;
        return Ok(Inserted::Taken);
    };
    if !written {
        tx.rollback().await?;
        return Ok(if row.owner == owner && row.requested_by == by {
            Inserted::Known(Box::new(row))
        } else {
            Inserted::Taken
        });
    }
    let id = key.id.to_string();
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        "sandbox.create",
        AuditOutcome::Allowed,
    );
    record.principal = Some(Party {
        id: &owner_id,
        name: None,
        kind,
    });
    record.object = Some(object(&id));
    let details = [("profile", row::profile_word(request.profile))];
    record.details = &details;
    write_record(&mut tx, &record).await?;
    if let Some(end) = request.not_after
        && !in_time(&mut tx, end).await?
    {
        tx.rollback().await?;
        return Ok(Inserted::Late);
    }
    tx.commit().await?;
    Ok(Inserted::New(
        Claim {
            key,
            owner: new.manager,
            epoch: 1,
        },
        Box::new(row),
    ))
}

/// Whether `end` is still to come, asked last in a transaction: one whose client stands still is ended by the database
/// after [`COMMIT_WITHIN`]. The commit comes after the check, so it can end later than `end`: by that time and by what
/// the commit itself takes.
async fn in_time(tx: &mut TenantTx, end: Timestamp) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT clock_timestamp() < to_timestamp($1::bigint / 1000000.0) \
         FROM set_config('idle_in_transaction_session_timeout', $2, true)",
    )
    .bind(end.as_microsecond())
    .bind(COMMIT_WITHIN.as_millis().to_string())
    .fetch_one(&mut **tx)
    .await?)
}

/// Reads a sandbox for a caller.
///
/// # Errors
/// As [`row::read`].
pub async fn get(store: &Store, key: &SandboxKey) -> Result<Option<Row>, StoreError> {
    let mut tx = tenant(store, key).await?;
    let row = row::read(&mut tx, key).await?;
    tx.rollback().await?;
    Ok(row)
}

/// What became of a caller's change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// It is written.
    Yes,
    /// The sandbox is ending or has ended.
    Ended,
    /// There is none.
    NotFound,
}

/// Extends the caller's lease to `until`. A lease never gets shorter: two keeps may arrive in the other order.
///
/// # Errors
/// [`StoreError`].
pub async fn keep(
    store: &Store,
    key: &SandboxKey,
    now: Timestamp,
    until: Timestamp,
) -> Result<Changed, StoreError> {
    let mut tx = tenant(store, key).await?;
    let written = sqlx::query!(
        "UPDATE sandboxes SET lease_until = greatest(lease_until, to_timestamp($4::bigint / 1000000.0)),
             last_keep_at = greatest(last_keep_at, to_timestamp($5::bigint / 1000000.0)), version = version + 1,
             updated_at = to_timestamp($5::bigint / 1000000.0)
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('requested', 'starting', 'running')",
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
        until.as_microsecond(),
        now.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    changed(tx, key, written).await
}

/// Changes the compute of a sandbox that has one, and has the loop look at it at once, so that it gets its token.
///
/// # Errors
/// [`StoreError`].
pub async fn set_compute(
    store: &Store,
    key: &SandboxKey,
    compute: ComputeId,
    now: Timestamp,
) -> Result<Changed, StoreError> {
    let mut tx = tenant(store, key).await?;
    let written = sqlx::query!(
        "UPDATE sandboxes SET compute_id = $4, check_at = to_timestamp($5::bigint / 1000000.0),
             version = version + 1, updated_at = to_timestamp($5::bigint / 1000000.0)
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('requested', 'starting', 'running')
             AND compute_id IS NOT NULL",
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
        compute.as_uuid(),
        now.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    changed(tx, key, written).await
}

/// Writes that the sandbox is to end, with its audit record, and has the loop look at it at once. One that is ending
/// or has ended stays as it is.
///
/// # Errors
/// [`StoreError`].
pub async fn stop(
    store: &Store,
    key: &SandboxKey,
    reason: StopReason,
    now: Timestamp,
) -> Result<Changed, StoreError> {
    let mut tx = tenant(store, key).await?;
    let stopped = stop_in(&mut tx, key, reason, now).await?;
    if stopped {
        let id = key.id.to_string();
        let details = [("reason", row::stop_word(reason))];
        write_record(&mut tx, &stop_record(&id, &details)).await?;
    }
    changed(tx, key, u64::from(stopped)).await
}

/// Writes that the sandbox is to end, in the caller's transaction, which also writes the audit record. `false`: it
/// is ending or has ended, and stays as it is.
///
/// # Errors
/// [`StoreError::Database`].
pub async fn stop_in(
    tx: &mut PgConnection,
    key: &SandboxKey,
    reason: StopReason,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let written = sqlx::query!(
        "UPDATE sandboxes SET state = 'stopping', stop_reason = $4,
             state_since = to_timestamp($5::bigint / 1000000.0), check_at = to_timestamp($5::bigint / 1000000.0),
             version = version + 1, updated_at = to_timestamp($5::bigint / 1000000.0)
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('requested', 'starting', 'running')",
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
        row::stop_word(reason),
        now.as_microsecond(),
    )
    .execute(tx)
    .await?
    .rows_affected();
    Ok(written == 1)
}

/// Locks the sandbox's row in the caller's transaction and reads it. `None`: there is no such sandbox.
///
/// # Errors
/// [`StoreError`].
pub async fn lock(tx: &mut PgConnection, key: &SandboxKey) -> Result<Option<Row>, StoreError> {
    sqlx::query!(
        "SELECT id FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
    )
    .fetch_optional(&mut *tx)
    .await?;
    // A statement of its own: it sees what was written while the first one waited for the lock.
    row::read(tx, key).await
}

/// Leaves the operation of a person's stop on the row, which the caller has locked. The manager ends it with the
/// sandbox ([`end_operation`]).
///
/// # Errors
/// [`StoreError::Database`]; [`StoreError::Refused`] when the row names an operation already.
pub async fn name_operation(
    tx: &mut PgConnection,
    key: &SandboxKey,
    id: OperationId,
    gone: Option<OperationId>,
) -> Result<(), StoreError> {
    let written = sqlx::query!(
        "UPDATE sandboxes SET operation_id = $4
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND (operation_id IS NULL OR operation_id = $5)",
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
        id.as_uuid(),
        gone.map(|gone| gone.as_uuid()),
    )
    .execute(tx)
    .await?
    .rows_affected();
    if written == 1 {
        Ok(())
    } else {
        Err(StoreError::Refused(
            "a sandbox already names the operation that stops it".to_owned(),
        ))
    }
}

/// Ends the operation of a person's stop, with its audit record: the sandbox is destroyed. Under the application
/// role, in the workspace's own transaction. An operation that has ended, or is gone, stays as it is, so a pass that
/// was cut short after this may come again.
///
/// # Errors
/// [`StoreError`].
pub async fn end_operation(
    store: &Store,
    key: &SandboxKey,
    id: OperationId,
) -> Result<(), StoreError> {
    let mut tx = tenant(store, key).await?;
    let scope = Scope::Workspace(key.workspace.as_uuid());
    let outcome = Outcome::Succeeded(None);
    let ended = match operation::finish(&mut tx, scope, id, &outcome).await {
        Ok(ended) => ended,
        Err(e) if matches!(e.code(), ErrorCode::NotReady | ErrorCode::NotFound) => {
            tx.rollback().await?;
            return Ok(());
        }
        Err(e) => return Err(refused(&e)),
    };
    record_operation_end(&mut tx, scope, &ended, &outcome, None)
        .await
        .map_err(|e| refused(&e))?;
    tx.commit().await
}

fn refused(error: &ApiError) -> StoreError {
    StoreError::Refused(format!(
        "the operation of a sandbox's stop was not ended: {}",
        error.message()
    ))
}

async fn tenant(store: &Store, key: &SandboxKey) -> Result<TenantTx, StoreError> {
    store
        .workspace(key.org.as_uuid(), key.workspace.as_uuid())
        .await
}

async fn changed(mut tx: TenantTx, key: &SandboxKey, written: u64) -> Result<Changed, StoreError> {
    if written == 1 {
        tx.commit().await?;
        return Ok(Changed::Yes);
    }
    let there = sqlx::query_scalar!(
        r#"SELECT true AS "there!" FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 AND id = $3"#,
        key.org.as_uuid(),
        key.workspace.as_uuid(),
        key.id.as_uuid(),
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(if there.is_some() {
        Changed::Ended
    } else {
        Changed::NotFound
    })
}

/// One manager's right to act on one sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    /// The sandbox.
    pub key: SandboxKey,
    owner: Uuid,
    epoch: i64,
}

/// Claims one due sandbox for `manager`, if there is one that no other manager is at work on.
///
/// # Errors
/// [`StoreError`].
pub async fn claim(
    store: &Store,
    manager: Uuid,
    now: Timestamp,
) -> Result<Option<Claim>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let due = sqlx::query!(
        "SELECT org_id, workspace_id, id FROM sandboxes
         WHERE state NOT IN ('destroyed', 'refused') AND check_at <= to_timestamp($1::bigint / 1000000.0)
             AND (claim_until IS NULL OR claim_until <= to_timestamp($1::bigint / 1000000.0))
         ORDER BY check_at, id LIMIT $2",
        now.as_microsecond(),
        CANDIDATES,
    )
    .fetch_all(&mut *tx)
    .await?;
    for d in due {
        let key = SandboxKey {
            org: OrgId::from_uuid(d.org_id),
            workspace: WorkspaceId::from_uuid(d.workspace_id),
            id: SandboxId::from_uuid(d.id),
        };
        hold(&mut tx, Some(&key)).await?;
        // The conditions again, under the row's lock: another manager may have had it since.
        let epoch = sqlx::query_scalar!(
            "UPDATE sandboxes SET claim_owner = $4, claim_epoch = claim_epoch + 1,
                 claim_until = to_timestamp(($5::bigint + $6::bigint) / 1000000.0)
             WHERE (org_id, workspace_id, id) IN (
                 SELECT org_id, workspace_id, id FROM sandboxes
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state NOT IN ('destroyed', 'refused')
                     AND check_at <= to_timestamp($5::bigint / 1000000.0)
                     AND (claim_until IS NULL OR claim_until <= to_timestamp($5::bigint / 1000000.0))
                 FOR UPDATE SKIP LOCKED)
             RETURNING claim_epoch",
            d.org_id,
            d.workspace_id,
            d.id,
            manager,
            now.as_microsecond(),
            micros(CLAIM)?,
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(epoch) = epoch {
            tx.commit().await?;
            return Ok(Some(Claim {
                key,
                owner: manager,
                epoch,
            }));
        }
    }
    tx.rollback().await?;
    Ok(None)
}

/// Opens the write step of a pass: renews the claim for [`CLAIM`] from `now`, locks the row and reads it again.
/// `None` when the claim is another manager's by now; the pass ends there and writes nothing.
///
/// # Errors
/// [`StoreError`].
pub async fn fence(
    store: &Store,
    claim: &Claim,
    now: Timestamp,
) -> Result<Option<Fenced>, StoreError> {
    let mut tx = store.cross_organization().await?;
    hold(&mut tx, Some(&claim.key)).await?;
    // A manager that hangs with the row locked would keep every other one off it for good.
    sqlx::query!(
        "SELECT set_config('idle_in_transaction_session_timeout', $1, true) AS idle",
        CLAIM.as_millis().to_string(),
    )
    .fetch_one(&mut *tx)
    .await?;
    let held = sqlx::query_scalar!(
        "UPDATE sandboxes SET claim_until = to_timestamp(($6::bigint + $7::bigint) / 1000000.0)
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND claim_owner = $4 AND claim_epoch = $5
         RETURNING claim_epoch",
        claim.key.org.as_uuid(),
        claim.key.workspace.as_uuid(),
        claim.key.id.as_uuid(),
        claim.owner,
        claim.epoch,
        now.as_microsecond(),
        micros(CLAIM)?,
    )
    .fetch_optional(&mut *tx)
    .await?;
    let row = match held {
        Some(_) => row::read(&mut tx, &claim.key).await?,
        None => None,
    };
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    Ok(Some(Fenced { tx, row, now }))
}

/// The write step of a pass: the row is locked, and the claim holds until the transaction ends.
#[derive(Debug)]
pub struct Fenced {
    tx: CrossOrgTx,
    row: Row,
    now: Timestamp,
}

/// What [`Fenced::admit`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admitted {
    /// The backend is written down: ask it.
    Yes,
    /// Its owner has as many sessions as one person may.
    OwnerFull,
    /// Its workspace has as many sessions as it may.
    WorkspaceFull,
}

/// How many sessions may live at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    /// Of one principal, in all workspaces of the organization.
    pub owner: u32,
    /// Of one workspace.
    pub workspace: u32,
}

impl Fenced {
    /// The row as it is now, with what this step has written.
    #[must_use]
    pub const fn row(&self) -> &Row {
        &self.row
    }

    /// Counts a session against its limits and, when there is room, writes down the backend chosen for it. A sandbox
    /// with a backend counts until it is over. Two requests for the last place wait for each other here.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn admit(
        &mut self,
        limits: &SessionLimits,
        backend: &str,
        spec_hash: &str,
    ) -> Result<Admitted, StoreError> {
        let key = self.row.key;
        if self.row.profile == Profile::Session {
            sqlx::query!(
                r#"SELECT true AS "locked!" FROM pg_advisory_xact_lock(hashtextextended('sandbox_limits:' || $1, 0))"#,
                key.org.as_uuid().to_string(),
            )
            .fetch_one(&mut *self.tx)
            .await?;
            // The owner's other workspaces are seen with no holder only.
            hold(&mut self.tx, None).await?;
            let live = sqlx::query!(
                r#"SELECT count(*) FILTER (WHERE owner_principal_id = $2) AS "owner!",
                       count(*) FILTER (WHERE workspace_id = $3) AS "workspace!"
                   FROM sandboxes
                   WHERE org_id = $1 AND profile = 'session' AND state NOT IN ('destroyed', 'refused')
                       AND backend IS NOT NULL AND id <> $4"#,
                key.org.as_uuid(),
                self.row.owner,
                key.workspace.as_uuid(),
                key.id.as_uuid(),
            )
            .fetch_one(&mut *self.tx)
            .await?;
            hold(&mut self.tx, Some(&key)).await?;
            if live.owner >= i64::from(limits.owner) {
                return Ok(Admitted::OwnerFull);
            }
            if live.workspace >= i64::from(limits.workspace) {
                return Ok(Admitted::WorkspaceFull);
            }
        }
        sqlx::query!(
            "UPDATE sandboxes SET backend = $4, spec_hash = $5
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            backend,
            spec_hash,
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.backend = Some(backend.to_owned());
        Ok(Admitted::Yes)
    }

    /// Writes down what the backend made, whatever state the sandbox is in: one that was stopped meanwhile is
    /// destroyed by this handle.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn made(
        &mut self,
        sandbox: &SandboxRef,
        isolation: &str,
        control_key: Uuid,
    ) -> Result<(), StoreError> {
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET backend_ref = $4::text::jsonb, channel_endpoint = $5, isolation = $6,
                 control_key_id = $7
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            Value::Object(sandbox.fields.clone()).to_string(),
            row::endpoint_text(&sandbox.channel)?,
            isolation,
            control_key,
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.sandbox = Some(sandbox.clone());
        self.row.control_key = Some(control_key);
        Ok(())
    }

    /// Writes down what went wrong. The first problem stays: what follows is its consequence.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn problem(&mut self, problem: &SandboxProblem) -> Result<(), StoreError> {
        if self.row.problem.is_some() {
            return Ok(());
        }
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET problem_class = $4, problem = $5
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            problem.class,
            problem.message,
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.problem = Some(problem.clone());
        Ok(())
    }

    /// Writes down that the code was seen at work at `at`.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn active(&mut self, at: Timestamp) -> Result<(), StoreError> {
        if at <= self.row.last_activity_at {
            return Ok(());
        }
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET last_activity_at = to_timestamp($4::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.last_activity_at = at;
        Ok(())
    }

    /// Writes down how the code ended and when. What is known already stays.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn ended(
        &mut self,
        end: Option<End>,
        finished_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        let key = self.row.key;
        let end = self.row.end.or(end);
        let finished_at = self.row.finished_at.or(finished_at);
        let (kind, value) = end.map(row::end_words).unzip();
        sqlx::query!(
            "UPDATE sandboxes SET end_kind = $4, end_value = $5, finished_at = to_timestamp($6::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            kind,
            value.flatten(),
            finished_at.map(Timestamp::as_microsecond),
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.end = end;
        self.row.finished_at = finished_at;
        Ok(())
    }

    /// Writes down that nothing of the sandbox runs any more. The first time stays.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn halted(&mut self, at: Timestamp) -> Result<(), StoreError> {
        if self.row.halted_at.is_some() {
            return Ok(());
        }
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET halted_at = to_timestamp($4::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.halted_at = Some(at);
        Ok(())
    }

    /// Writes down that the results `names` are kept too.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn kept(&mut self, names: Vec<FileName>) -> Result<(), StoreError> {
        if names.is_empty() {
            return Ok(());
        }
        let key = self.row.key;
        let run = match row::parse_requested_by(&self.row.requested_by)? {
            RequestedBy::Run { run, .. } => Some(run),
            RequestedBy::Route { attempt, .. } | RequestedBy::Ingest { attempt, .. } => {
                Some(attempt.run)
            }
            RequestedBy::Notebook(_) | RequestedBy::GitOperation { .. } => None,
        };
        let words: Vec<String> = names.iter().map(|n| n.as_str().to_owned()).collect();
        sqlx::query!(
            "UPDATE sandboxes SET results_kept = results_kept || $4::text[], results_run = $5
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            &words,
            run.map(|run| run.as_uuid()),
        )
        .execute(&mut *self.tx)
        .await?;
        self.row.results_kept.extend(names);
        Ok(())
    }

    /// Moves the sandbox to the state `event` leads to. A stop gets its audit record in the same transaction.
    ///
    /// # Errors
    /// [`StoreError`]; [`StoreError::Refused`] when the state does not take the event.
    pub async fn take(&mut self, event: Event) -> Result<(), StoreError> {
        let to = state::next(self.row.state, event)
            .map_err(|e: NotTaken| StoreError::Refused(e.to_string()))?;
        let key = self.row.key;
        let reason = match event {
            Event::Stop(reason) => Some(reason),
            _ => None,
        };
        sqlx::query!(
            "UPDATE sandboxes SET state = $4, state_since = to_timestamp($5::bigint / 1000000.0),
                 stop_reason = coalesce(stop_reason, $6)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            state::word(to),
            self.now.as_microsecond(),
            reason.map(row::stop_word),
        )
        .execute(&mut *self.tx)
        .await?;
        if let Some(reason) = reason {
            let id = key.id.to_string();
            let details = [("reason", row::stop_word(reason))];
            write_held_record(&mut self.tx, &stop_record(&id, &details)).await?;
            self.row.stop = self.row.stop.or(Some(reason));
        }
        self.row.state = to;
        self.row.state_since = self.now;
        Ok(())
    }

    /// Opens the metered interval at this step's time.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn open_interval(&mut self) -> Result<(), StoreError> {
        let key = self.row.key;
        sqlx::query!(
            "INSERT INTO sandbox_intervals (org_id, workspace_id, sandbox_id, profile, cpu_millis, memory_bytes,
                 disk_bytes, started_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::bigint / 1000000.0))",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            row::profile_word(self.row.profile),
            i64::from(self.row.size.cpu_millis),
            bytes(self.row.size.memory_bytes)?,
            bytes(self.row.size.disk_bytes)?,
            self.now.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// When the open metered interval started, if there is one.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn interval_started(&mut self) -> Result<Option<Timestamp>, StoreError> {
        let key = self.row.key;
        sqlx::query_scalar!(
            r#"SELECT (extract(epoch FROM started_at) * 1000000)::bigint AS "started_at!" FROM sandbox_intervals
               WHERE org_id = $1 AND workspace_id = $2 AND sandbox_id = $3 AND ended_at IS NULL"#,
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
        )
        .fetch_optional(&mut *self.tx)
        .await?
        .map(row::time)
        .transpose()
    }

    /// Closes the open metered interval at `at`.
    ///
    /// # Errors
    /// [`StoreError`].
    pub async fn close_interval(&mut self, at: Timestamp) -> Result<(), StoreError> {
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandbox_intervals SET ended_at = to_timestamp($4::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND sandbox_id = $3 AND ended_at IS NULL",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Commits the step and keeps the claim: the pass goes on.
    ///
    /// # Errors
    /// [`StoreError`]; nothing of the step is written then.
    pub async fn commit(mut self) -> Result<Row, StoreError> {
        self.touch().await?;
        self.tx.commit().await?;
        Ok(self.row)
    }

    /// Commits the step, frees the claim and has the row looked at again at `check_at`.
    ///
    /// # Errors
    /// [`StoreError`]; nothing of the step is written then, and the claim lapses by itself.
    pub async fn finish(mut self, check_at: Timestamp) -> Result<Row, StoreError> {
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET claim_owner = NULL, claim_until = NULL,
                 check_at = to_timestamp($4::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            check_at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        self.touch().await?;
        self.tx.commit().await?;
        Ok(self.row)
    }

    async fn touch(&mut self) -> Result<(), StoreError> {
        let key = self.row.key;
        sqlx::query!(
            "UPDATE sandboxes SET version = version + 1, updated_at = to_timestamp($4::bigint / 1000000.0)
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.org.as_uuid(),
            key.workspace.as_uuid(),
            key.id.as_uuid(),
            self.now.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }
}

/// Whether the install is held after a restore: nothing that `restore --undo` needs is destroyed then.
///
/// # Errors
/// [`StoreError`]. The caller destroys nothing then either.
pub async fn held(store: &Store) -> Result<bool, StoreError> {
    let mut tx = store.cross_organization().await?;
    let held = krishiv_platform_store::restore::held(&mut tx).await?;
    tx.rollback().await?;
    Ok(held)
}

/// Of `ids`, those whose sandbox is not over: what the orphan sweep leaves alone.
///
/// It reads as the cross-organization role with no holder set, and takes the store itself so that no caller can hand
/// it a transaction that sees fewer rows: to the sweep, a row it cannot see is an object to destroy.
///
/// # Errors
/// [`StoreError`]. The sweep destroys nothing then.
pub async fn live_of(store: &Store, ids: &[SandboxId]) -> Result<BTreeSet<SandboxId>, StoreError> {
    let ids: Vec<Uuid> = ids.iter().map(|id| id.as_uuid()).collect();
    let mut tx = store.cross_organization().await?;
    let live = sqlx::query_scalar!(
        "SELECT id FROM sandboxes WHERE id = ANY($1) AND state NOT IN ('destroyed', 'refused')",
        &ids,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(live.into_iter().map(SandboxId::from_uuid).collect())
}

/// How many sandboxes of this database hold something at a backend, by profile and backend.
///
/// # Errors
/// [`StoreError`].
pub async fn active(store: &Store) -> Result<Vec<(Profile, String, u64)>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query!(
        r#"SELECT profile, backend AS "backend!", count(*) AS "count!" FROM sandboxes
           WHERE state NOT IN ('destroyed', 'refused') AND backend IS NOT NULL
           GROUP BY profile, backend"#,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.into_iter()
        .map(|r| {
            Ok((
                row::parse_profile(&r.profile)?,
                r.backend,
                r.count.unsigned_abs(),
            ))
        })
        .collect()
}

/// Deletes up to `limit` rows that were over before `before`, and answers how many it deleted. A row that still holds
/// a local user stays, and so does one that names kept results, until the logs of its run are deleted: the results are
/// beside them, and only the row tells them from a write that came too late. The metered intervals stay. Nothing is deleted while the
/// install is held after a restore.
///
/// # Errors
/// [`StoreError`]; the rows deleted before it stay deleted.
pub async fn delete_old(store: &Store, before: Timestamp, limit: i64) -> Result<u64, StoreError> {
    let mut tx = store.cross_organization().await?;
    if krishiv_platform_store::restore::held(&mut tx).await? {
        tx.rollback().await?;
        return Ok(0);
    }
    let old = sqlx::query!(
        "SELECT org_id, workspace_id, id FROM sandboxes s
         WHERE state IN ('destroyed', 'refused') AND local_uid IS NULL
             AND state_since < to_timestamp($1::bigint / 1000000.0)
             AND (results_run IS NULL OR NOT EXISTS (
                 SELECT FROM runs r
                 WHERE r.org_id = s.org_id AND r.workspace_id = s.workspace_id
                     AND r.id = s.results_run
                     AND r.logs_removed_at IS NULL))
         ORDER BY state_since LIMIT $2",
        before.as_microsecond(),
        limit,
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut deleted = 0;
    for o in old {
        let key = SandboxKey {
            org: OrgId::from_uuid(o.org_id),
            workspace: WorkspaceId::from_uuid(o.workspace_id),
            id: SandboxId::from_uuid(o.id),
        };
        hold(&mut tx, Some(&key)).await?;
        deleted += sqlx::query!(
            "DELETE FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 AND id = $3
                 AND state IN ('destroyed', 'refused') AND local_uid IS NULL",
            o.org_id,
            o.workspace_id,
            o.id,
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(deleted)
}

/// Sets the holder whose rows the transaction writes; `None` clears it, and every row is seen again.
async fn hold(tx: &mut PgConnection, key: Option<&SandboxKey>) -> Result<(), StoreError> {
    let (org, workspace) = key
        .map(|k| {
            (
                k.org.as_uuid().to_string(),
                k.workspace.as_uuid().to_string(),
            )
        })
        .unwrap_or_default();
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org,
             set_config('krishiv.workspace_id', $2, true) AS workspace",
        org,
        workspace,
    )
    .fetch_one(tx)
    .await?;
    Ok(())
}

const fn object(id: &str) -> Object<'_> {
    Object {
        kind: "sandbox",
        id: Some(id),
        name: None,
    }
}

fn stop_record<'a>(id: &'a str, details: &'a [(&'a str, &'a str)]) -> AuditRecord<'a> {
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        "sandbox.stop",
        AuditOutcome::Allowed,
    );
    record.object = Some(object(id));
    record.details = details;
    record
}

fn bytes(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value)
        .map_err(|_| StoreError::Refused("a sandbox's size is out of range".to_owned()))
}
