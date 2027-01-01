// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The events that take a right away, read from the outbox of every organization, and whom they hit.
//!
//! Everything here reads as the cross-organization role with no holder set, so it sees every organization's rows. It
//! writes nothing.

use krishiv_platform_api::sandboxes::SandboxKey;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{OrgId, PlatformId, Revocation, SandboxId, WorkspaceId};
use uuid::Uuid;

/// The most events one read takes.
pub const PAGE: i64 = 500;

/// What came after a position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// What the events take away, in their order.
    pub revocations: Vec<Revocation>,
    /// The position to read after next time.
    pub through: i64,
    /// Whether there may be more at once.
    pub more: bool,
}

/// The newest position of any event, also of one that housekeeping has removed.
///
/// # Errors
/// [`StoreError`].
pub async fn newest(store: &Store) -> Result<i64, StoreError> {
    let mut tx = store.cross_organization().await?;
    let newest = sqlx::query_scalar!(
        r#"SELECT greatest((SELECT max(position) FROM outbox), (SELECT removed_through FROM outbox_floor), 0)
               AS "newest!""#,
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(newest)
}

/// The events after `position` that take a right away, at most [`PAGE`]. `None`: housekeeping has removed events
/// after `position`, so the reader does not know what it missed.
///
/// # Errors
/// [`StoreError`].
pub async fn after(store: &Store, position: i64) -> Result<Option<Page>, StoreError> {
    // Before the events: one that gets its position in between is read the next time.
    let newest = newest(store).await?;
    let mut tx = store.cross_organization().await?;
    let kinds = Revocation::KINDS.map(str::to_owned);
    let rows = sqlx::query!(
        r#"SELECT position AS "position!", type AS kind, org_id, workspace_id, subject_id, data::text AS "data!"
           FROM outbox WHERE type = ANY($1) AND position > $2 AND position <= $3
           ORDER BY position LIMIT $4"#,
        &kinds[..],
        position,
        newest,
        PAGE,
    )
    .fetch_all(&mut *tx)
    .await?;
    // After the events: what was removed before they were read is below it.
    let floor = sqlx::query_scalar!("SELECT removed_through FROM outbox_floor")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    if position < floor {
        return Ok(None);
    }
    let more = i64::try_from(rows.len()).is_ok_and(|read| read >= PAGE);
    let through = match rows.last() {
        Some(last) if more => last.position,
        _ => newest.max(position),
    };
    let revocations = rows
        .iter()
        .filter_map(|r| {
            Revocation::of_event(&r.kind, r.org_id, r.workspace_id, r.subject_id, &r.data)
        })
        .collect();
    Ok(Some(Page {
        revocations,
        through,
        more,
    }))
}

/// The sandboxes of a principal that are not ending, in every workspace of the organization.
///
/// # Errors
/// [`StoreError`].
pub async fn live_of_owner(
    store: &Store,
    org: Uuid,
    owner: Uuid,
) -> Result<Vec<SandboxKey>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query!(
        "SELECT org_id, workspace_id, id FROM sandboxes
         WHERE org_id = $1 AND owner_principal_id = $2 AND state IN ('requested', 'starting', 'running')
         ORDER BY id",
        org,
        owner,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|r| SandboxKey {
            org: OrgId::from_uuid(r.org_id),
            workspace: WorkspaceId::from_uuid(r.workspace_id),
            id: SandboxId::from_uuid(r.id),
        })
        .collect())
}
