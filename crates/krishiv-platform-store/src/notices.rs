// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Notices: what a person is told of a change that concerns them (`api.md` section 3, `GET /api/v1/me/notices`).
//!
//! The module that makes a change calls [`write()`] in the change's transaction, so a notice exists if and only if
//! the change committed. Each notice also appends a `notice.created` event of its own ([`EVENT_SUBJECT`]), for the
//! person's stream `/me/events`.
//!
//! **A notice is its person's only.** The table is an organization's, so row security does not separate one person
//! from another: every read here takes the person. A notice's event is left out of what a workspace's or an
//! organization's readers get ([`outbox::read_after`], [`crate::webhooks::pending`]).
//!
//! **Who is told of something in a workspace** is [`members_reached`]: people who are members of it, so a notice
//! never tells anyone else that the workspace or the object exists.

use krishiv_platform_types::{NoticeId, PlatformId as _};
use uuid::Uuid;

use crate::outbox::{self, NewEvent};
use crate::{StoreError, TenantTx};

/// The `subject_type` of a notice's event.
pub const EVENT_SUBJECT: &str = "notice";

/// The type of a notice's event.
pub const EVENT: &str = "notice.created";

/// What a notice reports: the closed list of `api.md` section 3. A kind is added here with its writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An object, or the workspace, was shared with the person or with a team of theirs.
    ShareReceived,
    /// A way of signing in was added to the person's account.
    CredentialEnrolled,
    /// Somebody asks for access to an object the person owns.
    AccessRequestReceived,
    /// The person's request for access was approved.
    AccessRequestApproved,
    /// The person's request for access was declined.
    AccessRequestDeclined,
}

impl Kind {
    /// Every kind.
    pub const ALL: [Self; 5] = [
        Self::ShareReceived,
        Self::CredentialEnrolled,
        Self::AccessRequestReceived,
        Self::AccessRequestApproved,
        Self::AccessRequestDeclined,
    ];

    /// The kind as the row and the API have it.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::ShareReceived => "share.received",
            Self::CredentialEnrolled => "credential.enrolled",
            Self::AccessRequestReceived => "access_request.received",
            Self::AccessRequestApproved => "access_request.approved",
            Self::AccessRequestDeclined => "access_request.declined",
        }
    }
}

/// A notice to write.
#[derive(Debug, Clone, Copy)]
pub struct NewNotice<'a> {
    /// What it reports.
    pub kind: Kind,
    /// The workspace of what it reports; `None` for the person's own account.
    pub workspace: Option<Uuid>,
    /// The kind of thing it is about (`table`, `credential`).
    pub subject_kind: &'a str,
    /// Its id, as the API names it.
    pub subject_id: &'a str,
    /// Who made the change, as JSON text (the event's `actor`).
    pub actor: &'a str,
}

/// Writes `notice` to each of `people` and appends their events. A person named twice gets one. Three statements
/// for any number of people, none for nobody: a caller may hold the workspace's permission lock.
///
/// # Errors
/// [`StoreError::Refused`] for a workspace other than `tx`'s; the database, for a person who is not a principal of
/// the organization among others.
pub async fn write(
    tx: &mut TenantTx,
    notice: &NewNotice<'_>,
    people: &[Uuid],
) -> Result<(), StoreError> {
    let mut people = people.to_vec();
    people.sort_unstable();
    people.dedup();
    if people.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = people.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query!(
        "INSERT INTO notices (org_id, id, principal_id, workspace_id, kind, subject_kind, subject_id) \
         SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid, n.id, n.principal_id, $3, $4, $5, $6 \
         FROM unnest($1::uuid[], $2::uuid[]) AS n (id, principal_id)",
        &ids,
        &people,
        notice.workspace,
        notice.kind.word(),
        notice.subject_kind,
        notice.subject_id,
    )
    .execute(&mut **tx)
    .await?;
    let events: Vec<NewEvent> = ids
        .iter()
        .zip(&people)
        .map(|(id, person)| NewEvent {
            id: Uuid::new_v4(),
            kind: EVENT.to_owned(),
            workspace_id: notice.workspace,
            subject_type: EVENT_SUBJECT.to_owned(),
            subject_id: *id,
            seq: 1,
            actor: notice.actor.to_owned(),
            data: serde_json::json!({
                "notice_id": NoticeId::from_uuid(*id).to_string(),
                "kind": notice.kind.word(),
                "principal_id": person.to_string(),
            })
            .to_string(),
            schema: 1,
        })
        .collect();
    outbox::append_all(tx, &events).await
}

/// The people `principals` reach in `workspace`, in id order: each one that is a person, and each person in one that
/// is a team, if they are a member of the workspace. A service principal and an agent reach nobody.
///
/// # Errors
/// The database.
pub async fn members_reached(
    tx: &mut TenantTx,
    workspace: Uuid,
    principals: &[Uuid],
) -> Result<Vec<Uuid>, StoreError> {
    let people = sqlx::query_scalar!(
        "SELECT p.id FROM principals p \
         WHERE p.kind = 'person' AND p.state = 'active' \
           AND (p.id = ANY ($2) \
                OR EXISTS (SELECT 1 FROM team_members t WHERE t.team_id = ANY ($2) AND t.principal_id = p.id)) \
           AND EXISTS (SELECT 1 FROM workspace_members m WHERE m.workspace_id = $1 AND m.principal_id = p.id) \
         ORDER BY p.id",
        workspace,
        principals,
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(people)
}

/// A notice, as its person reads it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Notice {
    /// Its id.
    pub id: Uuid,
    /// The workspace of what it reports.
    pub workspace_id: Option<Uuid>,
    /// [`Kind::word`]. Text, not [`Kind`]: a server of the version before reads a newer one's rows.
    pub kind: String,
    /// The kind of thing it is about.
    pub subject_kind: String,
    /// Its id, as the API names it.
    pub subject_id: String,
    /// When the change was made (RFC 3339, to the microsecond).
    pub created_at: String,
    /// When the person dismissed it.
    pub dismissed_at: Option<String>,
}

/// Up to `limit` notices of `person`, newest first, after the one at `after` (its `created_at` and id).
///
/// # Errors
/// The database.
pub async fn list(
    tx: &mut TenantTx,
    person: Uuid,
    after: Option<(&str, Uuid)>,
    limit: i64,
) -> Result<Vec<Notice>, StoreError> {
    let rows = sqlx::query_as!(
        Notice,
        "SELECT id, workspace_id, kind, subject_kind, subject_id, \
                to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS \"created_at!\", \
                to_char(dismissed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS dismissed_at \
         FROM notices \
         WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid AND principal_id = $1 \
           AND ($2::text IS NULL OR (created_at, id) < ($2::text::timestamptz, $3::uuid)) \
         ORDER BY created_at DESC, id DESC LIMIT $4",
        person,
        after.map(|(at, _)| at),
        after.map(|(_, id)| id),
        limit,
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows)
}

/// Marks `person`'s notice `id` dismissed; a repeat keeps the first time. False when they have no such notice.
///
/// # Errors
/// The database.
pub async fn dismiss(tx: &mut TenantTx, person: Uuid, id: Uuid) -> Result<bool, StoreError> {
    let done = sqlx::query!(
        "UPDATE notices SET dismissed_at = coalesce(dismissed_at, now()) \
         WHERE org_id = nullif(current_setting('krishiv.org_id', true), '')::uuid AND principal_id = $1 AND id = $2",
        person,
        id,
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}
