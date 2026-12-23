// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The retention periods and legal holds a tenant sets (10.4 and 12, AU-T8's API part), each change with its
//! audit record in the same transaction (section 5.1 rule 1).
//!
//! **Scope is the transaction's.** In a workspace transaction a period is that workspace's
//! (`retention_settings`), in an organization-root one the organization's (`org_retention_settings`), and its
//! record goes to `audit_records` or `org_audit_records`. Legal holds are the organization's: they need an
//! organization-root transaction. Nothing here checks the caller's right; the routes do, before they call.
//!
//! **The period in effect** is read in section 10.1's order and clamped exactly as [`super::retention`]'s
//! deletes read it (a test compares the two). A change is refused past the plan's bound; a stored setting past
//! it (a plan that shrank) still reads clamped.
//!
//! **Versions.** Changes of one holder's periods are taken one at a time (the holder's row is locked), so the
//! `before` of a record is what the change replaced. A row's first version is the database clock's microseconds
//! and each change adds one, so a setting cleared and set again never repeats a version a reader still holds.

use sqlx::PgConnection;
use uuid::Uuid;

use super::audit::{AuditRecord, Change, Object, Outcome, RecordTable, write_record};
use super::retention::MAX_DAYS;
use crate::{StoreError, TenantTx};

/// The records' retention class (section 10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// `access.audit`.
    Audit,
    /// Query history, job, pipeline, ingest and lineage records.
    History,
    /// Billing usage and compute intervals.
    Usage,
    /// Stream samples.
    Samples,
}

impl Class {
    /// Every class, in the spec's order.
    pub const ALL: [Self; 4] = [Self::Audit, Self::History, Self::Usage, Self::Samples];

    /// The class's name, as the tables and the route's path have it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Audit => "audit",
            Self::History => "history",
            Self::Usage => "usage",
            Self::Samples => "samples",
        }
    }

    /// The class of a name, if there is one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

/// The holder's own stored period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The days stored, before any clamp.
    pub days: i32,
    /// The principal that set it.
    pub set_by: String,
    /// The row's version, for `If-Match`.
    pub version: i64,
}

/// One class's period of the transaction's holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    /// The holder's own setting; `None` when it uses its organization's or its plan's.
    pub setting: Option<Setting>,
    /// The days in effect; `None`: every row is kept (a legal hold, a plan with no default, or "by contract" with
    /// no setting).
    pub days: Option<i32>,
    /// The longest period a change may set.
    pub bound: i32,
    /// Whether a legal hold of the organization keeps every row now.
    pub held: bool,
}

impl Period {
    /// The setting's version; `0` when there is none.
    #[must_use]
    pub fn version(&self) -> i64 {
        self.setting.as_ref().map_or(0, |s| s.version)
    }
}

/// What a change of a period came to; only [`Changed::Done`] wrote anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    /// Changed and recorded: the period now.
    Done(Period),
    /// The holder (the organization, or the workspace) does not exist.
    NoHolder,
    /// The caller's version is not the current one.
    Stale(Period),
    /// The days are not from 1 to the bound.
    OutOfPlan {
        /// The plan's bound.
        bound: i32,
    },
    /// There was no setting to clear.
    Unset(Period),
}

/// A legal hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    /// Its id.
    pub id: Uuid,
    /// Why.
    pub reason: String,
    /// The principal that placed it.
    pub set_by: String,
    /// When it was placed, in microseconds since the epoch.
    pub set_at_us: i64,
    /// When it was lifted, in microseconds since the epoch; `None` while it holds.
    pub lifted_at_us: Option<i64>,
}

/// What lifting a hold came to; only [`Lifted::Done`] wrote anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifted {
    /// Lifted and recorded.
    Done(Hold),
    /// It was lifted before.
    Already(Hold),
    /// The organization has no such hold.
    NotFound,
}

/// The transaction's holder.
struct Scope {
    table: RecordTable,
    org: String,
    workspace: Option<String>,
}

impl Scope {
    /// The id a record names the holder by.
    fn object_id(&self) -> &str {
        self.workspace.as_deref().unwrap_or(&self.org)
    }
}

async fn scope(tx: &mut PgConnection) -> Result<Scope, StoreError> {
    let row = sqlx::query!(
        r#"SELECT current_setting('krishiv.org_id') AS "org!",
                  nullif(current_setting('krishiv.workspace_id', true), '') AS workspace"#
    )
    .fetch_one(&mut *tx)
    .await?;
    Ok(Scope {
        table: if row.workspace.is_some() {
            RecordTable::Workspace
        } else {
            RecordTable::Organization
        },
        org: row.org,
        workspace: row.workspace,
    })
}

/// The period of `class` of the transaction's holder; `None` when the holder does not exist.
///
/// # Errors
/// [`StoreError::Database`] when the statement fails.
pub async fn period(tx: &mut TenantTx, class: Class) -> Result<Option<Period>, StoreError> {
    let tx: &mut PgConnection = tx;
    read(tx, class).await
}

async fn read(tx: &mut PgConnection, class: Class) -> Result<Option<Period>, StoreError> {
    let row = sqlx::query!(
        r#"WITH s AS (
               SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid AS org_id,
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS workspace_id
           )
           SELECT CASE WHEN s.workspace_id IS NULL THEN os.days ELSE ws.days END AS own_days,
                  CASE WHEN s.workspace_id IS NULL THEN os.set_by ELSE ws.set_by END AS own_set_by,
                  CASE WHEN s.workspace_id IS NULL THEN os.version ELSE ws.version END AS own_version,
                  CASE WHEN x.held OR d.plan IS NULL THEN NULL
                       WHEN x.setting IS NULL THEN d.days
                       WHEN d.days IS NULL OR o.plan = 'open' THEN x.setting
                       ELSE least(x.setting, d.days) END AS days,
                  CASE WHEN d.days IS NULL OR o.plan = 'open' THEN $2 ELSE least(d.days, $2) END AS "bound!",
                  x.held AS "held!"
           FROM s
           JOIN organizations o ON o.id = s.org_id
           LEFT JOIN workspaces w ON w.org_id = s.org_id AND w.id = s.workspace_id
           LEFT JOIN records_retention_defaults d ON d.plan = o.plan AND d.class = $1
           LEFT JOIN org_retention_settings os ON os.org_id = s.org_id AND os.class = $1
           LEFT JOIN retention_settings ws
               ON ws.org_id = s.org_id AND ws.workspace_id = s.workspace_id AND ws.class = $1
           CROSS JOIN LATERAL (
               SELECT CASE WHEN coalesce(ws.days, os.days) IS NULL THEN NULL
                           ELSE least(coalesce(ws.days, os.days), $2) END AS setting,
                      EXISTS (SELECT 1 FROM legal_holds h WHERE h.org_id = s.org_id AND h.lifted_at IS NULL) AS held
           ) x
           WHERE s.workspace_id IS NULL OR w.id IS NOT NULL"#,
        class.as_str(),
        MAX_DAYS,
    )
    .fetch_optional(&mut *tx)
    .await?;
    Ok(row.map(|r| Period {
        setting: match (r.own_days, r.own_set_by, r.own_version) {
            (Some(days), Some(set_by), Some(version)) => Some(Setting {
                days,
                set_by,
                version,
            }),
            _ => None,
        },
        days: r.days,
        bound: r.bound,
        held: r.held,
    }))
}

/// Locks the holder's row, so its periods change one at a time; whether it exists.
async fn lock_holder(tx: &mut PgConnection, scope: &Scope) -> Result<bool, StoreError> {
    let found = if let Some(workspace) = &scope.workspace {
        sqlx::query_scalar!(
            r#"SELECT 1 AS "one!" FROM workspaces
               WHERE org_id = $1::text::uuid AND id = $2::text::uuid FOR NO KEY UPDATE"#,
            scope.org,
            workspace
        )
        .fetch_optional(&mut *tx)
        .await?
    } else {
        sqlx::query_scalar!(
            r#"SELECT 1 AS "one!" FROM organizations WHERE id = $1::text::uuid FOR NO KEY UPDATE"#,
            scope.org
        )
        .fetch_optional(&mut *tx)
        .await?
    };
    Ok(found.is_some())
}

/// The savepoint a change and its record are made under: a refused record rolls the change back to it, so a failed
/// audit write leaves nothing a commit could keep.
const CHANGE: &str = "SAVEPOINT records_change";

/// Runs one savepoint statement.
async fn savepoint(tx: &mut PgConnection, statement: &'static str) -> Result<(), StoreError> {
    sqlx::raw_sql(statement).execute(&mut *tx).await?;
    Ok(())
}

/// Writes a change's record; when the write fails, undoes the change back to [`CHANGE`] first.
async fn write_change_record(
    tx: &mut TenantTx,
    record: &AuditRecord<'_>,
) -> Result<(), StoreError> {
    if let Err(e) = write_record(tx, record).await {
        savepoint(tx, "ROLLBACK TO SAVEPOINT records_change").await?;
        return Err(e);
    }
    savepoint(tx, "RELEASE SAVEPOINT records_change").await
}

/// The legal holds' lock of the organization `org`, a transaction advisory lock: [`place_hold`] takes it exclusive,
/// each retention delete step shared ([`crate::records::retention`]), so a hold that commits during a step is seen by
/// the statements after it and a step never deletes under a hold placed while it ran. A lock key, not a row lock: the
/// cross-organization role the deletes run as may not lock `organizations` rows.
const HOLD_LOCK: &str = "krishiv.legal_hold:";

/// Shared by every placement until it commits, and exclusive for the drop of a month of `vended_keys`
/// (`vended_keys_partition_drop()`), which so sees each hold or runs before it. One key for the install: a month has
/// more organizations than there are advisory locks to take one each.
const PLACEMENTS_LOCK: &str =
    "SELECT pg_advisory_xact_lock_shared(hashtextextended('krishiv.legal_hold', 0))";

/// Takes the [`HOLD_LOCK`] of an organization with the advisory-lock function named: the key is written once, so the
/// two sides cannot drift apart.
macro_rules! hold_lock {
    ($tx:expr, $function:tt, $org:expr) => {
        sqlx::query!(
            "SELECT " + $function + "(hashtextextended($1 || $2::text::uuid::text, 0)) AS locked",
            HOLD_LOCK,
            $org,
        )
        .fetch_one(&mut *$tx)
        .await
        .map(|_| ())
    };
}

/// A placement's side of the [`HOLD_LOCK`]: exclusive, until the transaction ends.
async fn lock_holds(tx: &mut PgConnection, org: &str) -> Result<(), StoreError> {
    Ok(hold_lock!(tx, "pg_advisory_xact_lock", org)?)
}

/// A retention delete step's side of the hold lock: shared, until the transaction ends.
///
/// # Errors
/// The store.
pub async fn share_holds(tx: &mut PgConnection, org: &str) -> Result<(), StoreError> {
    Ok(hold_lock!(tx, "pg_advisory_xact_lock_shared", org)?)
}

/// The principal a change is made by: the record's.
fn set_by<'a>(who: &AuditRecord<'a>) -> Result<&'a str, StoreError> {
    who.principal.map(|p| p.id).ok_or_else(|| {
        StoreError::Refused("a retention change names its principal in its record".to_owned())
    })
}

/// Sets the holder's own period of `class`. `if_match` is the version the caller read (`0`: no setting), `None`
/// to take the last write. `who` carries the record's id and the caller's fields; its table, action
/// (`retention.update`), outcome, object and changes are set here.
///
/// # Errors
/// [`StoreError::Refused`] when `who` has no principal; [`StoreError::Database`] when a statement fails.
pub async fn set_period(
    tx: &mut TenantTx,
    class: Class,
    days: i32,
    if_match: Option<i64>,
    who: &AuditRecord<'_>,
) -> Result<Changed, StoreError> {
    let by = set_by(who)?;
    let scope = scope(tx).await?;
    let Some(before) = locked(tx, &scope, class).await? else {
        return Ok(Changed::NoHolder);
    };
    if if_match.is_some_and(|v| v != before.version()) {
        return Ok(Changed::Stale(before));
    }
    if days < 1 || days > before.bound {
        return Ok(Changed::OutOfPlan {
            bound: before.bound,
        });
    }
    savepoint(tx, CHANGE).await?;
    if let Some(workspace) = &scope.workspace {
        sqlx::query!(
            "INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by, version) \
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, \
                     (extract(epoch FROM clock_timestamp()) * 1000000)::bigint) \
             ON CONFLICT (org_id, workspace_id, class) DO UPDATE \
             SET days = excluded.days, set_by = excluded.set_by, version = retention_settings.version + 1",
            scope.org,
            workspace,
            class.as_str(),
            days,
            by,
        )
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by, version) \
             VALUES ($1::text::uuid, $2, $3, $4, (extract(epoch FROM clock_timestamp()) * 1000000)::bigint) \
             ON CONFLICT (org_id, class) DO UPDATE \
             SET days = excluded.days, set_by = excluded.set_by, version = org_retention_settings.version + 1",
            scope.org,
            class.as_str(),
            days,
            by,
        )
        .execute(&mut **tx)
        .await?;
    }
    record_period(
        tx,
        &scope,
        class,
        "retention.update",
        &before,
        Some(days),
        who,
    )
    .await
}

/// Clears the holder's own period of `class`: a workspace falls back to its organization's, an organization to its
/// plan's. `if_match` and `who` as [`set_period`]'s; the action is `retention.delete`.
///
/// # Errors
/// As [`set_period`]'s.
pub async fn clear_period(
    tx: &mut TenantTx,
    class: Class,
    if_match: Option<i64>,
    who: &AuditRecord<'_>,
) -> Result<Changed, StoreError> {
    set_by(who)?;
    let scope = scope(tx).await?;
    let Some(before) = locked(tx, &scope, class).await? else {
        return Ok(Changed::NoHolder);
    };
    if if_match.is_some_and(|v| v != before.version()) {
        return Ok(Changed::Stale(before));
    }
    if before.setting.is_none() {
        return Ok(Changed::Unset(before));
    }
    savepoint(tx, CHANGE).await?;
    if let Some(workspace) = &scope.workspace {
        sqlx::query!(
            "DELETE FROM retention_settings \
             WHERE org_id = $1::text::uuid AND workspace_id = $2::text::uuid AND class = $3",
            scope.org,
            workspace,
            class.as_str()
        )
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query!(
            "DELETE FROM org_retention_settings WHERE org_id = $1::text::uuid AND class = $2",
            scope.org,
            class.as_str()
        )
        .execute(&mut **tx)
        .await?;
    }
    record_period(tx, &scope, class, "retention.delete", &before, None, who).await
}

async fn locked(
    tx: &mut PgConnection,
    scope: &Scope,
    class: Class,
) -> Result<Option<Period>, StoreError> {
    if !lock_holder(tx, scope).await? {
        return Ok(None);
    }
    read(tx, class).await
}

async fn record_period(
    tx: &mut TenantTx,
    scope: &Scope,
    class: Class,
    action: &str,
    before: &Period,
    after: Option<i32>,
    who: &AuditRecord<'_>,
) -> Result<Changed, StoreError> {
    let old = before.setting.as_ref().map(|s| s.days.to_string());
    let new = after.map(|d| d.to_string());
    let changes = [Change {
        field: "days",
        before: old.as_deref(),
        after: new.as_deref(),
        secret: false,
    }];
    let mut record = *who;
    record.table = scope.table;
    record.action = action;
    record.outcome = Outcome::Allowed;
    record.object = Some(Object {
        kind: "retention",
        id: Some(scope.object_id()),
        name: Some(class.as_str()),
    });
    record.changes = &changes;
    write_change_record(tx, &record).await?;
    Ok(read(tx, class)
        .await?
        .map_or(Changed::NoHolder, Changed::Done))
}

/// Refuses a workspace transaction: a hold is the organization's.
async fn organization_scope(tx: &mut PgConnection) -> Result<Scope, StoreError> {
    let scope = scope(tx).await?;
    if scope.workspace.is_some() {
        return Err(StoreError::Refused(
            "a legal hold is changed in an organization transaction".to_owned(),
        ));
    }
    Ok(scope)
}

async fn record_hold(
    tx: &mut TenantTx,
    action: &str,
    hold: &Hold,
    change: Change<'_>,
    who: &AuditRecord<'_>,
) -> Result<(), StoreError> {
    let id = hold.id.to_string();
    let changes = [change];
    let mut record = *who;
    record.table = RecordTable::Organization;
    record.action = action;
    record.outcome = Outcome::Allowed;
    record.object = Some(Object {
        kind: "legal_hold",
        id: Some(&id),
        name: None,
    });
    record.changes = &changes;
    write_change_record(tx, &record).await
}

/// Places the legal hold `id` on the transaction's organization: while one is not lifted, no record of it is
/// deleted. The reason is stored trimmed. Recorded as `legal_hold.create`; `who` as [`set_period`]'s. `None` when the
/// organization does not exist.
///
/// # Errors
/// [`StoreError::Refused`] for a blank reason, a workspace transaction or a `who` with no principal;
/// [`StoreError::Database`] when a statement fails (an `id` used before).
//
// Keep the order: `legal_holds` before any records table. A partition drop takes its locks in that order, so a
// caller that writes an audit record earlier in the same transaction can deadlock with it.
pub async fn place_hold(
    tx: &mut TenantTx,
    id: Uuid,
    reason: &str,
    who: &AuditRecord<'_>,
) -> Result<Option<Hold>, StoreError> {
    let by = set_by(who)?;
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(StoreError::Refused(
            "a legal hold states its reason".to_owned(),
        ));
    }
    let scope = organization_scope(tx).await?;
    if !lock_holder(tx, &scope).await? {
        return Ok(None);
    }
    sqlx::query(PLACEMENTS_LOCK).execute(&mut **tx).await?;
    lock_holds(tx, &scope.org).await?;
    savepoint(tx, CHANGE).await?;
    let set_at_us = sqlx::query_scalar!(
        r#"INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ($1::text::uuid, $2, $3, $4)
           RETURNING (extract(epoch FROM set_at) * 1000000)::bigint AS "at!""#,
        scope.org,
        id,
        reason,
        by,
    )
    .fetch_one(&mut **tx)
    .await?;
    let hold = Hold {
        id,
        reason: reason.to_owned(),
        set_by: by.to_owned(),
        set_at_us,
        lifted_at_us: None,
    };
    let change = Change {
        field: "reason",
        before: None,
        after: Some(reason),
        secret: false,
    };
    record_hold(tx, "legal_hold.create", &hold, change, who).await?;
    Ok(Some(hold))
}

/// Lifts the legal hold `id` of the transaction's organization. Recorded as `legal_hold.lift`; `who` as
/// [`set_period`]'s. The deletes of the next retention run follow the periods again, unless another hold stands.
///
/// # Errors
/// As [`place_hold`]'s.
//
// The same lock order as `place_hold`'s.
pub async fn lift_hold(
    tx: &mut TenantTx,
    id: Uuid,
    who: &AuditRecord<'_>,
) -> Result<Lifted, StoreError> {
    set_by(who)?;
    let scope = organization_scope(tx).await?;
    // The holder's lock first, as `place_hold`'s: a lift and a placement of the same id take turns, so the update
    // and the read below see the same hold.
    if !lock_holder(tx, &scope).await? {
        return Ok(Lifted::NotFound);
    }
    savepoint(tx, CHANGE).await?;
    let lifted = sqlx::query!(
        "UPDATE legal_holds SET lifted_at = greatest(clock_timestamp(), set_at) \
         WHERE org_id = $1::text::uuid AND id = $2 AND lifted_at IS NULL",
        scope.org,
        id
    )
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    let Some(row) = sqlx::query!(
        r#"SELECT reason, set_by, (extract(epoch FROM set_at) * 1000000)::bigint AS "set_at!",
                  (extract(epoch FROM lifted_at) * 1000000)::bigint AS lifted_at
           FROM legal_holds WHERE org_id = $1::text::uuid AND id = $2"#,
        scope.org,
        id
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        savepoint(tx, "RELEASE SAVEPOINT records_change").await?;
        return Ok(Lifted::NotFound);
    };
    let hold = Hold {
        id,
        reason: row.reason,
        set_by: row.set_by,
        set_at_us: row.set_at,
        lifted_at_us: row.lifted_at,
    };
    if !lifted {
        savepoint(tx, "RELEASE SAVEPOINT records_change").await?;
        return Ok(Lifted::Already(hold));
    }
    let change = Change {
        field: "state",
        before: Some("held"),
        after: Some("lifted"),
        secret: false,
    };
    record_hold(tx, "legal_hold.lift", &hold, change, who).await?;
    Ok(Lifted::Done(hold))
}
