// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A kernel's sandbox: the start, and the pass that keeps it, notices when it is gone and ends it.
//!
//! The sandbox's id is in the row before the sandbox is asked for, so a `platformd` that ends in between leaves a
//! row the next pass stops, and never a sandbox nobody knows of. A sandbox nobody keeps ends by itself after its
//! lease, so a stop that is lost is not a sandbox that stays.

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::sandboxes::{
    CreateSandbox, RequestedBy, SandboxKey, SandboxOwner, SandboxService, SandboxState,
    SandboxView, StopReason,
};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_sandbox_backend::{Image, Profile, SandboxSize};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, OrgId, PersonId, PlatformId, SandboxId, WorkspaceId,
};
use serde_json::{Map, json};
use uuid::Uuid;

use crate::common::{By, Notebooks, at, before, micros, sql};
use crate::kernels::{Change, change, kernel_by_id, live_kernel};
use crate::seams::ComputePick;
use crate::sessions::{own_session, take_turn};
use crate::shapes::Kernel;

/// The most live kernels of one person in a workspace.
pub const KERNELS_PER_PERSON: i64 = 5;

/// The most live kernels of a workspace.
pub const KERNELS_PER_WORKSPACE: i64 = 100;

/// The one language there is a kernel image for.
const LANGUAGE: &str = "python";

/// The kernel bridge, as the kernel image holds it. The platform chooses the program, never the page.
const BRIDGE: &[&str] = &[
    "/opt/krishiv/bridge/bin/python",
    "-I",
    "-m",
    "krishiv_kernel_bridge",
];

/// The interpreter the bridge starts the kernel with.
const KERNEL_PYTHON: &str = "/opt/krishiv/kernel/bin/python";

const SIZE: SandboxSize = SandboxSize {
    cpu_millis: 1_000,
    memory_bytes: 2 << 30,
    disk_bytes: 10 << 30,
};

/// How long a row may name a sandbox the manager does not know: its start writes the row first.
const CREATING: SignedDuration = SignedDuration::from_mins(1);

/// How long after its stop a kernel's sandbox is still told to end.
const ENDING: SignedDuration = SignedDuration::from_mins(5);

/// What kernels run in.
#[derive(Clone)]
pub(crate) struct Runtime {
    pub(crate) sandboxes: Arc<dyn SandboxService>,
    pub(crate) image: Image,
}

/// A kernel's row as the pass reads it.
#[derive(Debug, sqlx::FromRow)]
struct Running {
    id: Uuid,
    file_id: Uuid,
    person_id: Uuid,
    sandbox_id: Option<Uuid>,
    state: String,
    since: i64,
    compute_id: Option<Uuid>,
    session_ended: bool,
}

fn no_kernels() -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "This install has no Python kernels, so notebooks cannot run code.",
    )
    .with_hint("Ask the person who runs the install to set the kernel image.")
}

fn may_not_compute() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "You may not use the compute of this notebook.",
    )
}

fn key(org: Uuid, workspace: Uuid, sandbox: Uuid) -> SandboxKey {
    SandboxKey {
        org: OrgId::from_uuid(org),
        workspace: WorkspaceId::from_uuid(workspace),
        id: SandboxId::from_uuid(sandbox),
    }
}

/// Why the kernel of a sandbox that ended has stopped.
fn ended(view: &SandboxView) -> &'static str {
    match view.stop {
        Some(StopReason::Idle) => "idle",
        Some(StopReason::Lifetime | StopReason::Deadline) => "lifetime",
        Some(StopReason::Admin) => "admin",
        Some(StopReason::Owner) => "user",
        Some(StopReason::Lease | StopReason::BackendLost) | None => "crash",
    }
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "idle" => StopReason::Idle,
        "lifetime" => StopReason::Lifetime,
        "admin" => StopReason::Admin,
        _ => StopReason::Owner,
    }
}

impl Notebooks {
    /// Starts the Python kernel of the caller's session, or answers the one that is live.
    pub(crate) async fn start_kernel(
        &self,
        caller: &Caller,
        workspace: Uuid,
        session: Uuid,
        file: Uuid,
        recorder: &Recorder,
    ) -> Result<Kernel, ApiError> {
        let runtime = self.runtime.clone().ok_or_else(no_kernels)?;
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        if !self
            .holds
            .holds(caller, "use", "workspace", &params)
            .await?
        {
            return Err(ApiError::not_found());
        }
        let person = caller.principal_id;
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_session(&mut tx, person, session)
            .await
            .map_err(sql)?
            .filter(|row| row.file_id == file)
            .ok_or_else(ApiError::not_found)?
            .live(now)?;
        self.file(&mut tx, caller, workspace, file).await?;
        tx.commit().await.map_err(store_error)?;
        let compute = self
            .computes
            .compute(caller, workspace, ComputePick::Id(row.compute_id))
            .await?
            .ok_or_else(may_not_compute)?;

        let mut tx = self.tx(caller, workspace).await?;
        // The person's turn, the workspace's, then the session's row.
        take_turn(&mut tx, workspace, person).await.map_err(sql)?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('notebook_kernels:' || $1::text, 0))",
        )
        .bind(workspace)
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let number: Option<i32> = sqlx::query_scalar("SELECT next_kernel_no FROM notebook_sessions WHERE id = $1 AND ended_at IS NULL FOR UPDATE")
        .bind(session)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?;
        let number = number.ok_or_else(ApiError::not_found)?;
        if let Some(live) = live_kernel(&mut tx, session, LANGUAGE).await.map_err(sql)? {
            tx.commit().await.map_err(store_error)?;
            return live.answer();
        }
        self.within_limits(&mut tx, person).await?;
        sqlx::query(concat!(
            "UPDATE notebook_sessions SET next_kernel_no = next_kernel_no + 1, last_used_at = GREATEST(last_used_at, ",
            at!("$2"),
            ") WHERE id = $1"
        ))
        .bind(session)
        .bind(now.as_microsecond())
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let (kernel, sandbox) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(concat!(
            "INSERT INTO notebook_kernels (org_id, workspace_id, id, session_id, file_id, person_id, language, \
             kernel_no, sandbox_id, state, stage, since, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
             'starting', 'sandbox', ",
            at!("$10"),
            ", ",
            at!("$10"),
            ")"
        ))
        .bind(caller.org_id)
        .bind(workspace)
        .bind(kernel)
        .bind(session)
        .bind(file)
        .bind(person)
        .bind(LANGUAGE)
        .bind(number)
        .bind(sandbox)
        .bind(now.as_microsecond())
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let row = kernel_by_id(&mut tx, kernel).await.map_err(sql)?;
        let row = change(
            &mut tx,
            &row,
            Change::Started,
            By::Caller(person, recorder),
            person,
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(store_error)?;

        let request = CreateSandbox {
            id: SandboxId::from_uuid(sandbox),
            org: OrgId::from_uuid(caller.org_id),
            workspace: WorkspaceId::from_uuid(workspace),
            owner: SandboxOwner::Person(PersonId::from_uuid(person)),
            compute: Some(ComputeId::from_uuid(compute.id)),
            requested_by: RequestedBy::Notebook(session),
            profile: Profile::Session,
            size: SIZE,
            image: Some(runtime.image.clone()),
            command: Some(BRIDGE.iter().map(|&part| part.to_owned()).collect()),
            env: BTreeMap::from([
                ("KRISHIV_KERNEL_NO".to_owned(), number.to_string()),
                ("KRISHIV_KERNEL_PYTHON".to_owned(), KERNEL_PYTHON.to_owned()),
            ]),
            mounts: Vec::new(),
            secret_files: BTreeMap::new(),
            files: BTreeMap::new(),
            results: Vec::new(),
            deadline: None,
        };
        if let Err(error) = runtime.sandboxes.create(request).await {
            // The answer may only be lost: the sandbox is told to end, and its lease ends it anyway.
            let _ = runtime
                .sandboxes
                .stop(key(caller.org_id, workspace, sandbox), StopReason::Owner)
                .await;
            self.stopped(caller.org_id, workspace, kernel, "crash")
                .await?;
            return Err(error);
        }
        row.answer()
    }

    async fn within_limits(&self, tx: &mut TenantTx, person: Uuid) -> Result<(), ApiError> {
        let (own, all): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE person_id = $1), count(*) FROM notebook_kernels WHERE state <> 'stopped'",
        )
        .bind(person)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql)?;
        let (limit, message) = if own >= KERNELS_PER_PERSON {
            (
                KERNELS_PER_PERSON,
                "You have as many kernels as one person may run. Stop one first.",
            )
        } else if all >= KERNELS_PER_WORKSPACE {
            (
                KERNELS_PER_WORKSPACE,
                "This workspace runs as many kernels as it may. Try again later.",
            )
        } else {
            return Ok(());
        };
        Err(ApiError::new(ErrorCode::QuotaExceeded, message)
            .with_class("KRISHIV_KERNEL_LIMIT", None)
            .with_facts(Map::from_iter([("limit".to_owned(), json!(limit))])))
    }

    /// Marks the kernel stopped for a reason of the platform, unless it is already.
    async fn stopped(
        &self,
        org: Uuid,
        workspace: Uuid,
        kernel: Uuid,
        reason: &'static str,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(store_error)?;
        let row = kernel_by_id(&mut tx, kernel).await.map_err(sql)?;
        if !row.stopped() {
            let actor = row.person_id;
            change(
                &mut tx,
                &row,
                Change::Stopped(reason, self.clock.now()),
                By::System(reason),
                actor,
            )
            .await
            .map_err(store_error)?;
        }
        tx.commit().await.map_err(store_error)
    }

    /// Ends the sandbox of a kernel that a person has just stopped. Best effort: the next pass does it again.
    pub(crate) async fn end_sandbox(&self, caller: &Caller, workspace: Uuid, kernel: Uuid) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let Ok(mut tx) = self.tx(caller, workspace).await else {
            return;
        };
        let found: Result<Option<(Uuid, Option<String>)>, _> = sqlx::query_as(
            "SELECT sandbox_id, reason FROM notebook_kernels WHERE id = $1 AND sandbox_id IS NOT NULL",
        )
        .bind(kernel)
        .fetch_optional(&mut *tx)
        .await;
        if tx.commit().await.is_err() {
            return;
        }
        if let Ok(Some((sandbox, Some(reason)))) = found {
            let _ = runtime
                .sandboxes
                .stop(key(caller.org_id, workspace, sandbox), stop_reason(&reason))
                .await;
        }
    }

    /// One pass over the kernels. With `all` every live kernel is kept and its person's rights are read again;
    /// without, only the starting ones are looked at, so one is ready soon after its sandbox runs. `platformd`
    /// runs the full pass every [`krishiv_platform_api::sandboxes::KEEP_EVERY`].
    ///
    /// # Errors
    /// The store's errors. One workspace that fails does not hold up the others: the first error is answered last.
    pub async fn keep_kernels(&self, all: bool) -> Result<(), ApiError> {
        let Some(runtime) = self.runtime.clone() else {
            return Ok(());
        };
        let now = self.clock.now();
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(concat!(
            "SELECT DISTINCT org_id, workspace_id FROM notebook_kernels WHERE state = 'starting' \
             OR ($1 AND (state <> 'stopped' OR since > ",
            at!("$2"),
            "))"
        ))
        .bind(all)
        .bind(before(now, ENDING))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        tx.commit().await.map_err(store_error)?;
        let mut first = Ok(());
        for (org, workspace) in workspaces {
            let kept = self
                .keep_workspace(&runtime, org, workspace, all, now)
                .await;
            first = first.and(kept);
        }
        first
    }

    async fn keep_workspace(
        &self,
        runtime: &Runtime,
        org: Uuid,
        workspace: Uuid,
        all: bool,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(store_error)?;
        let rows: Vec<Running> = sqlx::query_as(concat!(
            "SELECT k.id, k.file_id, k.person_id, k.sandbox_id, k.state, ",
            micros!("k.since"),
            " AS since, s.compute_id, (s.ended_at IS NOT NULL OR s.id IS NULL) AS session_ended \
             FROM notebook_kernels k LEFT JOIN notebook_sessions s ON s.id = k.session_id \
             WHERE k.state = 'starting' OR ($1 AND (k.state <> 'stopped' OR k.since > ",
            at!("$2"),
            ")) ORDER BY k.id"
        ))
        .bind(all)
        .bind(before(now, ENDING))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        tx.commit().await.map_err(store_error)?;
        let mut first = Ok(());
        for row in rows {
            let kept = self.keep_one(runtime, org, workspace, &row, all, now).await;
            first = first.and(kept);
        }
        first
    }

    async fn keep_one(
        &self,
        runtime: &Runtime,
        org: Uuid,
        workspace: Uuid,
        row: &Running,
        all: bool,
        now: Timestamp,
    ) -> Result<(), ApiError> {
        let Some(sandbox) = row.sandbox_id else {
            return Ok(());
        };
        let sandbox = key(org, workspace, sandbox);
        if row.state == "stopped" {
            // Stopping one that has ended changes nothing.
            return match runtime.sandboxes.stop(sandbox, StopReason::Owner).await {
                Err(error) if error.code() != ErrorCode::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        if all {
            let reason = if row.session_ended {
                Some("user")
            } else if self.may_run(org, workspace, row).await? {
                None
            } else {
                Some("admin")
            };
            if let Some(reason) = reason {
                self.stopped(org, workspace, row.id, reason).await?;
                return runtime.sandboxes.stop(sandbox, stop_reason(reason)).await;
            }
        }
        let view = match runtime.sandboxes.get(sandbox).await {
            Ok(view) => view,
            Err(error) if error.code() == ErrorCode::NotFound => {
                if row.since < before(now, CREATING) {
                    self.stopped(org, workspace, row.id, "crash").await?;
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        match view.state {
            SandboxState::Requested | SandboxState::Starting => {}
            SandboxState::Running => {
                if row.state != "ready" {
                    self.ready(org, workspace, row.id).await?;
                }
            }
            SandboxState::Stopping
            | SandboxState::Destroyed
            | SandboxState::Refused
            | SandboxState::Failed => {
                return self.stopped(org, workspace, row.id, ended(&view)).await;
            }
        }
        // A starting kernel is looked at every tick and kept like the others, once a full pass.
        match runtime.sandboxes.keep(sandbox).await {
            Err(error) if error.code() != ErrorCode::NotReady => Err(error),
            _ => Ok(()),
        }
    }

    /// Whether the kernel's person may still use the workspace, read the file and use the compute.
    async fn may_run(&self, org: Uuid, workspace: Uuid, row: &Running) -> Result<bool, ApiError> {
        let caller = Caller {
            org_id: org,
            principal_id: row.person_id,
        };
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        if !self
            .holds
            .holds(&caller, "use", "workspace", &params)
            .await?
        {
            return Ok(false);
        }
        let mut tx = self.tx(&caller, workspace).await?;
        let file = self
            .files
            .files(&mut tx, &caller, workspace, &[row.file_id])
            .await?;
        tx.commit().await.map_err(store_error)?;
        if file.is_empty() {
            return Ok(false);
        }
        let pick = row.compute_id.map_or(ComputePick::Default, ComputePick::Id);
        Ok(self
            .computes
            .compute(&caller, workspace, pick)
            .await?
            .is_some())
    }

    async fn ready(&self, org: Uuid, workspace: Uuid, kernel: Uuid) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(org, workspace)
            .await
            .map_err(store_error)?;
        let row = kernel_by_id(&mut tx, kernel).await.map_err(sql)?;
        if row.starting() {
            let actor = row.person_id;
            change(
                &mut tx,
                &row,
                Change::Ready(self.clock.now()),
                By::System("sandbox_running"),
                actor,
            )
            .await
            .map_err(store_error)?;
        }
        tx.commit().await.map_err(store_error)
    }
}
