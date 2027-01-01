// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sessions: one live row per person and notebook.
//!
//! A session with no live kernel is over two hours after its last use, whether or not the housekeeping has written so
//! yet; for a day after that it answers 410, then 404. Every query names the person, so another member gets 404.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, FileId, NotebookSessionId, PlatformId,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::common::{By, Notebooks, at, before, invalid, micros, record, sql};
use crate::kernels;
use crate::seams::{ComputeFacts, ComputePick};
use crate::shapes::NotebookSession;

/// How long a session with no live kernel lasts after its last use.
pub const IDLE: SignedDuration = SignedDuration::from_hours(2);

/// How long an ended session answers 410.
pub const ENDED_KEPT: SignedDuration = SignedDuration::from_hours(24);

/// The most live sessions of one person in a workspace.
pub const LIVE_SESSIONS: usize = 20;

/// At the limit, a session with no live kernel gives way when it was not used for this long.
const GIVES_WAY: SignedDuration = SignedDuration::from_mins(2);

/// A use is written at most this often.
const TOUCH: SignedDuration = SignedDuration::from_mins(1);

macro_rules! select_session {
    () => {
        concat!(
            "SELECT s.id, s.file_id, s.compute_id, c.name AS compute, ",
            micros!("s.last_used_at"),
            " AS last_used_at, ",
            micros!("s.ended_at"),
            " AS ended_at, ",
            micros!("s.created_at"),
            " AS created_at, EXISTS (SELECT 1 FROM notebook_kernels k \
             WHERE k.session_id = s.id AND k.state <> 'stopped') AS live_kernel \
             FROM notebook_sessions s LEFT JOIN computes c ON c.id = s.compute_id "
        )
    };
}

/// A row of `notebook_sessions`; times in microseconds since 1970.
#[derive(Debug, Clone, sqlx::FromRow)]
struct SessionRow {
    id: Uuid,
    file_id: Uuid,
    compute_id: Uuid,
    compute: Option<String>,
    last_used_at: i64,
    ended_at: Option<i64>,
    created_at: i64,
    live_kernel: bool,
}

/// Where a session row stands at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Live,
    /// Over, for less than [`ENDED_KEPT`].
    Gone,
    /// Over for longer: as if there were no row.
    Missing,
}

impl SessionRow {
    fn standing(&self, now: Timestamp) -> Standing {
        let idle = i64::try_from(IDLE.as_micros()).unwrap_or(i64::MAX);
        let over = match self.ended_at {
            Some(at) => at,
            None if self.live_kernel => return Standing::Live,
            None => self.last_used_at.saturating_add(idle),
        };
        if self.ended_at.is_none() && over >= now.as_microsecond() {
            Standing::Live
        } else if over < before(now, ENDED_KEPT) {
            Standing::Missing
        } else {
            Standing::Gone
        }
    }

    /// The row when it is live, else the 410 or 404.
    fn live(self, now: Timestamp) -> Result<Self, ApiError> {
        match self.standing(now) {
            Standing::Live => Ok(self),
            Standing::Gone => Err(restarted()),
            Standing::Missing => Err(ApiError::not_found()),
        }
    }
}

/// The 410 of a session that is over.
fn restarted() -> ApiError {
    ApiError::gone("This notebook session has ended. Open the notebook again to start a new one.")
        .with_class("KRISHIV_NOTEBOOK_SESSION_RESTARTED", None)
}

fn no_compute() -> ApiError {
    invalid(
        "The notebook needs a compute you may use.",
        "compute",
        "no compute with this name that you may use",
    )
}

/// Counts a call for the person's session of a file as a use. A session that is over stays over.
pub(crate) async fn touch(
    tx: &mut TenantTx,
    person: Uuid,
    file: Uuid,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(concat!(
        "UPDATE notebook_sessions s SET last_used_at = ",
        at!("$3"),
        " WHERE s.person_id = $1 AND s.file_id = $2 AND s.ended_at IS NULL AND s.last_used_at < ",
        at!("$4"),
        " AND (s.last_used_at >= ",
        at!("$5"),
        " OR EXISTS (SELECT 1 FROM notebook_kernels k WHERE k.session_id = s.id AND k.state <> 'stopped'))"
    ))
    .bind(person)
    .bind(file)
    .bind(now.as_microsecond())
    .bind(before(now, TOUCH))
    .bind(before(now, IDLE))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The person's session that is not marked as ended for a file.
async fn open_session(
    tx: &mut TenantTx,
    person: Uuid,
    file: Uuid,
) -> Result<Option<SessionRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        select_session!(),
        "WHERE s.person_id = $1 AND s.file_id = $2 AND s.ended_at IS NULL"
    ))
    .bind(person)
    .bind(file)
    .fetch_optional(&mut **tx)
    .await
}

/// The caller's own session by its id.
async fn own_session(
    tx: &mut TenantTx,
    person: Uuid,
    session: Uuid,
) -> Result<Option<SessionRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        select_session!(),
        "WHERE s.id = $1 AND s.person_id = $2"
    ))
    .bind(session)
    .bind(person)
    .fetch_optional(&mut **tx)
    .await
}

/// Creating and ending the sessions of one person take turns: the limit is a count over their rows.
async fn take_turn(tx: &mut TenantTx, workspace: Uuid, person: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('notebook_sessions:' || $1::text || ':' || $2::text, 0))",
    )
    .bind(workspace)
    .bind(person)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Ends one session that has no live kernel, for a reason of the platform.
async fn expire(
    tx: &mut TenantTx,
    session: Uuid,
    ended_at: i64,
    reason: &'static str,
) -> Result<(), StoreError> {
    sqlx::query(concat!(
        "UPDATE notebook_sessions SET ended_at = ",
        at!("$2"),
        ", version = version + 1 WHERE id = $1"
    ))
    .bind(session)
    .bind(ended_at)
    .execute(&mut **tx)
    .await?;
    record_expired(tx, session, reason).await
}

/// The audit record of a session the platform ended.
pub(crate) async fn record_expired(
    tx: &mut TenantTx,
    session: Uuid,
    reason: &'static str,
) -> Result<(), StoreError> {
    record(
        tx,
        "notebook_session.expire",
        "notebook_session",
        &NotebookSessionId::from_uuid(session).to_string(),
        By::System(reason),
        &[],
    )
    .await
}

/// Makes room for one more session of the person, whose turn the transaction holds: what is over is written as
/// ended, and at the limit the one unused for longest gives way.
async fn make_room(tx: &mut TenantTx, person: Uuid, now: Timestamp) -> Result<(), ApiError> {
    // Locked, so a ticket or a kernel that uses a row meanwhile is seen here or finds the row ended.
    let rows: Vec<SessionRow> = sqlx::query_as(concat!(
        select_session!(),
        "WHERE s.person_id = $1 AND s.ended_at IS NULL ORDER BY s.last_used_at, s.id FOR UPDATE OF s"
    ))
    .bind(person)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql)?;
    let idle = i64::try_from(IDLE.as_micros()).unwrap_or(i64::MAX);
    let mut live = Vec::with_capacity(rows.len());
    for row in rows {
        if row.standing(now) == Standing::Live {
            live.push(row);
        } else {
            expire(tx, row.id, row.last_used_at.saturating_add(idle), "idle")
                .await
                .map_err(store_error)?;
        }
    }
    if live.len() < LIVE_SESSIONS {
        return Ok(());
    }
    let unused = before(now, GIVES_WAY);
    let oldest = live
        .iter()
        .find(|row| !row.live_kernel && row.last_used_at < unused);
    match oldest {
        Some(row) => expire(tx, row.id, now.as_microsecond(), "limit")
            .await
            .map_err(store_error),
        None => Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("You have {LIVE_SESSIONS} notebooks open, the most at one time."),
        )
        .with_class("KRISHIV_NOTEBOOK_SESSION_LIMIT", None)
        .with_facts(Map::from_iter([
            ("quota".to_owned(), Value::from("notebook_sessions")),
            ("limit".to_owned(), Value::from(LIVE_SESSIONS)),
        ]))
        .with_hint("Close a notebook or stop a kernel you no longer need.")),
    }
}

async fn answer(tx: &mut TenantTx, row: SessionRow) -> Result<NotebookSession, ApiError> {
    let kernels = kernels::of_session(tx, row.id)
        .await
        .map_err(sql)?
        .into_iter()
        .map(kernels::KernelRow::answer)
        .collect::<Result<_, _>>()?;
    Ok(NotebookSession {
        id: NotebookSessionId::from_uuid(row.id).to_string(),
        file_id: FileId::from_uuid(row.file_id).to_string(),
        compute: row.compute,
        kernels,
        created_at: time_text(row.created_at)?,
    })
}

impl Notebooks {
    /// The compute of a new session: the one asked for, else the last one of this notebook while the caller may still
    /// use it, else the workspace's default.
    async fn pick_compute(
        &self,
        caller: &Caller,
        workspace: Uuid,
        name: Option<&str>,
        last: Option<Uuid>,
    ) -> Result<ComputeFacts, ApiError> {
        if let Some(name) = name {
            return self
                .computes
                .compute(caller, workspace, ComputePick::Name(name))
                .await?
                .ok_or_else(no_compute);
        }
        if let Some(last) = last
            && let Some(facts) = self
                .computes
                .compute(caller, workspace, ComputePick::Id(last))
                .await?
        {
            return Ok(facts);
        }
        self.computes
            .compute(caller, workspace, ComputePick::Default)
            .await?
            .ok_or_else(no_compute)
    }

    pub(crate) async fn create_session(
        &self,
        caller: &Caller,
        workspace: Uuid,
        file: Uuid,
        compute: Option<&str>,
        recorder: &Recorder,
    ) -> Result<NotebookSession, ApiError> {
        let person = caller.principal_id;
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        self.file(&mut tx, caller, workspace, file).await?;
        if let Some(row) = open_session(&mut tx, person, file).await.map_err(sql)?
            && row.standing(now) == Standing::Live
        {
            touch(&mut tx, person, file, now).await.map_err(sql)?;
            let session = answer(&mut tx, row).await?;
            tx.commit().await.map_err(store_error)?;
            return Ok(session);
        }
        let last: Option<Uuid> = sqlx::query_scalar(
            "SELECT compute_id FROM notebook_sessions WHERE person_id = $1 AND file_id = $2 \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(person)
        .bind(file)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?;
        tx.commit().await.map_err(store_error)?;

        // Asked with no transaction open: the check takes a connection of its own.
        let compute = self.pick_compute(caller, workspace, compute, last).await?;

        let mut tx = self.tx(caller, workspace).await?;
        take_turn(&mut tx, workspace, person).await.map_err(sql)?;
        if let Some(row) = open_session(&mut tx, person, file).await.map_err(sql)?
            && row.standing(now) == Standing::Live
        {
            let session = answer(&mut tx, row).await?;
            tx.commit().await.map_err(store_error)?;
            return Ok(session);
        }
        make_room(&mut tx, person, now).await?;
        let id = Uuid::now_v7();
        sqlx::query(concat!(
            "INSERT INTO notebook_sessions (org_id, workspace_id, id, person_id, file_id, compute_id, last_used_at) \
             VALUES ($1, $2, $3, $4, $5, $6, ",
            at!("$7"),
            ")"
        ))
        .bind(caller.org_id)
        .bind(workspace)
        .bind(id)
        .bind(person)
        .bind(file)
        .bind(compute.id)
        .bind(now.as_microsecond())
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        record(
            &mut tx,
            "notebook_session.create",
            "notebook_session",
            &NotebookSessionId::from_uuid(id).to_string(),
            By::Caller(person, recorder),
            &[
                ("file_id", &FileId::from_uuid(file).to_string()),
                ("compute_id", &ComputeId::from_uuid(compute.id).to_string()),
            ],
        )
        .await
        .map_err(store_error)?;
        let row = own_session(&mut tx, person, id)
            .await
            .map_err(sql)?
            .ok_or_else(ApiError::not_found)?;
        let session = answer(&mut tx, row).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(session)
    }

    pub(crate) async fn read_session(
        &self,
        caller: &Caller,
        workspace: Uuid,
        session: Uuid,
    ) -> Result<NotebookSession, ApiError> {
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_session(&mut tx, caller.principal_id, session)
            .await
            .map_err(sql)?
            .ok_or_else(ApiError::not_found)?
            .live(now)?;
        self.file(&mut tx, caller, workspace, row.file_id).await?;
        touch(&mut tx, caller.principal_id, row.file_id, now)
            .await
            .map_err(sql)?;
        let session = answer(&mut tx, row).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(session)
    }

    pub(crate) async fn switch_compute(
        &self,
        caller: &Caller,
        workspace: Uuid,
        session: Uuid,
        compute: &str,
        recorder: &Recorder,
    ) -> Result<NotebookSession, ApiError> {
        let person = caller.principal_id;
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        let row = own_session(&mut tx, person, session)
            .await
            .map_err(sql)?
            .ok_or_else(ApiError::not_found)?
            .live(now)?;
        self.file(&mut tx, caller, workspace, row.file_id).await?;
        tx.commit().await.map_err(store_error)?;

        let compute = self
            .computes
            .compute(caller, workspace, ComputePick::Name(compute))
            .await?
            .ok_or_else(no_compute)?;

        let mut tx = self.tx(caller, workspace).await?;
        let row: SessionRow = sqlx::query_as(concat!(
            select_session!(),
            "WHERE s.id = $1 AND s.person_id = $2 FOR UPDATE OF s"
        ))
        .bind(session)
        .bind(person)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?
        .ok_or_else(ApiError::not_found)?;
        let row = row.live(now)?;
        if row.compute_id != compute.id {
            sqlx::query(concat!(
                "UPDATE notebook_sessions SET compute_id = $2, last_used_at = GREATEST(last_used_at, ",
                at!("$3"),
                "), version = version + 1, connect_session_id = NULL, connect_server_id = NULL, ",
                "connect_member_id = NULL, connect_mode = NULL, connect_position = NULL WHERE id = $1"
            ))
            .bind(session)
            .bind(compute.id)
            .bind(now.as_microsecond())
            .execute(&mut *tx)
            .await
            .map_err(sql)?;
            record(
                &mut tx,
                "notebook_session.switch_compute",
                "notebook_session",
                &NotebookSessionId::from_uuid(session).to_string(),
                By::Caller(person, recorder),
                &[
                    ("from", &ComputeId::from_uuid(row.compute_id).to_string()),
                    ("to", &ComputeId::from_uuid(compute.id).to_string()),
                ],
            )
            .await
            .map_err(store_error)?;
        }
        let row = own_session(&mut tx, person, session)
            .await
            .map_err(sql)?
            .ok_or_else(ApiError::not_found)?;
        let session = answer(&mut tx, row).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(session)
    }

    /// Ends the caller's session. It works without read access to the file, and again for one that is over.
    pub(crate) async fn end_session(
        &self,
        caller: &Caller,
        workspace: Uuid,
        session: Uuid,
        recorder: &Recorder,
    ) -> Result<(), ApiError> {
        let person = caller.principal_id;
        let now = self.clock.now();
        let mut tx = self.tx(caller, workspace).await?;
        take_turn(&mut tx, workspace, person).await.map_err(sql)?;
        let ended: Option<bool> = sqlx::query_scalar(
            "SELECT ended_at IS NOT NULL FROM notebook_sessions WHERE id = $1 AND person_id = $2 FOR UPDATE",
        )
        .bind(session)
        .bind(person)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql)?;
        if ended.ok_or_else(ApiError::not_found)? {
            return tx.commit().await.map_err(store_error);
        }
        kernels::stop_all(&mut tx, session, caller, recorder, now)
            .await
            .map_err(store_error)?;
        sqlx::query(concat!(
            "UPDATE notebook_sessions SET ended_at = ",
            at!("$2"),
            ", version = version + 1 WHERE id = $1"
        ))
        .bind(session)
        .bind(now.as_microsecond())
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        record(
            &mut tx,
            "notebook_session.delete",
            "notebook_session",
            &NotebookSessionId::from_uuid(session).to_string(),
            By::Caller(person, recorder),
            &[],
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(store_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000_000;

    fn row(last_used_at: i64, ended_at: Option<i64>, live_kernel: bool) -> SessionRow {
        SessionRow {
            id: Uuid::nil(),
            file_id: Uuid::nil(),
            compute_id: Uuid::nil(),
            compute: None,
            last_used_at,
            ended_at,
            created_at: 0,
            live_kernel,
        }
    }

    fn at_hour(hour: i64) -> Timestamp {
        Timestamp::from_microsecond(hour * HOUR).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    #[test]
    fn a_session_is_over_two_hours_after_its_last_use_and_gone_a_day_later() {
        let idle = row(0, None, false);
        assert_eq!(idle.standing(at_hour(2)), Standing::Live);
        assert_eq!(idle.standing(at_hour(3)), Standing::Gone);
        assert_eq!(idle.standing(at_hour(26)), Standing::Gone);
        assert_eq!(idle.standing(at_hour(27)), Standing::Missing);
    }

    #[test]
    fn a_live_kernel_keeps_it() {
        assert_eq!(row(0, None, true).standing(at_hour(90)), Standing::Live);
    }

    #[test]
    fn an_ended_one_is_gone_at_once() {
        let ended = row(0, Some(HOUR), false);
        assert_eq!(ended.standing(at_hour(1)), Standing::Gone);
        assert_eq!(ended.standing(at_hour(26)), Standing::Missing);
    }
}
