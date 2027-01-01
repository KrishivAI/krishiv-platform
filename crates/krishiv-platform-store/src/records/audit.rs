// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One audit record, written in the action's own transaction (AU-T4b): the typed record and [`write_record`].
//!
//! The record is written through the caller's [`TenantTx`], so it is in the action's commit (never a second
//! transaction) and passes the tenancy policies: its organization and workspace are the transaction's settings,
//! never fields a caller fills in. Its fields are typed so that no secret's value, result row or literal has a
//! place to go (section 5.3): a field of a `changes` entry marked secret is written `<changed>` both sides.
//! The action registry is `krishiv_platform_types::AUDIT_ACTIONS`.
//! [`write_cross_org_record`] is the one way in from the cross-organization role (`platformd init --recover`): it
//! sets the organization as the transaction's holder first, so the same policies decide.

use std::net::IpAddr;

use jiff::Timestamp;
use uuid::Uuid;

use sqlx::PgConnection;

use crate::{CrossOrgTx, StoreError, TenantTx};

/// What a secret field of [`Change`] records on both sides (section 5.3).
pub const SECRET_CHANGED: &str = "<changed>";

/// The longest action name the tables take.
const ACTION_MAX: usize = krishiv_platform_types::AUDIT_ACTION_MAX;

/// Which table the record goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordTable {
    /// `audit_records`: an action inside the transaction's workspace. Needs a workspace transaction.
    Workspace,
    /// `org_audit_records`: the organization's own actions and sign-ins whose organization is known (rule 3).
    /// A workspace or an organization-root transaction.
    Organization,
}

/// Who wrote the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `platformd` (every API action).
    Platform,
    /// An engine event (rule 5).
    Engine,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Engine => "engine",
        }
    }
}

/// The action's outcome (rule 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome<'a> {
    /// It happened.
    Allowed,
    /// The access checker refused it.
    Denied {
        /// The checker's chain, as JSON text (its form is the access spec's); `None` for a denial with no chain
        /// (a router's network refusal, a failed sign-in).
        chain: Option<&'a str>,
        /// Why, as an error class, when known.
        reason_class: Option<&'a str>,
    },
    /// It was allowed but did not happen.
    Failed {
        /// Why (the error class); the tables refuse a failed record without one.
        reason_class: &'a str,
    },
}

/// The kind of a principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrincipalKind {
    /// A person.
    Person,
    /// A service principal.
    Service,
    /// An agent.
    Agent,
}

impl PrincipalKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Service => "service",
            Self::Agent => "agent",
        }
    }
}

/// The kind of an actor acting for a principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    /// A service.
    Service,
    /// An agent.
    Agent,
}

impl ActorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Agent => "agent",
        }
    }
}

/// The client the call came through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// The console.
    Console,
    /// The command line.
    Cli,
    /// The API, called directly.
    Api,
    /// The MCP server.
    Mcp,
    /// The engine.
    Engine,
}

impl Client {
    fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Cli => "cli",
            Self::Api => "api",
            Self::Mcp => "mcp",
            Self::Engine => "engine",
        }
    }
}

/// The principal, or the actor acting for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Party<'a, K> {
    /// Its id.
    pub id: &'a str,
    /// Its name, when known.
    pub name: Option<&'a str>,
    /// Its kind.
    pub kind: K,
}

/// The object acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Object<'a> {
    /// Its kind (`job`, `table`, ...).
    pub kind: &'a str,
    /// Its id, when it has one (a create that failed may not).
    pub id: Option<&'a str>,
    /// Its name, when known.
    pub name: Option<&'a str>,
}

/// One field of the registry entry's `changes` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change<'a> {
    /// The field's name.
    pub field: &'a str,
    /// Its value before, `None` when it had none (a create).
    pub before: Option<&'a str>,
    /// Its value after, `None` when it has none (a delete).
    pub after: Option<&'a str>,
    /// A secret field: both sides are written [`SECRET_CHANGED`], whatever `before` and `after` hold.
    pub secret: bool,
}

/// One audit record (section 5.3's fields). Build it with [`AuditRecord::new`] and set the fields the action has.
///
/// The text fields have no length limit here: what a caller takes from a request is bounded before it gets here,
/// by the API frame's body limit (1 MiB unless the route says otherwise) and the HTTP server's header limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditRecord<'a> {
    /// The record's id (rendered `aud_...` by the API); chosen by the caller, so a denial passes the same id to
    /// [`super::denials::count_denial`] first.
    pub id: Uuid,
    /// The table it goes to.
    pub table: RecordTable,
    /// Who wrote it.
    pub source: Source,
    /// The registry action, `<resource>.<verb>` (section 5.2).
    pub action: &'a str,
    /// The outcome.
    pub outcome: Outcome<'a>,
    /// The principal; `None` for a failed sign-in (the name tried is never stored).
    pub principal: Option<Party<'a, PrincipalKind>>,
    /// The actor acting for the principal.
    pub actor: Option<Party<'a, ActorKind>>,
    /// The token's id (never its value).
    pub token_id: Option<&'a str>,
    /// The principal the actor acts on behalf of.
    pub on_behalf_of: Option<&'a str>,
    /// The client's address.
    pub client_ip: Option<IpAddr>,
    /// The client's user agent.
    pub user_agent: Option<&'a str>,
    /// The client.
    pub client: Option<Client>,
    /// The object acted on.
    pub object: Option<Object<'a>>,
    /// The privilege checked.
    pub privilege: Option<&'a str>,
    /// The registry entry's fields that changed, in order.
    pub changes: &'a [Change<'a>],
    /// Other facts, as (key, value) pairs, each key once; never a secret, a result or a literal.
    pub details: &'a [(&'a str, &'a str)],
    /// The request's support id; ties the records of one multi-object operation (rule 1 (c)).
    pub support_id: Option<&'a str>,
    /// The request's trace id.
    pub trace_id: Option<&'a str>,
    /// The compute, when the action ran on one.
    pub compute_id: Option<&'a str>,
    /// The engine session.
    pub session_id: Option<&'a str>,
    /// The query.
    pub query_id: Option<&'a str>,
}

impl<'a> AuditRecord<'a> {
    /// A platform record of `action` with `outcome` and no other field set.
    #[must_use]
    pub fn new(id: Uuid, table: RecordTable, action: &'a str, outcome: Outcome<'a>) -> Self {
        Self {
            id,
            table,
            source: Source::Platform,
            action,
            outcome,
            principal: None,
            actor: None,
            token_id: None,
            on_behalf_of: None,
            client_ip: None,
            user_agent: None,
            client: None,
            object: None,
            privilege: None,
            changes: &[],
            details: &[],
            support_id: None,
            trace_id: None,
            compute_id: None,
            session_id: None,
            query_id: None,
        }
    }
}

/// The record written: its id and its time (the database clock's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    /// The record's id.
    pub id: Uuid,
    /// When it was written.
    pub at: Timestamp,
}

/// Whether `action` is `<resource>.<verb>[.<more>]`, lower-case `snake_case` parts (section 5.2), as the tables'
/// check reads it.
fn is_action(action: &str) -> bool {
    let part = |p: &str| {
        let mut chars = p.chars();
        chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    action.len() <= ACTION_MAX && action.split('.').count() >= 2 && action.split('.').all(part)
}

/// The column values of a record, as the statements bind them.
struct Columns<'a> {
    outcome: &'static str,
    chain: Option<&'a str>,
    reason_class: Option<&'a str>,
    principal_kind: Option<&'static str>,
    actor_kind: Option<&'static str>,
    client_ip: Option<String>,
    change_fields: Vec<String>,
    change_has_before: Vec<bool>,
    change_before: Vec<String>,
    change_has_after: Vec<bool>,
    change_after: Vec<String>,
    detail_keys: Vec<String>,
    detail_values: Vec<String>,
}

impl<'a> Columns<'a> {
    fn of(record: &AuditRecord<'a>) -> Self {
        let (outcome, chain, reason_class) = match record.outcome {
            Outcome::Allowed => ("allowed", None, None),
            Outcome::Denied {
                chain,
                reason_class,
            } => ("denied", chain, reason_class),
            Outcome::Failed { reason_class } => ("failed", None, Some(reason_class)),
        };
        let side = |c: &Change<'_>, value: Option<&str>| -> (bool, String) {
            if c.secret {
                (true, SECRET_CHANGED.to_owned())
            } else {
                (value.is_some(), value.unwrap_or_default().to_owned())
            }
        };
        let mut columns = Self {
            outcome,
            chain,
            reason_class,
            principal_kind: record.principal.map(|p| p.kind.as_str()),
            actor_kind: record.actor.map(|a| a.kind.as_str()),
            client_ip: record.client_ip.map(|a| a.to_canonical().to_string()),
            change_fields: Vec::with_capacity(record.changes.len()),
            change_has_before: Vec::with_capacity(record.changes.len()),
            change_before: Vec::with_capacity(record.changes.len()),
            change_has_after: Vec::with_capacity(record.changes.len()),
            change_after: Vec::with_capacity(record.changes.len()),
            detail_keys: record
                .details
                .iter()
                .map(|(k, _)| (*k).to_owned())
                .collect(),
            detail_values: record
                .details
                .iter()
                .map(|(_, v)| (*v).to_owned())
                .collect(),
        };
        for change in record.changes {
            let (has_before, before) = side(change, change.before);
            let (has_after, after) = side(change, change.after);
            columns.change_fields.push(change.field.to_owned());
            columns.change_has_before.push(has_before);
            columns.change_before.push(before);
            columns.change_has_after.push(has_after);
            columns.change_after.push(after);
        }
        columns
    }
}

/// Writes `record` in the caller's transaction (rule 1: the action's own, committed with the action or, for a
/// failed one, after its rollback to the savepoint). The organization and the workspace are the transaction's.
/// The record commits or rolls back with the caller's transaction; nothing is written on its own.
///
/// # Errors
/// [`StoreError::Refused`] when the action is not `<resource>.<verb>`, a failed outcome has an empty reason,
/// a detail's key is given twice, or a [`RecordTable::Workspace`] record is written in an organization-root
/// transaction; nothing was written and the transaction is still usable.
/// [`StoreError::Database`] when the database refuses the row (a chain that is not JSON, a duplicate id) or
/// cannot be reached: the caller's transaction is then aborted, so it can only roll back, and an action that
/// needed this record answers `unavailable` (rule 1); [`StoreError::Schema`] for a record time out of range.
pub async fn write_record(
    tx: &mut TenantTx,
    record: &AuditRecord<'_>,
) -> Result<Recorded, StoreError> {
    write(tx, record).await
}

/// Writes an [`RecordTable::Organization`] record of `org_id` in the cross-organization role's transaction, for
/// an action that runs in no tenant transaction: `platformd init --recover`, which is recorded in the audit log.
/// The role writes only under a holder's settings (XO1-2), so this sets `krishiv.org_id` to `org_id` and the
/// workspace to none for the rest of the transaction: from here it reads and writes that organization's rows
/// only. The record commits or rolls back with the caller's transaction.
///
/// # Errors
/// As [`write_record`]; [`StoreError::Refused`] also for a [`RecordTable::Workspace`] record, before any
/// statement runs.
pub async fn write_cross_org_record(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    record: &AuditRecord<'_>,
) -> Result<Recorded, StoreError> {
    if record.table == RecordTable::Workspace {
        return Err(StoreError::Refused(
            "the cross-organization role writes organization audit records only".to_owned(),
        ));
    }
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
        org_id.to_string(),
        String::new(),
    )
    .fetch_one(&mut **tx)
    .await?;
    write(tx, record).await
}

/// Writes a record of either table in the cross-organization role's transaction, for a loop that has already set the
/// holder whose rows it writes (`krishiv.org_id` and, for a [`RecordTable::Workspace`] record,
/// `krishiv.workspace_id`). It sets neither itself, so a record never moves a transaction to another holder.
///
/// # Errors
/// As [`write_record`]; [`StoreError::Refused`] also when no holder is set, or no workspace for a workspace's record.
pub async fn write_held_record(
    tx: &mut CrossOrgTx,
    record: &AuditRecord<'_>,
) -> Result<Recorded, StoreError> {
    write(tx, record).await
}

/// A failed sign-in with no organization: counted through `install_denial_count` (section 5.4: the install over
/// all addresses, cap 1,000 a minute; the source address, cap 100; the address and the name tried, cap 10) and,
/// when no cap is reached, written to `install_audit_records` in the same transaction, which this commits.
/// Answers whether the row was written. A sign-in with no source address (a listener that gives none) is not
/// counted and is written. `record.table` is ignored: the row has no organization.
///
/// # Errors
/// As [`write_record`]'s checks, before any statement runs; [`StoreError::Database`] when a statement or the
/// commit fails (nothing is kept: the count and the row are one transaction).
pub(crate) async fn write_install_sign_in(
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    record: &AuditRecord<'_>,
    source_address: Option<IpAddr>,
    name_hash: &[u8; 32],
) -> Result<bool, StoreError> {
    check(record)?;
    if let Some(address) = source_address {
        let address = address.to_canonical().to_string();
        let hash: String = name_hash.iter().map(|b| format!("{b:02x}")).collect();
        let keys = format!(
            r#"[{{"level":"install"}},{{"level":"source_address","source_address":"{address}"}},{{"level":"identical","source_address":"{address}","name_hash":"{hash}"}}]"#
        );
        let write: bool = sqlx::query_scalar("SELECT install_denial_count($1::jsonb, $2)")
            .bind(keys)
            .bind(record.id)
            .fetch_one(&mut *tx)
            .await?;
        if !write {
            tx.commit().await?;
            return Ok(false);
        }
    }
    insert_install(&mut tx, record).await?;
    tx.commit().await?;
    Ok(true)
}

/// An install event with no organization (`install_authority.create` at a start, `computes.md` section 6.8):
/// written to `install_audit_records` in its own transaction, which this commits. Not counted: no caller can
/// cause one. `record.table` is ignored.
///
/// # Errors
/// As [`write_record`]'s checks, before any statement runs; [`StoreError::Database`] when the insert or the commit
/// fails.
pub(crate) async fn write_install(
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    record: &AuditRecord<'_>,
) -> Result<(), StoreError> {
    check(record)?;
    insert_install(&mut tx, record).await?;
    tx.commit().await?;
    Ok(())
}

/// The insert of a row of `install_audit_records` (the caller checked the record).
async fn insert_install(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    record: &AuditRecord<'_>,
) -> Result<(), StoreError> {
    let c = Columns::of(record);
    let principal = record.principal;
    let actor = record.actor;
    let object = record.object;
    sqlx::query(
        r#"INSERT INTO install_audit_records (at, id, source, principal_id, principal_name, principal_kind,
               actor_id, actor_name, actor_kind, token_id, on_behalf_of, client_ip, user_agent, client, action,
               object_kind, object_id, object_name, privilege, outcome, reason_class, chain, changes, details,
               support_id, trace_id, compute_id, session_id, query_id)
           VALUES (clock_timestamp(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::text::inet, $12, $13, $14, $15,
               $16, $17, $18, $19, $20, $21::text::jsonb,
               (SELECT jsonb_agg(jsonb_build_object('field', f, 'before', CASE WHEN hb THEN b END,
                                                    'after', CASE WHEN ha THEN a END) ORDER BY n)
                FROM unnest($22::text[], $23::bool[], $24::text[], $25::bool[], $26::text[])
                     WITH ORDINALITY AS ch(f, hb, b, ha, a, n)),
               CASE WHEN cardinality($27::text[]) > 0 THEN jsonb_object($27::text[], $28::text[]) END,
               $29, $30, $31, $32, $33)"#,
    )
    .bind(record.id)
    .bind(record.source.as_str())
    .bind(principal.map(|p| p.id))
    .bind(principal.and_then(|p| p.name))
    .bind(c.principal_kind)
    .bind(actor.map(|a| a.id))
    .bind(actor.and_then(|a| a.name))
    .bind(c.actor_kind)
    .bind(record.token_id)
    .bind(record.on_behalf_of)
    .bind(c.client_ip)
    .bind(record.user_agent)
    .bind(record.client.map(Client::as_str))
    .bind(record.action)
    .bind(object.map(|o| o.kind))
    .bind(object.and_then(|o| o.id))
    .bind(object.and_then(|o| o.name))
    .bind(record.privilege)
    .bind(c.outcome)
    .bind(c.reason_class)
    .bind(c.chain)
    .bind(&c.change_fields)
    .bind(&c.change_has_before)
    .bind(&c.change_before)
    .bind(&c.change_has_after)
    .bind(&c.change_after)
    .bind(&c.detail_keys)
    .bind(&c.detail_values)
    .bind(record.support_id)
    .bind(record.trace_id)
    .bind(record.compute_id)
    .bind(record.session_id)
    .bind(record.query_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// [`write_record`]'s checks and insert, on a connection whose settings name the organization (and workspace).
pub(crate) async fn write(
    conn: &mut PgConnection,
    record: &AuditRecord<'_>,
) -> Result<Recorded, StoreError> {
    check(record)?;
    let c = Columns::of(record);
    let principal = record.principal;
    let actor = record.actor;
    let object = record.object;
    let at_us = match record.table {
        RecordTable::Workspace => sqlx::query_scalar!(
            r#"INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, principal_name,
                   principal_kind, actor_id, actor_name, actor_kind, token_id, on_behalf_of, client_ip, user_agent,
                   client, action, object_kind, object_id, object_name, privilege, outcome, reason_class, chain,
                   changes, details, support_id, trace_id, compute_id, session_id, query_id)
               SELECT s.org_id, s.workspace_id, clock_timestamp(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                   $11::text::inet, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21::text::jsonb,
                   (SELECT jsonb_agg(jsonb_build_object('field', f, 'before', CASE WHEN hb THEN b END,
                                                        'after', CASE WHEN ha THEN a END) ORDER BY n)
                    FROM unnest($22::text[], $23::bool[], $24::text[], $25::bool[], $26::text[])
                         WITH ORDINALITY AS ch(f, hb, b, ha, a, n)),
                   CASE WHEN cardinality($27::text[]) > 0 THEN jsonb_object($27::text[], $28::text[]) END,
                   $29, $30, $31, $32, $33
               FROM (SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid AS org_id,
                            nullif(current_setting('krishiv.workspace_id', true), '')::uuid AS workspace_id) s
               WHERE s.workspace_id IS NOT NULL
               RETURNING (extract(epoch FROM at) * 1000000)::bigint AS "at!""#,
            record.id,
            record.source.as_str(),
            principal.map(|p| p.id),
            principal.and_then(|p| p.name),
            c.principal_kind,
            actor.map(|a| a.id),
            actor.and_then(|a| a.name),
            c.actor_kind,
            record.token_id,
            record.on_behalf_of,
            c.client_ip,
            record.user_agent,
            record.client.map(Client::as_str),
            record.action,
            object.map(|o| o.kind),
            object.and_then(|o| o.id),
            object.and_then(|o| o.name),
            record.privilege,
            c.outcome,
            c.reason_class,
            c.chain,
            &c.change_fields,
            &c.change_has_before,
            &c.change_before,
            &c.change_has_after,
            &c.change_after,
            &c.detail_keys,
            &c.detail_values,
            record.support_id,
            record.trace_id,
            record.compute_id,
            record.session_id,
            record.query_id,
        )
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            StoreError::Refused(
                "a workspace audit record needs a workspace transaction, not an organization-root one"
                    .to_owned(),
            )
        })?,
        RecordTable::Organization => sqlx::query_scalar!(
            r#"INSERT INTO org_audit_records (org_id, at, id, source, principal_id, principal_name,
                   principal_kind, actor_id, actor_name, actor_kind, token_id, on_behalf_of, client_ip, user_agent,
                   client, action, object_kind, object_id, object_name, privilege, outcome, reason_class, chain,
                   changes, details, support_id, trace_id, compute_id, session_id, query_id)
               VALUES (nullif(current_setting('krishiv.org_id', true), '')::uuid, clock_timestamp(), $1, $2, $3,
                   $4, $5, $6, $7, $8, $9, $10, $11::text::inet, $12, $13, $14, $15, $16, $17, $18, $19, $20,
                   $21::text::jsonb,
                   (SELECT jsonb_agg(jsonb_build_object('field', f, 'before', CASE WHEN hb THEN b END,
                                                        'after', CASE WHEN ha THEN a END) ORDER BY n)
                    FROM unnest($22::text[], $23::bool[], $24::text[], $25::bool[], $26::text[])
                         WITH ORDINALITY AS ch(f, hb, b, ha, a, n)),
                   CASE WHEN cardinality($27::text[]) > 0 THEN jsonb_object($27::text[], $28::text[]) END,
                   $29, $30, $31, $32, $33)
               RETURNING (extract(epoch FROM at) * 1000000)::bigint AS "at!""#,
            record.id,
            record.source.as_str(),
            principal.map(|p| p.id),
            principal.and_then(|p| p.name),
            c.principal_kind,
            actor.map(|a| a.id),
            actor.and_then(|a| a.name),
            c.actor_kind,
            record.token_id,
            record.on_behalf_of,
            c.client_ip,
            record.user_agent,
            record.client.map(Client::as_str),
            record.action,
            object.map(|o| o.kind),
            object.and_then(|o| o.id),
            object.and_then(|o| o.name),
            record.privilege,
            c.outcome,
            c.reason_class,
            c.chain,
            &c.change_fields,
            &c.change_has_before,
            &c.change_before,
            &c.change_has_after,
            &c.change_after,
            &c.detail_keys,
            &c.detail_values,
            record.support_id,
            record.trace_id,
            record.compute_id,
            record.session_id,
            record.query_id,
        )
        .fetch_one(&mut *conn)
        .await?,
    };
    let at = Timestamp::from_microsecond(at_us)
        .map_err(|e| StoreError::Schema(format!("a record time out of range: {e}")))?;
    Ok(Recorded { id: record.id, at })
}

/// [`write_record`]'s checks of a record before any statement.
fn check(record: &AuditRecord<'_>) -> Result<(), StoreError> {
    if !is_action(record.action) {
        return Err(StoreError::Refused(format!(
            "audit action `{}` is not <resource>.<verb> in lower-case snake_case",
            record.action
        )));
    }
    if let Outcome::Failed { reason_class } = record.outcome
        && reason_class.is_empty()
    {
        return Err(StoreError::Refused(
            "a failed audit record names its reason class".to_owned(),
        ));
    }
    for (at, (key, _)) in record.details.iter().enumerate() {
        if record.details.iter().take(at).any(|(k, _)| k == key) {
            return Err(StoreError::Refused(format!(
                "audit detail `{key}` is given twice"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_follow_the_registry_rule() {
        for ok in [
            "job.create",
            "grant.revoke",
            "mcp_statement.run",
            "a.b.c",
            "x1.y_2",
        ] {
            assert!(is_action(ok), "{ok}");
        }
        for bad in [
            "job",
            "Job.create",
            "job.",
            ".create",
            "job..create",
            "job.create-x",
            "1job.create",
            "",
        ] {
            assert!(!is_action(bad), "{bad}");
        }
        let long = format!("a.{}", "b".repeat(ACTION_MAX - 2));
        assert!(is_action(&long));
        assert!(!is_action(&format!("{long}b")));
    }

    #[test]
    fn a_secret_change_hides_both_sides() {
        let changes = [
            Change {
                field: "password",
                before: Some("old"),
                after: Some("new"),
                secret: true,
            },
            Change {
                field: "name",
                before: None,
                after: Some("n"),
                secret: false,
            },
        ];
        let mut record = AuditRecord::new(
            Uuid::nil(),
            RecordTable::Workspace,
            "job.update",
            Outcome::Allowed,
        );
        record.changes = &changes;
        let c = Columns::of(&record);
        assert_eq!(c.change_before, [SECRET_CHANGED, ""]);
        assert_eq!(c.change_after, [SECRET_CHANGED, "n"]);
        assert_eq!(c.change_has_before, [true, false]);
        assert_eq!(c.change_has_after, [true, true]);
    }
}
