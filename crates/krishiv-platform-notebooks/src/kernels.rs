// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Kernels: the rows of `notebook_kernels` as the API shows them, the list of live kernels, and the stop.
//!
//! A change writes the state, the `kernel.state` event and the audit record in one transaction. The sandbox of a
//! kernel is `run`'s.

use std::collections::HashMap;

use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, FileId, KernelId, NotebookSessionId, PlatformId, WorkspaceId,
};
use serde_json::json;
use uuid::Uuid;

use crate::common::{By, Notebooks, Principal, at, micros, principal, record, sql};
use crate::shapes::{
    Kernel, KernelList, KernelStage, KernelState, KernelStopReason, KernelStopped, ListedKernel,
};

/// The most kernels one list answers.
const LISTED: i64 = 1_000;

/// The columns of a [`KernelRow`], of the table as `k`.
macro_rules! kernel_columns {
    () => {
        concat!(
            "k.id, k.session_id, k.file_id, k.person_id, k.language, k.kernel_no, k.state, k.stage, k.reason, \
             k.outputs_lost, k.stop_reason, k.version, ",
            micros!("k.stops_at"),
            " AS stops_at, ",
            micros!("k.since"),
            " AS since"
        )
    };
}

/// A row of `notebook_kernels`; times in microseconds since 1970.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct KernelRow {
    pub(crate) id: Uuid,
    session_id: Uuid,
    file_id: Uuid,
    pub(crate) person_id: Uuid,
    language: String,
    kernel_no: i32,
    state: String,
    stage: Option<String>,
    reason: Option<String>,
    outputs_lost: bool,
    stop_reason: Option<String>,
    version: i64,
    stops_at: Option<i64>,
    since: i64,
}

impl KernelRow {
    pub(crate) fn stopped(&self) -> bool {
        self.state == "stopped"
    }

    pub(crate) fn starting(&self) -> bool {
        self.state == "starting"
    }

    pub(crate) fn answer(self) -> Result<Kernel, ApiError> {
        let state = match self.state.as_str() {
            "starting" => KernelState::Starting,
            "ready" => KernelState::Ready,
            "restarting" => KernelState::Restarting,
            "stopped" => KernelState::Stopped,
            _ => {
                return Err(
                    ApiError::new(ErrorCode::Internal, "The kernel could not be read.")
                        .with_cause("a kernel row has a state this build does not know"),
                );
            }
        };
        let stage = self.stage.as_deref().and_then(|stage| match stage {
            "queued" => Some(KernelStage::Queued),
            "sandbox" => Some(KernelStage::Sandbox),
            "environment" => Some(KernelStage::Environment),
            "kernel" => Some(KernelStage::Kernel),
            "session" => Some(KernelStage::Session),
            _ => None,
        });
        let reason = self.reason.as_deref().and_then(|reason| match reason {
            "user" => Some(KernelStopped::User),
            "idle" => Some(KernelStopped::Idle),
            "lifetime" => Some(KernelStopped::Lifetime),
            "admin" => Some(KernelStopped::Admin),
            "crash" => Some(KernelStopped::Crash),
            _ => None,
        });
        let stop_reason = self.stop_reason.as_deref().and_then(|reason| match reason {
            "idle" => Some(KernelStopReason::Idle),
            "lifetime" => Some(KernelStopReason::Lifetime),
            _ => None,
        });
        Ok(Kernel {
            id: KernelId::from_uuid(self.id).to_string(),
            language: self.language,
            state,
            stage,
            reason,
            outputs_lost: (state == KernelState::Stopped).then_some(self.outputs_lost),
            stops_at: self.stops_at.map(time_text).transpose()?,
            stop_reason,
            kernel_no: self.kernel_no,
            since: time_text(self.since)?,
        })
    }
}

/// Why a person's request stops a kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoppedBy {
    /// Its own person.
    User,
    /// Somebody with `MANAGE` on the workspace.
    Admin,
}

impl StoppedBy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Admin => "admin",
        }
    }
}

/// The session's kernels: for each language the live one, else the one that stopped last.
pub(crate) async fn of_session(
    tx: &mut TenantTx,
    session: Uuid,
) -> Result<Vec<KernelRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT DISTINCT ON (k.language) ",
        kernel_columns!(),
        " FROM notebook_kernels k WHERE k.session_id = $1 \
         ORDER BY k.language, (k.state = 'stopped'), k.since DESC, k.kernel_no DESC"
    ))
    .bind(session)
    .fetch_all(&mut **tx)
    .await
}

/// Stops the session's live kernels. The caller holds the session's row.
pub(crate) async fn stop_all(
    tx: &mut TenantTx,
    session: Uuid,
    caller: &Caller,
    recorder: &Recorder,
    now: Timestamp,
) -> Result<(), StoreError> {
    let live: Vec<KernelRow> = sqlx::query_as(concat!(
        "SELECT ",
        kernel_columns!(),
        " FROM notebook_kernels k WHERE k.session_id = $1 AND k.state <> 'stopped' ORDER BY k.id FOR UPDATE OF k"
    ))
    .bind(session)
    .fetch_all(&mut **tx)
    .await?;
    for kernel in live {
        stop(tx, &kernel, StoppedBy::User, caller, recorder, now).await?;
    }
    Ok(())
}

/// A change to a kernel's row that is told and, but for `Ready`, audited.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Change {
    /// The row was made.
    Started,
    /// Its sandbox runs.
    Ready(Timestamp),
    /// It stopped, for this reason.
    Stopped(&'static str, Timestamp),
}

/// Stops one live kernel for a person's request.
async fn stop(
    tx: &mut TenantTx,
    kernel: &KernelRow,
    why: StoppedBy,
    caller: &Caller,
    recorder: &Recorder,
    now: Timestamp,
) -> Result<KernelRow, StoreError> {
    change(
        tx,
        kernel,
        Change::Stopped(why.as_str(), now),
        By::Caller(caller.principal_id, recorder),
        caller.principal_id,
    )
    .await
}

/// Changes one kernel whose row the transaction holds: the state, its event and its audit record.
pub(crate) async fn change(
    tx: &mut TenantTx,
    kernel: &KernelRow,
    what: Change,
    by: By<'_>,
    actor: Uuid,
) -> Result<KernelRow, StoreError> {
    let changed: KernelRow = match what {
        Change::Started => kernel.clone(),
        Change::Ready(now) => {
            sqlx::query_as(concat!(
                "UPDATE notebook_kernels k SET state = 'ready', stage = NULL, since = ",
                at!("$2"),
                ", version = k.version + 1 WHERE k.id = $1 RETURNING ",
                kernel_columns!()
            ))
            .bind(kernel.id)
            .bind(now.as_microsecond())
            .fetch_one(&mut **tx)
            .await?
        }
        Change::Stopped(why, now) => {
            sqlx::query_as(concat!(
                "UPDATE notebook_kernels k SET state = 'stopped', stage = NULL, reason = $2, stops_at = NULL, \
                 stop_reason = NULL, since = ",
                at!("$3"),
                ", version = k.version + 1 WHERE k.id = $1 RETURNING ",
                kernel_columns!()
            ))
            .bind(kernel.id)
            .bind(why)
            .bind(now.as_microsecond())
            .fetch_one(&mut **tx)
            .await?
        }
    };
    let id = KernelId::from_uuid(changed.id).to_string();
    let session = NotebookSessionId::from_uuid(changed.session_id).to_string();
    let file = FileId::from_uuid(changed.file_id).to_string();
    let person = principal(tx, changed.person_id).await?.id;
    let workspace: Uuid =
        sqlx::query_scalar("SELECT workspace_id FROM notebook_kernels WHERE id = $1")
            .bind(changed.id)
            .fetch_one(&mut **tx)
            .await?;
    let mut data = json!({
        "kernel_id": id,
        "session_id": session,
        "file_id": file,
        "person_id": person,
        "state": changed.state,
    });
    if let Change::Stopped(why, _) = what {
        data["reason"] = json!(why);
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: "kernel.state".to_owned(),
            workspace_id: Some(workspace),
            subject_type: "kernel".to_owned(),
            subject_id: changed.id,
            seq: changed.version,
            actor: json!({ "principal_id": actor.to_string() }).to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    let (action, why) = match what {
        Change::Started => ("kernel.start", None),
        Change::Ready(_) => return Ok(changed),
        Change::Stopped(why, _) => ("kernel.stop", Some(why)),
    };
    let mut details = vec![
        ("session_id", session.as_str()),
        ("person_id", person.as_str()),
    ];
    // A platform's own record names its reason itself.
    if let (Some(why), By::Caller(..)) = (why, &by) {
        details.push(("reason", why));
    }
    record(tx, action, "kernel", &id, by, &details).await?;
    Ok(changed)
}

/// The kernel's row, held.
pub(crate) async fn kernel_by_id(
    tx: &mut TenantTx,
    kernel: Uuid,
) -> Result<KernelRow, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        kernel_columns!(),
        " FROM notebook_kernels k WHERE k.id = $1 FOR UPDATE OF k"
    ))
    .bind(kernel)
    .fetch_one(&mut **tx)
    .await
}

/// The session's live kernel of `language`.
pub(crate) async fn live_kernel(
    tx: &mut TenantTx,
    session: Uuid,
    language: &str,
) -> Result<Option<KernelRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        kernel_columns!(),
        " FROM notebook_kernels k WHERE k.session_id = $1 AND k.language = $2 AND k.state <> 'stopped' \
         ORDER BY k.kernel_no DESC LIMIT 1"
    ))
    .bind(session)
    .bind(language)
    .fetch_optional(&mut **tx)
    .await
}

/// A live kernel with the names the list shows.
#[derive(Debug, sqlx::FromRow)]
struct ListedRow {
    #[sqlx(flatten)]
    kernel: KernelRow,
    person_kind: Option<String>,
    person_name: Option<String>,
    compute: Option<String>,
}

impl Notebooks {
    /// Whether the caller holds `MANAGE` on the workspace. No transaction may be open: the check has its own.
    async fn manages(&self, caller: &Caller, workspace: Uuid) -> Result<bool, ApiError> {
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        self.holds
            .holds(caller, "manage", "workspace", &params)
            .await
    }

    pub(crate) async fn stop_kernel(
        &self,
        caller: &Caller,
        workspace: Uuid,
        session: Uuid,
        kernel: Uuid,
        recorder: &Recorder,
    ) -> Result<Kernel, ApiError> {
        let mut tx = self.tx(caller, workspace).await?;
        let person: Option<Uuid> = sqlx::query_scalar(
            "SELECT person_id FROM notebook_kernels WHERE id = $1 AND session_id = $2",
        )
        .bind(kernel)
        .bind(session)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?;
        tx.commit().await.map_err(store_error)?;
        let person = person.ok_or_else(ApiError::not_found)?;
        let why = if person == caller.principal_id {
            StoppedBy::User
        } else if self.manages(caller, workspace).await? {
            StoppedBy::Admin
        } else {
            return Err(ApiError::not_found());
        };

        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        // The session's row first, as everything that changes a kernel does. The stop counts as a use, so a session is
        // not over the moment a long-running kernel ends.
        sqlx::query(concat!(
            "UPDATE notebook_sessions SET last_used_at = GREATEST(last_used_at, ",
            at!("$2"),
            ") WHERE id = $1 AND ended_at IS NULL \
             AND EXISTS (SELECT 1 FROM notebook_kernels k WHERE k.id = $3 AND k.state <> 'stopped')"
        ))
        .bind(session)
        .bind(now.as_microsecond())
        .bind(kernel)
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        let row: KernelRow = sqlx::query_as(concat!(
            "SELECT ",
            kernel_columns!(),
            " FROM notebook_kernels k WHERE k.id = $1 AND k.session_id = $2 FOR UPDATE OF k"
        ))
        .bind(kernel)
        .bind(session)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?
        .ok_or_else(ApiError::not_found)?;
        let row = if row.stopped() {
            row
        } else {
            stop(&mut tx, &row, why, caller, recorder, now)
                .await
                .map_err(store_error)?
        };
        tx.commit().await.map_err(store_error)?;
        self.end_sandbox(caller, workspace, row.id).await;
        row.answer()
    }

    pub(crate) async fn list_kernels(
        &self,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<KernelList, ApiError> {
        let all = self.manages(caller, workspace).await?;
        let mut tx = self.tx(caller, workspace).await?;
        let rows: Vec<ListedRow> = sqlx::query_as(concat!(
            "SELECT ",
            kernel_columns!(),
            ", p.kind AS person_kind, p.name AS person_name, c.name AS compute FROM notebook_kernels k \
             LEFT JOIN notebook_sessions s ON s.id = k.session_id \
             LEFT JOIN computes c ON c.id = s.compute_id \
             LEFT JOIN principals p ON p.id = k.person_id \
             WHERE k.state <> 'stopped' AND ($1 OR k.person_id = $2) \
             ORDER BY k.created_at DESC, k.id DESC LIMIT $3"
        ))
        .bind(all)
        .bind(caller.principal_id)
        .bind(LISTED)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        let mut files: Vec<Uuid> = rows.iter().map(|row| row.kernel.file_id).collect();
        files.sort_unstable();
        files.dedup();
        // An admin sees that a kernel runs, not which notebook it is for, unless they may read the file.
        let paths: HashMap<Uuid, String> = if files.is_empty() {
            HashMap::new()
        } else {
            self.files
                .files(&mut tx, caller, workspace, &files)
                .await?
                .into_iter()
                .map(|facts| (facts.id, facts.path))
                .collect()
        };
        tx.commit().await.map_err(store_error)?;
        let kernels = rows
            .into_iter()
            .map(|row| {
                let path = paths.get(&row.kernel.file_id).cloned();
                Ok(ListedKernel {
                    session_id: NotebookSessionId::from_uuid(row.kernel.session_id).to_string(),
                    person: Principal::of(
                        row.kernel.person_id,
                        row.person_kind.as_deref(),
                        row.person_name,
                    )
                    .person(),
                    compute: row.compute,
                    file_id: path
                        .is_some()
                        .then(|| FileId::from_uuid(row.kernel.file_id).to_string()),
                    path,
                    kernel: row.kernel.answer()?,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(KernelList { kernels })
    }
}
