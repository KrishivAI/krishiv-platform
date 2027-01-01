// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine session a notebook session's SQL cells share, so `USE`, `SET` and temporary views last between cells.
//!
//! Its id is a version 8 UUID, unlike a statement's own session (version 7): a release of such a statement drops the
//! operation and keeps the session. A session the engine no longer has is forgotten, and the statement that found
//! out fails saying so: nothing is run again in a new session, which would not have what the cell relies on.

use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::StatementApi;
use super::engine::{EngineFailure, NoAnswer, Submission, Submitted, Target};
use crate::statements::Owner;

/// The session was restarted, or its member replaced.
const CHANGED: &str = "INVALID_HANDLE.SESSION_CHANGED";

/// A new kept session's id.
fn new_session_id() -> Uuid {
    uuid::Builder::from_custom_bytes(*Uuid::now_v7().as_bytes()).into_uuid()
}

/// Whether `session_id` is a kept session, which outlives its statements.
pub(super) fn is_kept(session_id: Uuid) -> bool {
    session_id.get_version_num() == 8
}

/// The engine session of the caller's live notebook session on the compute, recorded on its first cell. `None`: the
/// caller has no such notebook session there.
pub(super) async fn session_of(
    store: &Store,
    owner: &Owner,
    notebook_session: Uuid,
    compute_id: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let id = sqlx::query_scalar::<_, Uuid>(
        "UPDATE notebook_sessions SET connect_session_id = coalesce(connect_session_id, $5) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND person_id = $4 AND compute_id = $6 \
           AND ended_at IS NULL \
         RETURNING connect_session_id",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(notebook_session)
    .bind(owner.principal)
    .bind(new_session_id())
    .bind(compute_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// What is recorded of an opened session.
#[derive(sqlx::FromRow)]
struct Opened {
    connect_server_id: Option<String>,
    connect_member_id: Option<Uuid>,
    connect_mode: Option<String>,
    connect_position: Option<String>,
}

async fn load(
    store: &Store,
    owner: &Owner,
    session_id: Uuid,
) -> Result<Option<Opened>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let opened = sqlx::query_as::<_, Opened>(
        "SELECT connect_server_id, connect_member_id, connect_mode, connect_position FROM notebook_sessions \
         WHERE org_id = $1 AND workspace_id = $2 AND connect_session_id = $3 AND person_id = $4",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
    .bind(owner.principal)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(opened)
}

/// Records the opened session, unless another cell did first; either way the row as it then is.
async fn record(
    store: &Store,
    owner: &Owner,
    target: &Target,
    server_id: &str,
) -> Result<Option<Opened>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE notebook_sessions SET connect_server_id = $4, connect_member_id = $5, connect_mode = $6 \
         WHERE org_id = $1 AND workspace_id = $2 AND connect_session_id = $3 AND connect_server_id IS NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(target.session_id)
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
        "UPDATE notebook_sessions SET connect_position = $4 \
         WHERE org_id = $1 AND workspace_id = $2 AND connect_session_id = $3",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
    .bind(position)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Forgets a lost session: the next cell starts a new one.
async fn forget(store: &Store, owner: &Owner, session_id: Uuid) -> Result<(), StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE notebook_sessions SET connect_session_id = NULL, connect_server_id = NULL, \
             connect_member_id = NULL, connect_mode = NULL, connect_position = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND connect_session_id = $3",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(session_id)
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
pub(super) async fn prefer_member(api: &StatementApi, owner: &Owner, target: &mut Target) {
    if !is_kept(target.session_id) {
        return;
    }
    let Ok(mut tx) = api.store.workspace(owner.org_id, owner.workspace_id).await else {
        return;
    };
    let held = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT m.id, m.address FROM notebook_sessions s \
         JOIN compute_members m ON m.org_id = s.org_id AND m.workspace_id = s.workspace_id \
              AND m.id = s.connect_member_id \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.connect_session_id = $3 \
           AND m.state = 'running' AND m.accepts_new AND m.address IS NOT NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(target.session_id)
    .fetch_optional(&mut *tx)
    .await;
    if let Ok(Some((member_id, address))) = held {
        target.member_id = member_id;
        target.address = address;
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
    let opened = load(&api.store, owner, target.session_id)
        .await
        .map_err(store_down)?;
    // No row: the session was forgotten after this statement's row took its id.
    let Some(mut opened) = opened else {
        return Ok(lost(api, owner, target, CHANGED).await);
    };
    if opened.connect_server_id.is_none() {
        let server_id = api.engine.open_kept(target).await?;
        opened = record(&api.store, owner, target, &server_id)
            .await
            .map_err(store_down)?
            .ok_or_else(|| NoAnswer("the notebook session changed".into()))?;
    }
    // Another member or another mode is another engine session.
    if opened.connect_member_id != Some(target.member_id)
        || opened.connect_mode.as_deref() != Some(mode_word(target.mode))
    {
        return Ok(lost(api, owner, target, CHANGED).await);
    }
    let Some(server_id) = opened.connect_server_id else {
        return Err(NoAnswer("the notebook session has no engine id".into()));
    };
    let position = (submission.catalog.is_some() || submission.schema.is_some())
        .then(|| format!("{:?}.{:?}", submission.catalog, submission.schema));
    // `USE` only when the asked position changes, so a cell's own `USE` lasts.
    let moves = position.filter(|p| opened.connect_position.as_deref() != Some(p.as_str()));
    let answer = api
        .engine
        .submit_kept(submission, &server_id, moves.is_some())
        .await?;
    match &answer {
        Submitted::Refused(failure) if failure.class.starts_with("INVALID_HANDLE.SESSION_") => {
            return Ok(lost(api, owner, target, &failure.class).await);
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

/// Forgets the session and answers the refusal that says it is gone.
async fn lost(api: &StatementApi, owner: &Owner, target: &Target, class: &str) -> Submitted {
    // Not forgotten: the next cell finds it gone again and forgets it then.
    let _ = forget(&api.store, owner, target.session_id).await;
    let what = if class == "INVALID_HANDLE.SESSION_CLOSED" {
        "ended after being idle"
    } else {
        "was restarted"
    };
    Submitted::Refused(EngineFailure {
        class: class.to_owned(),
        sqlstate: None,
        start: None,
        stop: None,
        message: format!(
            "Your session on this compute {what}: temporary views and settings are gone. Run the cells that set \
             them up, then this one."
        ),
    })
}
