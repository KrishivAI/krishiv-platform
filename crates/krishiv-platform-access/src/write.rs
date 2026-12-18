// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one writer of `grants` (`catalog.md` section 5.1a): every write of a workspace grant goes through
//! [`grant_write`], in the caller's transaction (the `…/grants` routes, catalog's `PUT …/{id}/grants`, SQL
//! `GRANT` and `REVOKE`, an access request's `:approve`). The caller has made the decision (`MANAGE` on the
//! object, section 4) before it calls, and checked that each verb is one the object's kind takes.
//!
//! **In order**, in the caller's [`TenantTx`] (its organization and workspace):
//! 1. **Rule 8's grant-time half** (queue row X6 / AM-T6): an add that would give
//!    a principal of kind `agent` `MANAGE`, `WRITE` or a secret's `READ` ([`never_an_agents`]) refuses the whole
//!    call before anything is written ([`WriteError::Agent`]); the decision's use-time half counts no such right
//!    anyway. An add or a remove naming no principal of the organization is [`WriteError::NoGrantee`]. A row both
//!    added and removed in one call is [`WriteError::Both`].
//! 2. **The trash** (`catalog.md` section 10): an add on a catalog securable that is in the trash refuses the whole
//!    call ([`WriteError::InTrash`]), so an `UNDROP` brings back no grant its drop did not leave. A remove is
//!    taken there as anywhere: it only takes access away, and refusing it would lose the revoke and give the
//!    access back with the `UNDROP`. The securable's row is share-locked by an add and by a remove, so no drop and no
//!    purge commits between this check and the write; a row that is gone refuses both ([`WriteError::Gone`]), or
//!    the write would leave a `grant_versions` row of nothing behind the purge. Locks go in one order: the
//!    workspace's permission lock (the caller's), the securable's row, its `grant_versions` row.
//! 3. **The object's lock**: `INSERT … ON CONFLICT DO UPDATE … RETURNING version` on `grant_versions`, which
//!    makes the version-0 row of a never-granted object and locks the row either way; only then the `If-Match`
//!    compare ([`WriteError::Stale`]) and the read of the object's direct rows, so two writers of one object never
//!    both write from a stale read.
//! 4. **The difference**: an add that already exists and a remove that does not are no change. A call that changes
//!    nothing writes nothing more and answers [`Written::changed`] `false` (the lock row it made stays: this never
//!    rolls back the caller's transaction).
//! 5. **When a row changed**: the adds are inserted and the removes deleted; the object's `grant_versions` row and
//!    the workspace's permission version (`workspace_permission_versions`) are raised by one; one audit
//!    record per changed row (`grant.create`, `grant.delete`, from the caller's template: principal, client,
//!    support id); one `grant.revoked` event per removed row (subject `grant`, the row's id, sequence 1: a row is
//!    removed once) and one `grant.changed` event for the call (subject `workspace_permissions`, the workspace,
//!    its sequence the new permission version). Rule 8's cache drops the workspace's decisions on either.
//!
//! **Not here yet:** the `share.received` notices of the adds (row "A share's notice"): the store has no notices
//! table (`api.md` section 1a) yet; they are written here, in this transaction, once it has.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{AuditRecord, Object, RecordTable, write_record};
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use crate::decision::{Kind, Verb, never_an_agents};

/// One grant row of an object: a verb (with its kind for `CREATE`) held by a grantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entry {
    /// The verb.
    pub verb: Verb,
    /// The grantee: a principal or a team of the organization.
    pub grantee: Uuid,
}

/// One call of [`grant_write`].
#[derive(Debug, Clone, Copy)]
pub struct GrantWrite<'a> {
    /// The workspace, the caller's transaction's.
    pub workspace: Uuid,
    /// The object's kind.
    pub kind: Kind,
    /// The object's id (`grants.object_id`).
    pub object_id: &'a str,
    /// The object's id as the API names it, for the audit records: a refused or failed call's record has no other.
    pub object_wire: &'a str,
    /// The rows to add.
    pub adds: &'a [Entry],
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

/// What [`grant_write`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Whether a row changed.
    pub changed: bool,
    /// The object's grants version after the call (unchanged when nothing changed).
    pub version: i64,
    /// The workspace's permission version after the call; `None` when nothing changed (it was not read).
    pub permission_version: Option<i64>,
    /// The rows added, in [`Entry`] order.
    pub added: Vec<Entry>,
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
    /// One row is both added and removed. Nothing was written.
    #[error("a row is both added and removed: {0:?}")]
    Both(Entry),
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
    /// `If-Match` names another version than the object's. The lock row is made and held; nothing else written.
    #[error("the object's grants version is {current}, not {expected}")]
    Stale {
        /// The version the caller sent.
        expected: i64,
        /// The object's version.
        current: i64,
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
/// [`WriteError::Agent`], [`WriteError::NoGrantee`], [`WriteError::Both`], [`WriteError::InTrash`] and
/// [`WriteError::Gone`] before any statement that writes;
/// [`WriteError::Stale`] after the lock; [`WriteError::Store`] when the database fails.
pub async fn grant_write(tx: &mut TenantTx, call: &GrantWrite<'_>) -> Result<Written, WriteError> {
    let adds: BTreeSet<Entry> = call.adds.iter().copied().collect();
    let removes: BTreeSet<Entry> = call.removes.iter().copied().collect();
    if let Some(both) = adds.intersection(&removes).next() {
        return Err(WriteError::Both(*both));
    }
    refuse_agents(tx, call.kind, &adds, &removes).await?;
    match lock_securable(tx, call.kind, call.object_id).await? {
        Securable::Gone => {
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
        Securable::InTrash | Securable::Live | Securable::NoTrash => {}
    }

    let object_type = call.kind.word();
    let version: i64 = sqlx::query_scalar(
        "INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3) \
         ON CONFLICT (org_id, workspace_id, object_type, object_id) \
         DO UPDATE SET version = grant_versions.version RETURNING version",
    )
    .bind(call.workspace)
    .bind(object_type)
    .bind(call.object_id)
    .fetch_one(&mut **tx)
    .await?;
    if let Some(expected) = call.if_match
        && expected != version
    {
        return Err(WriteError::Stale {
            expected,
            current: version,
        });
    }

    let current = direct_rows(tx, call.workspace, object_type, call.object_id).await?;
    let added: Vec<Entry> = adds
        .into_iter()
        .filter(|e| !current.contains_key(e))
        .collect();
    let removed: Vec<(Entry, Uuid)> = removes
        .into_iter()
        .filter_map(|e| current.get(&e).map(|id| (e, *id)))
        .collect();
    if added.is_empty() && removed.is_empty() {
        return Ok(Written {
            changed: false,
            version,
            permission_version: None,
            added,
            removed: Vec::new(),
        });
    }

    let mut audit = Vec::with_capacity(added.len() + removed.len());
    for entry in &added {
        let (verb, kind) = entry.verb.columns();
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES (current_setting('krishiv.org_id')::uuid, $1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT DO NOTHING",
        )
        .bind(call.workspace)
        .bind(id)
        .bind(object_type)
        .bind(call.object_id)
        .bind(verb)
        .bind(kind)
        .bind(entry.grantee)
        .bind(call.granted_by)
        .execute(&mut **tx)
        .await?;
        audit.push(("grant.create", *entry, id));
    }
    for (entry, id) in &removed {
        sqlx::query("DELETE FROM grants WHERE workspace_id = $1 AND id = $2")
            .bind(call.workspace)
            .bind(id)
            .execute(&mut **tx)
            .await?;
        audit.push(("grant.delete", *entry, *id));
    }

    let version: i64 = sqlx::query_scalar(
        "UPDATE grant_versions SET version = version + 1 \
         WHERE workspace_id = $1 AND object_type = $2 AND object_id = $3 RETURNING version",
    )
    .bind(call.workspace)
    .bind(object_type)
    .bind(call.object_id)
    .fetch_one(&mut **tx)
    .await?;
    let permission_version: i64 = sqlx::query_scalar(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, 1) \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version + 1 RETURNING version",
    )
    .bind(call.workspace)
    .fetch_one(&mut **tx)
    .await?;

    for (action, entry, row) in &audit {
        record(tx, call, action, entry, *row).await?;
    }
    for (entry, row) in &removed {
        event(
            tx,
            call,
            "grant.revoked",
            "grant",
            *row,
            1,
            Some(entry),
            version,
        )
        .await?;
    }
    event(
        tx,
        call,
        "grant.changed",
        "workspace_permissions",
        call.workspace,
        permission_version,
        None,
        version,
    )
    .await?;

    Ok(Written {
        changed: true,
        version,
        permission_version: Some(permission_version),
        added,
        removed: removed.into_iter().map(|(e, _)| e).collect(),
    })
}

/// Step 1: every named grantee is a principal of the organization, and no add gives an agent what rule 8 keeps
/// from it.
async fn refuse_agents(
    tx: &mut TenantTx,
    kind: Kind,
    adds: &BTreeSet<Entry>,
    removes: &BTreeSet<Entry>,
) -> Result<(), WriteError> {
    let ids: Vec<Uuid> = adds
        .iter()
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
    match adds.iter().find(|e| {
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

/// What [`lock_securable`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Securable {
    /// A kind without a trash, or the id of a path, which has no row of its own.
    NoTrash,
    /// A live row, locked.
    Live,
    /// A row in the trash, locked.
    InTrash,
    /// No row has the id.
    Gone,
}

/// Step 2: the catalog securable `object_id`, its row share-locked to the caller's commit against a drop and the
/// purge. A secret has no trash, but its row is one of `objects` and its drop deletes the row and its grants, so it is
/// locked as the others are.
async fn lock_securable(
    tx: &mut TenantTx,
    kind: Kind,
    object_id: &str,
) -> Result<Securable, WriteError> {
    let sql = match kind {
        Kind::Catalog | Kind::ForeignCatalog => {
            "SELECT deleted_at IS NOT NULL FROM catalogs WHERE id = $1 FOR SHARE"
        }
        Kind::Schema => "SELECT deleted_at IS NOT NULL FROM schemas WHERE id = $1 FOR SHARE",
        Kind::Table
        | Kind::View
        | Kind::MetricView
        | Kind::MaterializedView
        | Kind::StreamingTable
        | Kind::Volume
        | Kind::Function
        | Kind::Secret => "SELECT deleted_at IS NOT NULL FROM objects WHERE id = $1 FOR SHARE",
        Kind::Workspace
        | Kind::Connection
        | Kind::StorageCredential
        | Kind::ExternalLocation
        | Kind::Compute
        | Kind::Job
        | Kind::Pipeline
        | Kind::Deployment
        | Kind::Alert
        | Kind::App
        | Kind::Project
        | Kind::Branch => return Ok(Securable::NoTrash),
    };
    let Ok(id) = Uuid::parse_str(object_id) else {
        return Ok(Securable::NoTrash);
    };
    let dropped: Option<bool> = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match dropped {
        None => Securable::Gone,
        Some(true) => Securable::InTrash,
        Some(false) => Securable::Live,
    })
}

/// The object's direct rows, by entry, with their ids. A row whose verb or kind is none [`Verb::columns`] writes
/// fails the read ([`StoreError::Schema`]).
async fn direct_rows(
    tx: &mut TenantTx,
    workspace: Uuid,
    object_type: &str,
    object_id: &str,
) -> Result<BTreeMap<Entry, Uuid>, WriteError> {
    let rows: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(
        "SELECT id, verb, kind, grantee_id FROM grants \
         WHERE workspace_id = $1 AND object_type = $2 AND object_id = $3",
    )
    .bind(workspace)
    .bind(object_type)
    .bind(object_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(id, verb, kind, grantee)| {
            Verb::from_columns(&verb, &kind)
                .map(|verb| (Entry { verb, grantee }, id))
                .ok_or_else(|| {
                    WriteError::Store(StoreError::Schema(format!(
                        "grants row {id}: verb {verb:?} kind {kind:?}"
                    )))
                })
        })
        .collect()
}

/// The audit record of one changed row.
async fn record(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
    action: &str,
    entry: &Entry,
    row: Uuid,
) -> Result<(), WriteError> {
    let (verb, kind) = entry.verb.columns();
    let grantee = entry.grantee.to_string();
    let row = row.to_string();
    let details = [
        ("grant_id", row.as_str()),
        ("grantee_id", grantee.as_str()),
        ("kind", kind),
    ];
    let mut record = call.record;
    record.id = Uuid::new_v4();
    record.table = RecordTable::Workspace;
    record.action = action;
    record.outcome = krishiv_platform_store::records::audit::Outcome::Allowed;
    record.object = Some(Object {
        kind: call.kind.word(),
        id: Some(call.object_wire),
        name: None,
    });
    record.privilege = Some(verb);
    record.details = if kind.is_empty() {
        &details[..2]
    } else {
        &details
    };
    write_record(tx, &record).await?;
    Ok(())
}

/// One outbox event of the call.
#[expect(
    clippy::too_many_arguments,
    reason = "one private helper of the two event shapes"
)]
async fn event(
    tx: &mut TenantTx,
    call: &GrantWrite<'_>,
    kind: &str,
    subject_type: &str,
    subject_id: Uuid,
    seq: i64,
    entry: Option<&Entry>,
    version: i64,
) -> Result<(), WriteError> {
    let mut data = serde_json::json!({
        "object_type": call.kind.word(),
        "object_id": call.object_id,
        "grants_version": version,
    });
    if let Some(entry) = entry {
        let (verb, verb_kind) = entry.verb.columns();
        data["verb"] = verb.into();
        data["kind"] = verb_kind.into();
        data["grantee_id"] = entry.grantee.to_string().into();
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            workspace_id: Some(call.workspace),
            subject_type: subject_type.to_owned(),
            subject_id,
            seq,
            actor: call.actor.to_owned(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}
