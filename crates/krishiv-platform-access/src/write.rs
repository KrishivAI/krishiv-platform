// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one writer of `grants` (`catalog.md` section 5.1a): every write of a workspace grant goes through
//! [`grant_write`], in the caller's transaction (the `…/grants` routes, catalog's `PUT …/{id}/grants`, SQL
//! `GRANT` and `REVOKE`, an access request's `:approve`). The caller has made the decision (`MANAGE` on the
//! object, section 4) before it calls, and checked that each verb is one the object's kind takes.
//!
//! **In order**, in the caller's [`TenantTx`] (its organization and workspace):
//! 1. **What the call may not say.** A row both added and removed, or added twice with different ends, is
//!    [`WriteError::Both`]; an end on `MANAGE` is [`WriteError::EndOnManage`]. Rule 8's grant-time half (queue row
//!    X6 / AM-T6): an add that would give a principal of kind `agent` `MANAGE`, `WRITE`, `CREATE` or a secret's `READ`
//!    ([`never_an_agents`]) refuses the whole call ([`WriteError::Agent`]); the decision's use-time half counts no
//!    such right anyway. An add or a remove naming no principal of the organization is [`WriteError::NoGrantee`].
//!    An end that is not after the database's clock is [`WriteError::PastEnd`]. Nothing is written yet.
//! 2. **The trash** (`catalog.md` section 10): an add on a catalog securable that is in the trash refuses the whole
//!    call ([`WriteError::InTrash`]), so an `UNDROP` brings back no grant its drop did not leave. A remove is
//!    taken there as anywhere: it only takes access away, and refusing it would lose the revoke and give the
//!    access back with the `UNDROP`. The securable's row is share-locked by an add and by a remove, so no drop and no
//!    purge commits between this check and the write; a row that is gone refuses both ([`WriteError::Gone`]), or
//!    the write would leave a `grant_versions` row of nothing behind the purge. Locks go in one order: the
//!    workspace's permission lock (the caller's), the securable's row, its `grant_versions` row. A tag's row is
//!    locked the same way: a tag deleted since the caller resolved it refuses both, and a value it no longer takes
//!    refuses an add only.
//! 3. **The object's lock**: `INSERT … ON CONFLICT DO UPDATE … RETURNING version` on `grant_versions`, which
//!    makes the version-0 row of a never-granted object and locks the row either way; only then the read of the
//!    object's direct rows, so two writers of one object never both write from a stale read.
//! 4. **The object's lapsed rows go** (`grants_lapse`): they are grants no longer (row security hides them), and one
//!    would stand in the way of the same grant made again. When one went, the object's version is raised at once,
//!    so an `If-Match` from before the end is stale. Only then the `If-Match` compare ([`GrantOutcome::Stale`]).
//! 5. **The difference**: an add of a live row changes it only when it asks for another end ([`End`]); a remove of no
//!    row is no change. A call that changes nothing writes nothing more and answers [`Written::changed`] `false`
//!    (the lock row it made stays: this never rolls back the caller's transaction).
//! 6. **The writes**: the adds are inserted, the ends updated and the removes deleted. A live row can reach its end
//!    between the read and its write; the write then finds no row, the lapsed row is removed as in step 4, and an
//!    add is inserted anew.
//! 7. **When a row changed or lapsed**: the object's `grant_versions` row and the workspace's permission version
//!    (`workspace_permission_versions`) are raised; one audit record per changed row (`grant.create`,
//!    `grant.update`, `grant.delete`, from the caller's template: principal, client, support id) and per lapsed row
//!    (`grant.expire`, with no principal: nobody asked for it); one `grant.revoked` event per removed or lapsed row
//!    (subject `grant`, the row's id, sequence 1: a row is removed once) and one `grant.changed` event for the call
//!    (subject `workspace_permissions`, the workspace, its sequence the new permission version). Rule 8's cache
//!    drops the workspace's decisions on either.
//! 8. **When a row was added**: one `share.received` notice to each person the new rows reach who is a member of the
//!    workspace (a team's row reaches its members there), however many rows reach them, and none to the person who
//!    grants ([`notices::members_reached`]). Another end, a remove and a lapse tell nobody.
//!
//! [`crate::expiry`] removes the lapsed rows of objects nobody writes to, with the same helpers.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use krishiv_platform_store::notices::{self, NewNotice};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Object, Outcome, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::decision::{Kind, Verb, never_an_agents};
use crate::foreign::ForeignObject;

/// One grant row of an object: a verb (with its kind for `CREATE`) held by a grantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry {
    /// The verb.
    pub verb: Verb,
    /// The grantee: a principal or a team of the organization.
    pub grantee: Uuid,
}

/// What an add asks of the grant's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Nothing: a live row keeps the end it has, a new one has none.
    Keep,
    /// No end: a live row loses the one it has.
    Never,
    /// This time, to the microsecond (the store's precision).
    At(Timestamp),
}

impl End {
    /// The end a row that is not there yet gets, in microseconds since the epoch.
    fn of_new(self) -> Option<i64> {
        match self {
            Self::Keep | Self::Never => None,
            Self::At(at) => Some(at.as_microsecond()),
        }
    }

    /// The end a live row gets, from the one it has.
    fn of_live(self, has: Option<i64>) -> Option<i64> {
        match self {
            Self::Keep => has,
            Self::Never | Self::At(_) => self.of_new(),
        }
    }
}

/// One row to add, with its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Add {
    /// The row.
    pub entry: Entry,
    /// Its end.
    pub end: End,
}

impl From<Entry> for Add {
    /// An add that says nothing about the end.
    fn from(entry: Entry) -> Self {
        Self {
            entry,
            end: End::Keep,
        }
    }
}

/// One call of [`grant_write`].
#[derive(Debug, Clone, Copy)]
pub struct GrantWrite<'a> {
    /// The organization, the caller's transaction's.
    pub org: Uuid,
    /// The workspace, the caller's transaction's.
    pub workspace: Uuid,
    /// The object's kind.
    pub kind: Kind,
    /// The object's id (`grants.object_id`).
    pub object_id: &'a str,
    /// The object's id as the API names it, for the notices and the audit records: a refused or failed call's record
    /// has no other.
    pub object_wire: &'a str,
    /// The rows to add, or to give another end.
    pub adds: &'a [Add],
    /// The rows to remove.
    pub removes: &'a [Entry],
    /// Who grants (`grants.granted_by`): the caller, or the session's principal for SQL `GRANT`.
    pub granted_by: Uuid,
    /// The object's grants version the caller read (catalog's `PUT` `If-Match`); `None` compares nothing.
    pub if_match: Option<i64>,
    /// The audit record each changed row copies: its principal, actor, client and support id. Its id, table,
    /// action, outcome, object, privilege and details are set here.
    pub record: AuditRecord<'a>,
    /// The events' `actor`, as JSON text.
    pub actor: &'a str,
}

/// What [`grant_write`] did. Either way the caller commits: a stale call may have removed lapsed rows.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a stale call wrote none of its rows"]
pub enum GrantOutcome {
    /// The call's rows are as asked.
    Written(Written),
    /// `If-Match` names another version than the object's: none of the call's rows is written. The object's lapsed
    /// rows are gone, recorded and told, so the caller commits; a caller that sends `If-Match` has therefore
    /// written nothing else in the transaction.
    Stale {
        /// The version the caller sent.
        expected: i64,
        /// The object's version, after its lapsed rows went.
        current: i64,
    },
}

/// What a call that was not stale did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Whether the call changed a row (a lapsed row that went is not the call's change).
    pub changed: bool,
    /// The object's grants version after the call (unchanged when no row changed or lapsed).
    pub version: i64,
    /// The workspace's permission version after the call; `None` when no row changed or lapsed (it was not read).
    pub permission_version: Option<i64>,
    /// The rows added, in [`Entry`] order.
    pub added: Vec<Entry>,
    /// The live rows given another end, in [`Entry`] order.
    pub updated: Vec<Entry>,
    /// The rows removed, in [`Entry`] order.
    pub removed: Vec<Entry>,
}

/// Why [`grant_write`] wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// Rule 8: an agent is never granted this verb on this kind. Nothing was written.
    #[error("an agent is never granted {verb:?} on a {kind:?}")]
    Agent {
        /// The agent.
        grantee: Uuid,
        /// The verb.
        verb: Verb,
        /// The object's kind.
        kind: Kind,
    },
    /// An add or a remove names no principal of the organization. Nothing was written.
    #[error("no principal {0} in the organization")]
    NoGrantee(Uuid),
    /// One row is both added and removed, or added with two ends. Nothing was written.
    #[error("a row is both added and removed, or added with two ends: {0:?}")]
    Both(Entry),
    /// An add gives `MANAGE` an end: its holder could grant themself a right without one. Nothing was written.
    #[error("a MANAGE grant has no end: {0:?}")]
    EndOnManage(Entry),
    /// An add's end is not in the future. The caller rolls back: the end may have passed during the call, after
    /// other rows were written.
    #[error("the grant's end is not in the future: {0:?}")]
    PastEnd(Entry),
    /// An add on a catalog securable that is in the trash: `404`, as for an object that does not exist. Nothing
    /// was written.
    #[error("the {} {object_id} is in the trash", kind.word())]
    InTrash {
        /// The object's kind.
        kind: Kind,
        /// The object's id.
        object_id: String,
    },
    /// The catalog securable has no row, purged or deleted since the caller resolved it: `404`. Nothing was written.
    #[error("the {} {object_id} does not exist", kind.word())]
    Gone {
        /// The object's kind.
        kind: Kind,
        /// The object's id.
        object_id: String,
    },
    /// The store failed: the caller's transaction may be aborted and can only roll back.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for WriteError {
    fn from(error: sqlx::Error) -> Self {
        WriteError::Store(StoreError::from(error))
    }
}

/// Writes `call`'s adds and removes of one object's grants (module doc).
///
/// # Errors
/// [`WriteError::Agent`], [`WriteError::NoGrantee`], [`WriteError::Both`], [`WriteError::EndOnManage`],
/// [`WriteError::InTrash`] and [`WriteError::Gone`] before any statement that writes; [`WriteError::PastEnd`] before
/// one too, unless the end passes during the call; [`WriteError::Store`] when the database fails.
pub async fn grant_write(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
) -> Result<GrantOutcome, WriteError> {
    let (adds, removes) = rows_asked(call)?;
    refuse_agents(tx, call.kind, &adds, &removes).await?;
    refuse_past_ends(tx, &adds).await?;
    match lock_securable(tx, (call.org, call.workspace), call.kind, call.object_id).await? {
        Securable::Gone => {
            return Err(WriteError::Gone {
                kind: call.kind,
                object_id: call.object_id.to_owned(),
            });
        }
        Securable::ValueGone if !adds.is_empty() => {
            return Err(WriteError::Gone {
                kind: call.kind,
                object_id: call.object_id.to_owned(),
            });
        }
        Securable::InTrash if !adds.is_empty() => {
            return Err(WriteError::InTrash {
                kind: call.kind,
                object_id: call.object_id.to_owned(),
            });
        }
        Securable::ValueGone | Securable::InTrash | Securable::Live | Securable::NoTrash => {}
    }

    let on = On {
        workspace: call.workspace,
        object_type: call.kind.word(),
        object_id: call.object_id,
    };
    let mut version: i64 = sqlx::query_scalar(
        "INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3) \
         ON CONFLICT (org_id, workspace_id, object_type, object_id) \
         DO UPDATE SET version = grant_versions.version RETURNING version",
    )
    .bind(on.workspace)
    .bind(on.object_type)
    .bind(on.object_id)
    .fetch_one(&mut **tx)
    .await?;

    let mut current = direct_rows(tx, &on).await?;
    // After the read: a row that ends between the two is in `current` and in `lapsed`, never in neither.
    let mut lapsed = lapse(tx, &on).await?;
    current.retain(|_, row| !lapsed.iter().any(|gone| gone.id == row.id));
    if !lapsed.is_empty() {
        version = raise_object(tx, &on).await?.unwrap_or(version);
    }
    if let Some(expected) = call.if_match
        && expected != version
    {
        if !lapsed.is_empty() {
            let permissions = raise_permissions(tx, on.workspace).await?;
            record_lapsed(tx, &on, &lapsed, version).await?;
            changed_event(tx, &on, EXPIRY_ACTOR, permissions, version).await?;
        }
        return Ok(GrantOutcome::Stale {
            expected,
            current: version,
        });
    }

    let before = lapsed.len();
    let changes = write_rows(tx, call, &on, adds, removes, &current, &mut lapsed).await?;
    let changed = !changes.is_empty();
    if !changed && lapsed.is_empty() {
        return Ok(GrantOutcome::Written(Written {
            changed,
            version,
            permission_version: None,
            added: Vec::new(),
            updated: Vec::new(),
            removed: Vec::new(),
        }));
    }
    if changed || lapsed.len() > before {
        version = raise_object(tx, &on).await?.unwrap_or(version);
    }
    let permission_version = raise_permissions(tx, on.workspace).await?;
    record_lapsed(tx, &on, &lapsed, version).await?;
    for change in &changes {
        record(tx, call, change).await?;
        if change.what == What::Removed {
            let (verb, kind) = change.entry.verb.columns();
            let gone = Gone {
                id: change.id,
                verb,
                kind,
                grantee: change.entry.grantee,
            };
            revoked_event(tx, &on, call.actor, &gone, version).await?;
        }
    }
    let actor = if changed { call.actor } else { EXPIRY_ACTOR };
    changed_event(tx, &on, actor, permission_version, version).await?;
    share_notices(tx, call, &changes).await?;

    let of = |what: What| {
        let mut entries: Vec<Entry> = changes
            .iter()
            .filter(|c| c.what == what)
            .map(|c| c.entry)
            .collect();
        entries.sort_unstable();
        entries
    };
    Ok(GrantOutcome::Written(Written {
        changed,
        version,
        permission_version: Some(permission_version),
        added: of(What::Added),
        updated: of(What::Updated),
        removed: of(What::Removed),
    }))
}

/// Step 8: tells the people the added rows reach.
async fn share_notices(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
    changes: &[Change],
) -> Result<(), StoreError> {
    let grantees: Vec<Uuid> = changes
        .iter()
        .filter(|c| c.what == What::Added)
        .map(|c| c.entry.grantee)
        .collect();
    if grantees.is_empty() {
        return Ok(());
    }
    let mut people = notices::members_reached(tx, call.workspace, &grantees).await?;
    people.retain(|person| *person != call.granted_by);
    let notice = NewNotice {
        kind: notices::Kind::ShareReceived,
        workspace: Some(call.workspace),
        subject_kind: call.kind.word(),
        subject_id: call.object_wire,
        actor: call.actor,
    };
    notices::write(tx, &notice, &people).await
}

/// Step 1's checks that need no database: the adds with their ends, and the removes.
fn rows_asked(
    call: &GrantWrite<'_>,
) -> Result<(BTreeMap<Entry, End>, BTreeSet<Entry>), WriteError> {
    let removes: BTreeSet<Entry> = call.removes.iter().copied().collect();
    let mut adds = BTreeMap::new();
    for add in call.adds {
        if removes.contains(&add.entry)
            || adds
                .insert(add.entry, add.end)
                .is_some_and(|end| end != add.end)
        {
            return Err(WriteError::Both(add.entry));
        }
        if add.entry.verb == Verb::Manage && matches!(add.end, End::At(_)) {
            return Err(WriteError::EndOnManage(add.entry));
        }
    }
    Ok((adds, removes))
}

/// Step 6: the rows that differ. A row that reached its end since it was read joins `lapsed` instead.
async fn write_rows(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
    on: &On<'_>,
    adds: BTreeMap<Entry, End>,
    removes: BTreeSet<Entry>,
    current: &BTreeMap<Entry, Live>,
    lapsed: &mut Vec<Lapsed>,
) -> Result<Vec<Change>, WriteError> {
    let mut changes = Vec::new();
    for (entry, end) in adds {
        if let Some(live) = current.get(&entry) {
            let to = end.of_live(live.end);
            if to == live.end {
                continue;
            }
            let updated = sqlx::query(
                "UPDATE grants SET expires_at = $3::text::timestamptz WHERE workspace_id = $1 AND id = $2",
            )
            .bind(on.workspace)
            .bind(live.id)
            .bind(to.map(time_text).transpose()?)
            .execute(&mut **tx)
            .await
            .map_err(|error| past_end(error, entry, to))?
            .rows_affected();
            if updated > 0 {
                changes.push(Change {
                    what: What::Updated,
                    entry,
                    id: live.id,
                    from: live.end,
                    to,
                });
                continue;
            }
            lapsed.extend(lapse(tx, on).await?);
        }
        let to = end.of_new();
        let (verb, kind) = entry.verb.columns();
        let id = Uuid::new_v4();
        let inserted = sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by, \
             expires_at) \
             VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $7, $8, $9::text::timestamptz) \
             ON CONFLICT DO NOTHING",
        )
        .bind(on.workspace)
        .bind(id)
        .bind(on.object_type)
        .bind(on.object_id)
        .bind(verb)
        .bind(kind)
        .bind(entry.grantee)
        .bind(call.granted_by)
        .bind(to.map(time_text).transpose()?)
        .execute(&mut **tx)
        .await
        .map_err(|error| past_end(error, entry, to))?
        .rows_affected();
        if inserted > 0 {
            changes.push(Change {
                what: What::Added,
                entry,
                id,
                from: None,
                to,
            });
        }
    }
    for entry in removes {
        let Some(live) = current.get(&entry) else {
            continue;
        };
        let deleted = sqlx::query("DELETE FROM grants WHERE workspace_id = $1 AND id = $2")
            .bind(on.workspace)
            .bind(live.id)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if deleted > 0 {
            changes.push(Change {
                what: What::Removed,
                entry,
                id: live.id,
                from: live.end,
                to: None,
            });
        } else {
            lapsed.extend(lapse(tx, on).await?);
        }
    }
    Ok(changes)
}

/// `error` as [`WriteError::PastEnd`] when the row's end passed before the statement ran: the updated row would be
/// hidden from its writer (row security, `42501`), or ends before it begins (the table's check).
fn past_end(error: sqlx::Error, entry: Entry, to: Option<i64>) -> WriteError {
    let past = to.is_some()
        && error.as_database_error().is_some_and(|e| {
            e.code().as_deref() == Some("42501")
                || e.constraint() == Some("grants_expires_after_granted")
        });
    if past {
        WriteError::PastEnd(entry)
    } else {
        error.into()
    }
}

/// Microseconds since the epoch as RFC 3339 text.
pub(crate) fn time_text(micros: i64) -> Result<String, StoreError> {
    Timestamp::from_microsecond(micros)
        .map(|at| at.to_string())
        .map_err(|error| StoreError::Schema(format!("grants.expires_at {micros}: {error}")))
}

/// Step 1: no add ends in the past, by the database's clock (the one that ends it).
async fn refuse_past_ends(
    tx: &mut TenantTx,
    adds: &BTreeMap<Entry, End>,
) -> Result<(), WriteError> {
    if !adds.values().any(|end| matches!(end, End::At(_))) {
        return Ok(());
    }
    let now: i64 = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM statement_timestamp()) * 1000000)::bigint",
    )
    .fetch_one(&mut **tx)
    .await?;
    match adds
        .iter()
        .find(|(_, end)| end.of_new().is_some_and(|at| at <= now))
    {
        Some((entry, _)) => Err(WriteError::PastEnd(*entry)),
        None => Ok(()),
    }
}

/// Step 1: every named grantee is a principal of the organization, and no add gives an agent what rule 8 keeps
/// from it.
async fn refuse_agents(
    tx: &mut TenantTx,
    kind: Kind,
    adds: &BTreeMap<Entry, End>,
    removes: &BTreeSet<Entry>,
) -> Result<(), WriteError> {
    let ids: Vec<Uuid> = adds
        .keys()
        .chain(removes)
        .map(|e| e.grantee)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, kind FROM principals WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?;
    let kinds: BTreeMap<Uuid, String> = rows.into_iter().collect();
    if let Some(missing) = ids.iter().find(|id| !kinds.contains_key(id)) {
        return Err(WriteError::NoGrantee(*missing));
    }
    match adds.keys().find(|e| {
        kinds.get(&e.grantee).is_some_and(|k| k == "agent") && never_an_agents(e.verb, kind)
    }) {
        Some(e) => Err(WriteError::Agent {
            grantee: e.grantee,
            verb: e.verb,
            kind,
        }),
        None => Ok(()),
    }
}

/// The object a write or the sweep is on, in the transaction's organization and workspace.
#[derive(Debug, Clone, Copy)]
pub(crate) struct On<'a> {
    /// The workspace.
    pub(crate) workspace: Uuid,
    /// `grants.object_type`.
    pub(crate) object_type: &'a str,
    /// `grants.object_id`.
    pub(crate) object_id: &'a str,
}

/// A live direct row.
#[derive(Debug, Clone, Copy)]
struct Live {
    id: Uuid,
    /// Its end, in microseconds since the epoch.
    end: Option<i64>,
}

/// What the call did to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Added,
    Updated,
    Removed,
}

/// One row the call changed, with its end before and after.
#[derive(Debug, Clone, Copy)]
struct Change {
    what: What,
    entry: Entry,
    id: Uuid,
    from: Option<i64>,
    to: Option<i64>,
}

/// A row that reached its end and was removed.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Lapsed {
    /// Its id.
    pub(crate) id: Uuid,
    verb: String,
    kind: String,
    grantee_id: Uuid,
    granted_by: Uuid,
    ended: i64,
}

/// The removed row a `grant.revoked` event names.
struct Gone<'a> {
    id: Uuid,
    verb: &'a str,
    kind: &'a str,
    grantee: Uuid,
}

/// The `actor` of the events a grant's end makes, as JSON text: nobody removed the row.
pub(crate) const EXPIRY_ACTOR: &str = r#"{"system":"access.expired_grants"}"#;

/// What [`lock_securable`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Securable {
    /// A kind without a trash, or the id of a path, which has no row of its own.
    NoTrash,
    /// A live row, locked.
    Live,
    /// A row in the trash, locked.
    InTrash,
    /// A tag's row, locked, that no longer takes the value named (`<uuid>=<value>`): a grant on it can go, and none
    /// is made.
    ValueGone,
    /// No row has the id.
    Gone,
}

/// Step 2: the catalog securable `object_id` of the workspace, its row share-locked to the caller's commit against a
/// drop and the purge. A secret has no trash, but its row is one of `objects` and its drop deletes the row and its
/// grants, so it is locked as the others are; so are those of a connection, a storage credential and an external
/// location, whose deletes are as final. A tag has no trash either; its row is locked against its `DELETE` and against
/// a `PATCH` that takes the named value away. A schema or table of a foreign catalog
/// has no row, so its catalog's row is locked: no grant lands under a catalog that has been dropped.
pub(crate) async fn lock_securable(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    kind: Kind,
    object_id: &str,
) -> Result<Securable, StoreError> {
    let sql = match kind {
        Kind::Tag => return lock_tag(tx, (org, workspace), object_id).await,
        Kind::Catalog | Kind::ForeignCatalog => {
            "SELECT deleted_at IS NOT NULL FROM catalogs WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::Schema => {
            "SELECT deleted_at IS NOT NULL FROM schemas WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::Table
        | Kind::View
        | Kind::MetricView
        | Kind::MaterializedView
        | Kind::StreamingTable
        | Kind::Volume
        | Kind::Function
        | Kind::Secret
        | Kind::VolumePath => {
            "SELECT deleted_at IS NOT NULL FROM objects WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::Connection => {
            "SELECT false FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::StorageCredential => {
            "SELECT false FROM storage_credentials WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::ExternalLocation => {
            "SELECT false FROM external_locations WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE"
        }
        Kind::Workspace
        | Kind::Compute
        | Kind::Job
        | Kind::Pipeline
        | Kind::Deployment
        | Kind::Alert
        | Kind::App
        | Kind::Project
        | Kind::Branch
        | Kind::SavedQuery
        | Kind::Dashboard => return Ok(Securable::NoTrash),
    };
    // A folder of a volume has no row of its own: its volume's is locked.
    let object_id = match kind {
        Kind::VolumePath => object_id
            .split_once('/')
            .map_or(object_id, |(volume, _)| volume),
        _ => object_id,
    };
    let (sql, id) = match Uuid::parse_str(object_id) {
        Ok(id) => (sql, id),
        // A volume's paths are under a row that no drop of a foreign catalog touches.
        Err(_) if matches!(kind, Kind::Volume | Kind::VolumePath) || !object_id.contains('/') => {
            return Ok(Securable::NoTrash);
        }
        Err(_) => match (kind, ForeignObject::parse(object_id)) {
            (Kind::Schema, Some(object)) if object.table.is_none() => {
                (LOCK_FOREIGN_CATALOG, object.catalog)
            }
            (Kind::Table, Some(object)) if object.table.is_some() => {
                (LOCK_FOREIGN_CATALOG, object.catalog)
            }
            // Any other path names no object, and its grant would be written without a lock.
            _ => return Ok(Securable::Gone),
        },
    };
    let dropped: Option<bool> = sqlx::query_scalar(sql)
        .bind(id)
        .bind(org)
        .bind(workspace)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match dropped {
        None => Securable::Gone,
        Some(true) => Securable::InTrash,
        Some(false) => Securable::Live,
    })
}

/// The catalog's lock for a path ([`ForeignObject`]): a managed catalog has none.
const LOCK_FOREIGN_CATALOG: &str = "SELECT deleted_at IS NOT NULL FROM catalogs WHERE id = $1 AND org_id = $2 AND workspace_id = $3 \
     AND kind = 'foreign' FOR SHARE";

/// [`lock_securable`] of a tag (`<uuid>`) or of one of its values (`<uuid>=<value>`).
async fn lock_tag(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    object_id: &str,
) -> Result<Securable, StoreError> {
    let (tag, value) = match object_id.split_once('=') {
        Some((tag, value)) => (tag, Some(value)),
        None => (object_id, None),
    };
    let Ok(id) = Uuid::parse_str(tag) else {
        return Ok(Securable::NoTrash);
    };
    let values: Option<Vec<String>> =
        sqlx::query_scalar("SELECT allowed_values FROM tags WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE")
            .bind(id)
            .bind(org)
            .bind(workspace)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(match (values, value) {
        (None, _) => Securable::Gone,
        (Some(values), Some(value)) if !values.iter().any(|v| v == value) => Securable::ValueGone,
        (Some(_), _) => Securable::Live,
    })
}

/// The object's live direct rows, by entry. A row whose verb or kind is none [`Verb::columns`] writes fails the
/// read ([`StoreError::Schema`]).
async fn direct_rows(tx: &mut TenantTx, on: &On<'_>) -> Result<BTreeMap<Entry, Live>, WriteError> {
    let rows: Vec<(Uuid, String, String, Uuid, Option<i64>)> = sqlx::query_as(
        "SELECT id, verb, kind, grantee_id, (extract(epoch FROM expires_at) * 1000000)::bigint FROM grants \
         WHERE workspace_id = $1 AND object_type = $2 AND object_id = $3",
    )
    .bind(on.workspace)
    .bind(on.object_type)
    .bind(on.object_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(id, verb, kind, grantee, end)| {
            Verb::from_columns(&verb, &kind)
                .map(|verb| (Entry { verb, grantee }, Live { id, end }))
                .ok_or_else(|| {
                    WriteError::Store(StoreError::Schema(format!(
                        "grants row {id}: verb {verb:?} kind {kind:?}"
                    )))
                })
        })
        .collect()
}

/// Removes the object's lapsed rows and answers them, in id order. The caller holds the object's lock and records
/// them ([`record_lapsed`]).
pub(crate) async fn lapse(tx: &mut TenantTx, on: &On<'_>) -> Result<Vec<Lapsed>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT id, verb, kind, grantee_id, granted_by, \
         (extract(epoch FROM expires_at) * 1000000)::bigint AS ended FROM grants_lapse($1, $2)",
    )
    .bind(on.object_type)
    .bind(on.object_id)
    .fetch_all(&mut **tx)
    .await?)
}

/// Raises the object's grants version; `None` when the object has no version row (it was never granted, or is gone).
pub(crate) async fn raise_object(
    tx: &mut TenantTx,
    on: &On<'_>,
) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar(
        "UPDATE grant_versions SET version = version + 1 \
         WHERE workspace_id = $1 AND object_type = $2 AND object_id = $3 RETURNING version",
    )
    .bind(on.workspace)
    .bind(on.object_type)
    .bind(on.object_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Raises the workspace's permission version. After every object's lock, so no two writers wait for each other.
pub(crate) async fn raise_permissions(
    tx: &mut TenantTx,
    workspace: Uuid,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, 1) \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version + 1 RETURNING version",
    )
    .bind(workspace)
    .fetch_one(&mut **tx)
    .await?)
}

/// One `grant.expire` audit record and one `grant.revoked` event per lapsed row.
pub(crate) async fn record_lapsed(
    tx: &mut TenantTx,
    on: &On<'_>,
    lapsed: &[Lapsed],
    version: i64,
) -> Result<(), StoreError> {
    for row in lapsed {
        let id = row.id.to_string();
        let grantee = row.grantee_id.to_string();
        let granted_by = row.granted_by.to_string();
        let ended = time_text(row.ended)?;
        let mut details = vec![
            ("grant_id", id.as_str()),
            ("grantee_id", grantee.as_str()),
            ("granted_by", granted_by.as_str()),
            ("expires_at", ended.as_str()),
        ];
        if !row.kind.is_empty() {
            details.push(("kind", row.kind.as_str()));
        }
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            "grant.expire",
            Outcome::Allowed,
        );
        record.object = Some(on.object());
        record.privilege = Some(&row.verb);
        record.details = &details;
        write_record(tx, &record).await?;
        let gone = Gone {
            id: row.id,
            verb: &row.verb,
            kind: &row.kind,
            grantee: row.grantee_id,
        };
        revoked_event(tx, on, EXPIRY_ACTOR, &gone, version).await?;
    }
    Ok(())
}

impl<'a> On<'a> {
    fn object(&self) -> Object<'a> {
        Object {
            kind: self.object_type,
            id: Some(self.object_id),
            name: None,
        }
    }
}

/// The audit record of one row the call changed.
async fn record(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
    change: &Change,
) -> Result<(), StoreError> {
    let (verb, kind) = change.entry.verb.columns();
    let grantee = change.entry.grantee.to_string();
    let row = change.id.to_string();
    let from = change.from.map(time_text).transpose()?;
    let to = change.to.map(time_text).transpose()?;
    let mut details = vec![("grant_id", row.as_str()), ("grantee_id", grantee.as_str())];
    if !kind.is_empty() {
        details.push(("kind", kind));
    }
    if change.what == What::Added
        && let Some(to) = &to
    {
        details.push(("expires_at", to));
    }
    let end_changed = [audit::Change {
        field: "expires_at",
        before: from.as_deref(),
        after: to.as_deref(),
        secret: false,
    }];
    let mut record = call.record;
    record.id = Uuid::new_v4();
    record.table = RecordTable::Workspace;
    record.action = match change.what {
        What::Added => "grant.create",
        What::Updated => "grant.update",
        What::Removed => "grant.delete",
    };
    record.outcome = Outcome::Allowed;
    record.object = Some(Object {
        kind: call.kind.word(),
        id: Some(call.object_wire),
        name: None,
    });
    record.privilege = Some(verb);
    record.details = &details;
    if change.what == What::Updated {
        record.changes = &end_changed;
    }
    write_record(tx, &record).await?;
    Ok(())
}

/// The `grant.revoked` event of one removed row.
async fn revoked_event(
    tx: &mut TenantTx,
    on: &On<'_>,
    actor: &str,
    row: &Gone<'_>,
    version: i64,
) -> Result<(), StoreError> {
    let data = serde_json::json!({
        "object_type": on.object_type,
        "object_id": on.object_id,
        "grants_version": version,
        "verb": row.verb,
        "kind": row.kind,
        "grantee_id": row.grantee.to_string(),
    });
    event(
        tx,
        on.workspace,
        actor,
        "grant.revoked",
        ("grant", row.id, 1),
        &data,
    )
    .await
}

/// The one `grant.changed` event of a write of one object.
async fn changed_event(
    tx: &mut TenantTx,
    on: &On<'_>,
    actor: &str,
    permission_version: i64,
    version: i64,
) -> Result<(), StoreError> {
    let data = serde_json::json!({
        "object_type": on.object_type,
        "object_id": on.object_id,
        "grants_version": version,
    });
    permissions_event(tx, on.workspace, actor, permission_version, &data).await
}

/// A `grant.changed` event: its subject is the workspace's permissions, its sequence their new version.
pub(crate) async fn permissions_event(
    tx: &mut TenantTx,
    workspace: Uuid,
    actor: &str,
    permission_version: i64,
    data: &serde_json::Value,
) -> Result<(), StoreError> {
    let subject = ("workspace_permissions", workspace, permission_version);
    event(tx, workspace, actor, "grant.changed", subject, data).await
}

/// An event `kind` that a write of a tag or of its assignments raises: what a grant on the tag reads has changed, so
/// the workspace's permission version rises with it. Its subject and sequence are as in [`permissions_event`].
pub(crate) async fn tag_event(
    tx: &mut TenantTx,
    workspace: Uuid,
    actor: Uuid,
    kind: &str,
    data: &serde_json::Value,
) -> Result<(), StoreError> {
    let version = raise_permissions(tx, workspace).await?;
    let actor = serde_json::json!({ "principal_id": actor.to_string() }).to_string();
    let subject = ("workspace_permissions", workspace, version);
    event(tx, workspace, &actor, kind, subject, data).await
}

/// One outbox event, its subject's type, id and sequence in `subject`.
pub(crate) async fn event(
    tx: &mut TenantTx,
    workspace: Uuid,
    actor: &str,
    kind: &str,
    (subject_type, subject_id, seq): (&str, Uuid, i64),
    data: &serde_json::Value,
) -> Result<(), StoreError> {
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            workspace_id: Some(workspace),
            subject_type: subject_type.to_owned(),
            subject_id,
            seq,
            actor: actor.to_owned(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
}
