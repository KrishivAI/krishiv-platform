// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine session the SQL cells of one notebook session share, so the catalog and schema a cell's `USE` set last
//! for the next cells.
//!
//! **Whose it is:** a row of `notebook_engine_sessions` belongs to one person, one notebook session and one compute, and
//! every read here names all three. The right to run on the compute is not kept: the route asks for it on every
//! statement, and each statement's catalog calls carry an assertion of its own.
//!
//! **Its id** is a version 8 UUID, unlike a statement's own session (version 7): a release of such a statement drops the
//! operation and keeps the session.
//!
//! **Its end:** a session the engine no longer has, or that may do something else than the next cell may, is let go,
//! and the statement that found out fails saying so. Nothing is run again in a new session, which would not have what
//! the cell relies on. A session let go, or whose notebook session ended or moved to another compute, is ended in the
//! engine and deleted by the housekeeping ([`crate::statements`]).

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::StatementApi;
use super::engine::{ActAs, EngineFailure, NoAnswer, Submission, Submitted, Target};
use crate::statements::{Owner, Statement};

/// The session was restarted, or its member replaced.
const CHANGED: &str = "INVALID_HANDLE.SESSION_CHANGED";
/// The engine ended the session after it was idle.
const CLOSED: &str = "INVALID_HANDLE.SESSION_CLOSED";

/// How long a notebook session without a kernel lives after its last use, as the notebooks module counts it (its
/// `sessions::IDLE`): housekeeping ends it a little later.
const NOTEBOOK_IDLE: SignedDuration = SignedDuration::from_hours(2);

/// A new kept session's id.
fn new_session_id() -> Uuid {
    uuid::Builder::from_custom_bytes(*Uuid::now_v7().as_bytes()).into_uuid()
}

/// Whether `session_id` is a kept session, which outlives its statements.
pub(super) fn is_kept(session_id: Uuid) -> bool {
    session_id.get_version_num() == 8
}

/// The engine session of the caller's live notebook session on the compute, made on its first cell. The cell counts as
/// a use of the notebook session. `None`: the caller has no such notebook session there.
///
/// A session of another compute is let go: the notebook moved. The notebook session's row is locked first, so two
/// cells at once get the same session.
pub(super) async fn session_of(
    store: &Store,
    owner: &Owner,
    notebook_session: Uuid,
    compute_id: Uuid,
    now: Timestamp,
) -> Result<Option<Uuid>, StoreError> {
    let idle_since = now.checked_sub(NOTEBOOK_IDLE).map_err(|e| {
        StoreError::Refused(format!("notebook_sessions: {now} - {NOTEBOOK_IDLE}: {e}"))
    })?;
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let live = sqlx::query_scalar::<_, Uuid>(
        "UPDATE notebook_sessions s \
         SET last_used_at = greatest(s.last_used_at, to_timestamp($6::bigint / 1000000.0)) \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.id = $3 AND s.person_id = $4 AND s.compute_id = $5 \
           AND s.ended_at IS NULL \
           AND (s.last_used_at >= to_timestamp($7::bigint / 1000000.0) OR EXISTS ( \
               SELECT 1 FROM notebook_kernels k \
               WHERE k.org_id = s.org_id AND k.workspace_id = s.workspace_id AND k.session_id = s.id \
                 AND k.state <> 'stopped')) \
         RETURNING s.id",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(notebook_session)
    .bind(owner.principal)
    .bind(compute_id)
    .bind(now.as_microsecond())
    .bind(idle_since.as_microsecond())
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        tx.commit().await?;
        return Ok(None);
    }
    sqlx::query(
        "UPDATE notebook_engine_sessions SET let_go_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND notebook_session_id = $3 AND let_go_at IS NULL \
           AND (person_id <> $4 OR compute_id <> $5)",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(notebook_session)
    .bind(owner.principal)
    .bind(compute_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO notebook_engine_sessions \
             (org_id, workspace_id, id, notebook_session_id, person_id, compute_id) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (org_id, workspace_id, notebook_session_id) WHERE let_go_at IS NULL DO NOTHING",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(new_session_id())
    .bind(notebook_session)
    .bind(owner.principal)
    .bind(compute_id)
    .execute(&mut *tx)
    .await?;
    let id = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM notebook_engine_sessions \
         WHERE org_id = $1 AND workspace_id = $2 AND notebook_session_id = $3 AND person_id = $4 \
           AND compute_id = $5 AND let_go_at IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(notebook_session)
    .bind(owner.principal)
    .bind(compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// What is recorded of a session that takes cells. The first three are NULL until it was opened.
#[derive(sqlx::FromRow)]
struct Kept {
    server_id: Option<String>,
    member_id: Option<Uuid>,
    mode: Option<String>,
    set_position: Option<String>,
}

/// The caller's kept session `session_id`, while it takes cells and its notebook session lives on its compute.
async fn load(store: &Store, owner: &Owner, session_id: Uuid) -> Result<Option<Kept>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let kept = sqlx::query_as::<_, Kept>(
        "SELECT e.server_id, e.member_id, e.mode, e.set_position FROM notebook_engine_sessions e \
         JOIN notebook_sessions s ON s.org_id = e.org_id AND s.workspace_id = e.workspace_id \
              AND s.id = e.notebook_session_id AND s.person_id = e.person_id AND s.compute_id = e.compute_id \
              AND s.ended_at IS NULL \
         WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.id = $3 AND e.person_id = $4 AND e.let_go_at IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
    .bind(owner.principal)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(kept)
}

/// Records the opened session, unless another cell did first; either way the row as it then is.
async fn record(
    store: &Store,
    owner: &Owner,
    target: &Target,
    server_id: &str,
) -> Result<Option<Kept>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE notebook_engine_sessions SET server_id = $5, member_id = $6, mode = $7 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND person_id = $4 AND server_id IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(target.session_id)
    .bind(owner.principal)
    .bind(server_id)
    .bind(target.member_id)
    .bind(mode_word(target.mode))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    load(store, owner, target.session_id).await
}

async fn set_position(
    store: &Store,
    owner: &Owner,
    session_id: Uuid,
    position: &str,
) -> Result<(), StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE notebook_engine_sessions SET set_position = $5 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND person_id = $4",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
    .bind(owner.principal)
    .bind(position)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Lets a session go: the next cell starts a new one, and the housekeeping ends this one.
async fn let_go(store: &Store, owner: &Owner, session_id: Uuid) -> Result<(), StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE notebook_engine_sessions SET let_go_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND person_id = $4 AND let_go_at IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
    .bind(owner.principal)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn mode_word(mode: SessionMode) -> &'static str {
    match mode {
        SessionMode::Write => "write",
        _ => "read",
    }
}

/// Sends the statement to the member that holds its kept session while that member takes sessions, instead of the
/// compute's newest one. Before the row records its member. A store error changes nothing.
pub(super) async fn prefer_member(
    api: &StatementApi,
    owner: &Owner,
    row: &Statement,
    target: &mut Target,
) {
    if !is_kept(target.session_id) {
        return;
    }
    let Ok(mut tx) = api.store.workspace(owner.org_id, owner.workspace_id).await else {
        return;
    };
    let held = sqlx::query_as::<_, (Uuid, String, bool)>(
        "SELECT m.id, m.address, m.act_as_path = 'statement' FROM notebook_engine_sessions e \
         JOIN compute_members m ON m.org_id = e.org_id AND m.workspace_id = e.workspace_id \
              AND m.compute_id = e.compute_id AND m.id = e.member_id \
         WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.id = $3 AND e.person_id = $4 AND e.let_go_at IS NULL \
           AND m.state = 'running' AND m.accepts_new AND m.address IS NOT NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(target.session_id)
    .bind(owner.principal)
    .fetch_optional(&mut *tx)
    .await;
    if let Ok(Some((member_id, address, act_as_statement))) = held {
        target.member_id = member_id;
        target.address = address;
        target.act_as = ActAs::on(act_as_statement, row.id, row.created_at);
    }
}

/// Submits `submission`: in its kept session, when it has one.
pub(super) async fn submit(
    api: &StatementApi,
    owner: &Owner,
    submission: &Submission,
) -> Result<Submitted, NoAnswer> {
    let target = &submission.target;
    if !is_kept(target.session_id) {
        return api.engine.submit(submission).await;
    }
    let kept = load(&api.store, owner, target.session_id)
        .await
        .map_err(store_down)?;
    // Let go, or its notebook session ended or moved, after this statement's row took its id.
    let Some(mut kept) = kept else {
        return Ok(lost(api, owner, target, Lost::Over).await);
    };
    if kept.server_id.is_none() {
        let server_id = api.engine.open_kept(target).await?;
        let recorded = record(&api.store, owner, target, &server_id)
            .await
            .map_err(store_down)?;
        let Some(opened) = recorded else {
            return Ok(lost(api, owner, target, Lost::Over).await);
        };
        kept = opened;
    }
    // Another member or another mode is another engine session.
    if kept.member_id != Some(target.member_id) {
        return Ok(lost(api, owner, target, Lost::Restarted).await);
    }
    if kept.mode.as_deref() != Some(mode_word(target.mode)) {
        return Ok(lost(api, owner, target, Lost::RightsChanged).await);
    }
    let Some(server_id) = kept.server_id else {
        return Err(NoAnswer("the notebook session has no engine id".into()));
    };
    let position = (submission.catalog.is_some() || submission.schema.is_some())
        .then(|| format!("{:?}.{:?}", submission.catalog, submission.schema));
    // `USE` only when the asked position changes, so a cell's own `USE` lasts.
    let moves = position.filter(|p| kept.set_position.as_deref() != Some(p.as_str()));
    let answer = api
        .engine
        .submit_kept(submission, &server_id, moves.is_some())
        .await?;
    match &answer {
        Submitted::Refused(failure) if failure.class == CLOSED => {
            return Ok(lost(api, owner, target, Lost::Idle).await);
        }
        Submitted::Refused(failure) if failure.class.starts_with("INVALID_HANDLE.SESSION_") => {
            return Ok(lost(api, owner, target, Lost::Restarted).await);
        }
        Submitted::Accepted { .. } => {
            if let Some(position) = moves {
                // Not recorded: the next cell runs the same `USE` again.
                let _ = set_position(&api.store, owner, target.session_id, &position).await;
            }
        }
        _ => {}
    }
    Ok(answer)
}

fn store_down(_: StoreError) -> NoAnswer {
    NoAnswer("the notebook session could not be read".into())
}

/// Why a cell cannot run in its kept session.
#[derive(Debug, Clone, Copy)]
enum Lost {
    /// The engine ended it after it was idle.
    Idle,
    /// The engine, or the member, was replaced.
    Restarted,
    /// It may write and the cell may only read, or the other way round.
    RightsChanged,
    /// It was let go, or its notebook session ended or moved, before the cell was sent.
    Over,
}

impl Lost {
    const fn class(self) -> &'static str {
        match self {
            Self::Idle => CLOSED,
            Self::Restarted | Self::RightsChanged | Self::Over => CHANGED,
        }
    }

    const fn what(self) -> &'static str {
        match self {
            Self::Idle => "Your session on this compute ended after being idle",
            Self::Restarted => "Your session on this compute was restarted",
            Self::RightsChanged => {
                "What you may do on this compute changed, so your session on it ended"
            }
            Self::Over => "Your session on this compute ended before this cell ran",
        }
    }
}

/// Lets the session go and answers the refusal that says it is gone. The cell was not run.
async fn lost(api: &StatementApi, owner: &Owner, target: &Target, why: Lost) -> Submitted {
    // Not let go: the next cell finds it gone again and lets it go then.
    let _ = let_go(&api.store, owner, target.session_id).await;
    Submitted::Refused(EngineFailure {
        class: why.class().to_owned(),
        sqlstate: None,
        start: None,
        stop: None,
        message: format!(
            "{}: the catalog and schema it was in are gone. This cell did not run. Run your USE statement again, \
             then this cell.",
            why.what()
        ),
    })
}
