// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Many identical denials (AU-T7): the chain walk that decides whether a denial inside an organization is
//! written as an audit record or only counted, the router's per-minute count messages, and the sweep that
//! turns a past minute's counters into summary records.
//!
//! A denial's keys are built here from its typed fields and hashed by the database from one canonical text, so a
//! caller cannot split one key in two. The minute is the caller's (`platformd`'s `Clock`), as a router count
//! message's is, so both counting paths read one clock and a test pins it; it must start a minute.
//! The keys are locked one at a time, widest first, in the caller's transaction (the denial's record transaction
//! of section 5.1 rule 1), so two callers never deadlock and a crash leaves the counts exact.

use std::net::IpAddr;

use jiff::Timestamp;
use uuid::Uuid;

use crate::{CrossOrgTx, StoreError, TenantTx};

/// The action of a router's network refusal (rule 4, `router.md` section 6.2).
pub const REFUSAL_ACTION: &str = "network.connection.refused";
/// The action of a failed sign-in (rule 3).
pub const SIGN_IN_ACTION: &str = "session.sign_in";
/// The action of the summary of a principal's key, which spans actions and objects.
pub const PRINCIPAL_SUMMARY_ACTION: &str = "access.deny";
/// The reason class of a refusal that was answered as a missing object (`404`): the caller may not know that the object
/// is there, so the audit search shows these records to admins only. They have a principal's key of their own, so that
/// neither the number of a caller's visible records nor their summary tells how many of these there were.
pub const HIDDEN_REASON: &str = "hidden_object";

/// One denial inside an organization, by its kind (section 5.4 "Keys and caps").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Denial<'a> {
    /// A principal denied an action on an object: (principal, action, object, reason), cap 10, in the
    /// workspace; then the principal over all objects, cap 100, in the organization. Those of [`HIDDEN_REASON`] have
    /// a principal's key apart from all others, with the same cap. Needs a workspace transaction.
    Data {
        /// The denied principal.
        principal_id: &'a str,
        /// The registry action.
        action: &'a str,
        /// The object denied.
        object_id: &'a str,
        /// Why (the error class).
        reason_class: &'a str,
    },
    /// A principal denied an action on an object of the organization itself (no workspace: an organization grant,
    /// say): the same two keys as [`Denial::Data`], the identical one counted in `org_audit_denial_counts`. Needs
    /// an organization transaction.
    OrgData {
        /// The denied principal.
        principal_id: &'a str,
        /// The registry action.
        action: &'a str,
        /// The object denied.
        object_id: &'a str,
        /// Why (the error class).
        reason_class: &'a str,
    },
    /// A denied counted call of rule 7: (workspace, principal, route), cap 10, the route named by its registry
    /// action (one action per route, section 5.2); then the same principal key as [`Denial::Data`], so data
    /// denials and counted calls share one cap of 100. Needs a workspace transaction. The key has no reason:
    /// calls of one route refused for different reasons share its cap, and its summary's reason is
    /// `many_attempts`; each written record carries its own call's reason.
    CountedCall {
        /// The denied principal.
        principal_id: &'a str,
        /// The route's registry action.
        action: &'a str,
    },
    /// One single record the router sent (rule 4): (workspace, name) over all source addresses, cap 100; then
    /// (workspace, source address, name), cap 10. Needs a workspace transaction.
    Refusal {
        /// The address refused.
        source_address: IpAddr,
        /// The name the connection asked for.
        name: &'a str,
    },
    /// A failed sign-in whose organization is known (rule 3): the organization over all addresses, cap 1,000;
    /// the source address, cap 100; (source address, name tried), cap 10. Needs an organization (or workspace)
    /// transaction. Failed sign-ins with no organization go through `install_denial_count` instead.
    SignIn {
        /// The address the sign-in came from.
        source_address: IpAddr,
        /// The name tried, hashed by the caller (the name itself is never kept).
        name_hash: [u8; 32],
    },
}

/// What a counted denial asks of its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Verdict {
    /// Write the audit record with the id given, in the same transaction.
    Write,
    /// A cap was reached: the denial is counted under that key only; write no record.
    CountOnly,
}

/// A router count message's key (section 5.4, the router's paragraph).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKey<'a> {
    /// (workspace, source address, name): refusals past the 10 single records of the address.
    Address {
        /// The address refused.
        source_address: IpAddr,
        /// The name the connections asked for.
        name: &'a str,
    },
    /// (workspace, name): refusals past the 100 single records of the name, or after the copy stopped keeping
    /// per-address entries. Its summary has no source address and reason `many_sources`.
    Name {
        /// The name the connections asked for.
        name: &'a str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Table {
    Workspace,
    Organization,
}

/// One key of a chain: where its counter row lives, its level and cap, and the fields the row and its summary
/// keep (null above the key's level).
#[derive(Debug, Clone, Copy)]
struct Key<'a> {
    table: Table,
    level: &'static str,
    cap: i64,
    principal_id: Option<&'a str>,
    action: Option<&'a str>,
    object_id: Option<&'a str>,
    reason_class: Option<&'a str>,
    source_address: Option<IpAddr>,
    name: Option<&'a str>,
    name_hash: Option<&'a [u8; 32]>,
}

impl<'a> Key<'a> {
    const fn new(table: Table, level: &'static str, cap: i64) -> Self {
        Self {
            table,
            level,
            cap,
            principal_id: None,
            action: None,
            object_id: None,
            reason_class: None,
            source_address: None,
            name: None,
            name_hash: None,
        }
    }

    /// The text the key's hash is taken of: the table, the level and every field, each length-prefixed (absent
    /// as `-`), so no two keys share a text.
    fn material(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        let mut field = |value: Option<&str>| match value {
            Some(v) => {
                let _ = write!(text, "{}:{v};", v.len());
            }
            None => text.push_str("-;"),
        };
        field(Some(match self.table {
            Table::Workspace => "workspace",
            Table::Organization => "organization",
        }));
        field(Some(self.level));
        field(self.principal_id);
        field(self.action);
        field(self.object_id);
        field(self.reason_class);
        let address = self.source_address.map(|a| a.to_string());
        field(address.as_deref());
        field(self.name);
        let hash = self.name_hash.map(|h| hex(h));
        field(hash.as_deref());
        text
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0xf)]));
    }
    out
}

impl Denial<'_> {
    /// The chain, widest first.
    fn chain(&self) -> Vec<Key<'_>> {
        match self {
            Denial::Data {
                principal_id,
                action,
                object_id,
                reason_class,
            } => vec![
                data_principal_key(principal_id, reason_class),
                Key {
                    principal_id: Some(principal_id),
                    action: Some(action),
                    object_id: Some(object_id),
                    reason_class: Some(reason_class),
                    ..Key::new(Table::Workspace, "identical", 10)
                },
            ],
            Denial::OrgData {
                principal_id,
                action,
                object_id,
                reason_class,
            } => vec![
                data_principal_key(principal_id, reason_class),
                Key {
                    principal_id: Some(principal_id),
                    action: Some(action),
                    object_id: Some(object_id),
                    reason_class: Some(reason_class),
                    ..Key::new(Table::Organization, "identical", 10)
                },
            ],
            Denial::CountedCall {
                principal_id,
                action,
            } => vec![
                principal_key(principal_id),
                Key {
                    principal_id: Some(principal_id),
                    action: Some(action),
                    ..Key::new(Table::Workspace, "identical", 10)
                },
            ],
            Denial::Refusal {
                source_address,
                name,
            } => vec![
                refusal_key(RefusalKey::Name { name }),
                refusal_key(RefusalKey::Address {
                    source_address: *source_address,
                    name,
                }),
            ],
            Denial::SignIn {
                source_address,
                name_hash,
            } => {
                let sign_in = |level, cap| Key {
                    action: Some(SIGN_IN_ACTION),
                    ..Key::new(Table::Organization, level, cap)
                };
                vec![
                    sign_in("organization", 1_000),
                    Key {
                        source_address: Some(source_address.to_canonical()),
                        ..sign_in("source_address", 100)
                    },
                    Key {
                        source_address: Some(source_address.to_canonical()),
                        name_hash: Some(name_hash),
                        ..sign_in("identical", 10)
                    },
                ]
            }
        }
    }
}

fn principal_key(principal_id: &str) -> Key<'_> {
    Key {
        principal_id: Some(principal_id),
        ..Key::new(Table::Organization, "principal", 100)
    }
}

/// The principal's key of a data denial of `reason_class`: hidden objects are counted apart ([`HIDDEN_REASON`]).
fn data_principal_key<'a>(principal_id: &'a str, reason_class: &str) -> Key<'a> {
    Key {
        reason_class: (reason_class == HIDDEN_REASON).then_some(HIDDEN_REASON),
        ..principal_key(principal_id)
    }
}

fn refusal_key(key: RefusalKey<'_>) -> Key<'_> {
    match key {
        RefusalKey::Name { name } => Key {
            action: Some(REFUSAL_ACTION),
            name: Some(name),
            ..Key::new(Table::Workspace, "workspace_name", 100)
        },
        RefusalKey::Address {
            source_address,
            name,
        } => Key {
            action: Some(REFUSAL_ACTION),
            source_address: Some(source_address.to_canonical()),
            name: Some(name),
            ..Key::new(Table::Workspace, "identical", 10)
        },
    }
}

/// Counts one denial (section 5.4) in the caller's transaction and answers whether its record is written: on
/// [`Verdict::Write`] the caller inserts the audit row `record_id` in the same transaction and commits both; on
/// [`Verdict::CountOnly`] the denial is counted under the first key whose cap was reached and nothing else.
///
/// The chain is walked one key at a time, widest first, one statement a key, so a denial costs as many round trips
/// as its chain has keys: each key's row of `minute` is made if missing, else locked; at a reached cap its
/// `count` rises by one and no narrower row is made or touched. The last key's statement also settles the denial: when
/// its own cap is not reached either it raises every key's `count` and `rows_written` by one and sets
/// `last_record_id` to `record_id`, the wider keys' rows (locked by the earlier statements) included.
///
/// # Errors
/// [`StoreError::Refused`] when `minute` is not the start of a minute;
/// [`StoreError::Database`] when a statement fails, including a [`Denial::Data`], [`Denial::CountedCall`] or
/// [`Denial::Refusal`] in a transaction of an organization's root (the workspace counters' policy refuses it;
/// [`Denial::OrgData`] and [`Denial::SignIn`] count in organization tables only and need no workspace);
/// [`StoreError::Schema`] when the last statement raises fewer rows than the chain has keys.
pub async fn count_denial(
    tx: &mut TenantTx,
    denial: &Denial<'_>,
    minute: Timestamp,
    record_id: Uuid,
) -> Result<Verdict, StoreError> {
    let minute = minute_start(minute, "a denial's")?;
    let chain = denial.chain();
    let Some((last, wider)) = chain.split_last() else {
        return Err(StoreError::Schema("a denial chain has no key".to_owned()));
    };
    let mut workspace_keys: Vec<Vec<u8>> = Vec::new();
    let mut organization_keys: Vec<Vec<u8>> = Vec::new();
    for key in wider {
        let step = upsert_key(tx, key, minute).await?;
        if step.rows_written >= key.cap {
            return Ok(Verdict::CountOnly);
        }
        match key.table {
            Table::Workspace => workspace_keys.push(step.key_hash),
            Table::Organization => organization_keys.push(step.key_hash),
        }
    }
    let raised = settle_last_key(
        tx,
        last,
        minute,
        &workspace_keys,
        &organization_keys,
        record_id,
    )
    .await?;
    let Some(raised) = raised else {
        return Ok(Verdict::CountOnly);
    };
    // Every key of the chain is locked, so each is raised; fewer would write a record without counting it.
    if usize::try_from(raised).ok() != Some(chain.len()) {
        return Err(StoreError::Schema(format!(
            "denial count raised {raised} of {} keys",
            chain.len()
        )));
    }
    Ok(Verdict::Write)
}

/// The seconds since the epoch of `minute`, which must start a minute (`what` names the count in the refusal).
fn minute_start(minute: Timestamp, what: &str) -> Result<i64, StoreError> {
    if minute.subsec_nanosecond() != 0 || minute.as_second().rem_euclid(60) != 0 {
        return Err(StoreError::Refused(format!(
            "{what} minute starts a minute, not {minute}"
        )));
    }
    Ok(minute.as_second())
}

/// One wider key's step of the walk: its row's hash and `rows_written`.
struct Step {
    key_hash: Vec<u8>,
    rows_written: i64,
}

/// One wider key's step of the walk, in one statement: the key's row of `minute` (seconds since the epoch) is made
/// if missing, or locked by the conflict's update, which adds the
/// denial to `count` when the row's `rows_written` has reached the cap. At or past the cap the denial is counted
/// and the walk stops.
async fn upsert_key(tx: &mut TenantTx, key: &Key<'_>, minute: i64) -> Result<Step, StoreError> {
    let material = key.material();
    let address = key.source_address.map(|a| a.to_string());
    let step = match key.table {
        Table::Workspace => {
            let row = sqlx::query!(
                r#"INSERT INTO audit_denial_counts AS c (org_id, workspace_id, key_hash, minute, key_level,
                       principal_id, action, object_id, reason_class, source_address, name)
                   VALUES (nullif(current_setting('krishiv.org_id', true), '')::uuid,
                           nullif(current_setting('krishiv.workspace_id', true), '')::uuid,
                           sha256(convert_to($1, 'UTF8')),
                           to_timestamp($2::bigint), $3, $4, $5, $6, $7,
                           $8::text::inet, $9)
                   ON CONFLICT (org_id, workspace_id, key_hash, minute) DO UPDATE
                   SET count = c.count + CASE WHEN c.rows_written >= $10 THEN 1 ELSE 0 END
                   RETURNING c.key_hash, c.rows_written"#,
                material,
                minute,
                key.level,
                key.principal_id,
                key.action,
                key.object_id,
                key.reason_class,
                address,
                key.name,
                key.cap,
            )
            .fetch_one(&mut **tx)
            .await?;
            Step {
                key_hash: row.key_hash,
                rows_written: row.rows_written,
            }
        }
        Table::Organization => {
            let name_hash = key.name_hash.map(|h| h.to_vec());
            let row = sqlx::query!(
                r#"INSERT INTO org_audit_denial_counts AS c (org_id, key_hash, minute, key_level, principal_id,
                       action, object_id, reason_class, source_address, name_hash)
                   VALUES (nullif(current_setting('krishiv.org_id', true), '')::uuid,
                           sha256(convert_to($1, 'UTF8')),
                           to_timestamp($2::bigint), $3, $4, $5, $6, $7,
                           $8::text::inet, $9)
                   ON CONFLICT (org_id, key_hash, minute) DO UPDATE
                   SET count = c.count + CASE WHEN c.rows_written >= $10 THEN 1 ELSE 0 END
                   RETURNING c.key_hash, c.rows_written"#,
                material,
                minute,
                key.level,
                key.principal_id,
                key.action,
                key.object_id,
                key.reason_class,
                address,
                name_hash,
                key.cap,
            )
            .fetch_one(&mut **tx)
            .await?;
            Step {
                key_hash: row.key_hash,
                rows_written: row.rows_written,
            }
        }
    };
    Ok(step)
}

/// The walk's last statement: the narrowest key's row is made (with `count` and `rows_written` 1 and
/// `last_record_id` = `record_id`) or locked; at its reached cap only its `count` rises and the answer is `None`;
/// else its `count` and `rows_written` rise with `last_record_id` set, the wider keys' rows (`workspace_keys`,
/// `organization_keys` of `minute`) get the same adds, and the answer is the
/// number of rows raised. The wider rows are updated only after the narrowest row's step is known (they read its
/// `RETURNING`), and they are already locked by this transaction, so the lock order stays widest first. A made
/// row starts written without a cap check, which holds because every cap is at least 10
/// (`chains_are_widest_first_with_their_caps`). The two arms differ only in the `last` CTE's table and columns:
/// keep their `workspace` and `organization` CTEs and final `SELECT` the same, and `upsert_key`'s arms with them.
async fn settle_last_key(
    tx: &mut TenantTx,
    key: &Key<'_>,
    minute: i64,
    workspace_keys: &[Vec<u8>],
    organization_keys: &[Vec<u8>],
    record_id: Uuid,
) -> Result<Option<i64>, StoreError> {
    let material = key.material();
    let address = key.source_address.map(|a| a.to_string());
    let raised = match key.table {
        Table::Workspace => {
            sqlx::query_scalar!(
                r#"WITH last AS (
                       INSERT INTO audit_denial_counts AS c (org_id, workspace_id, key_hash, minute, key_level,
                           principal_id, action, object_id, reason_class, source_address, name, count,
                           rows_written, last_record_id)
                       VALUES (nullif(current_setting('krishiv.org_id', true), '')::uuid,
                               nullif(current_setting('krishiv.workspace_id', true), '')::uuid,
                               sha256(convert_to($1, 'UTF8')),
                               to_timestamp($2::bigint), $3, $4, $5, $6, $7,
                               $8::text::inet, $9, 1, 1, $11)
                       ON CONFLICT (org_id, workspace_id, key_hash, minute) DO UPDATE
                       SET count = c.count + 1,
                           rows_written = c.rows_written + CASE WHEN c.rows_written >= $10 THEN 0 ELSE 1 END,
                           last_record_id = CASE WHEN c.rows_written >= $10 THEN c.last_record_id ELSE $11 END
                       RETURNING c.minute, c.last_record_id IS NOT DISTINCT FROM $11 AS written
                   ), workspace AS (
                       UPDATE audit_denial_counts c
                       SET count = c.count + 1, rows_written = c.rows_written + 1, last_record_id = $11
                       FROM last
                       WHERE last.written AND c.minute = last.minute AND c.key_hash = ANY ($12::bytea[])
                       RETURNING 1
                   ), organization AS (
                       UPDATE org_audit_denial_counts c
                       SET count = c.count + 1, rows_written = c.rows_written + 1, last_record_id = $11
                       FROM last
                       WHERE last.written AND c.minute = last.minute AND c.key_hash = ANY ($13::bytea[])
                       RETURNING 1
                   )
                   SELECT CASE WHEN last.written
                       THEN 1 + (SELECT count(*) FROM workspace) + (SELECT count(*) FROM organization)
                   END AS raised
                   FROM last"#,
                material,
                minute,
                key.level,
                key.principal_id,
                key.action,
                key.object_id,
                key.reason_class,
                address,
                key.name,
                key.cap,
                record_id,
                workspace_keys,
                organization_keys,
            )
            .fetch_one(&mut **tx)
            .await?
        }
        Table::Organization => {
            let name_hash = key.name_hash.map(|h| h.to_vec());
            sqlx::query_scalar!(
                r#"WITH last AS (
                       INSERT INTO org_audit_denial_counts AS c (org_id, key_hash, minute, key_level,
                           principal_id, action, object_id, reason_class, source_address, name_hash, count,
                           rows_written, last_record_id)
                       VALUES (nullif(current_setting('krishiv.org_id', true), '')::uuid,
                               sha256(convert_to($1, 'UTF8')),
                               to_timestamp($2::bigint), $3, $4, $5, $6, $7,
                               $8::text::inet, $9, 1, 1, $11)
                       ON CONFLICT (org_id, key_hash, minute) DO UPDATE
                       SET count = c.count + 1,
                           rows_written = c.rows_written + CASE WHEN c.rows_written >= $10 THEN 0 ELSE 1 END,
                           last_record_id = CASE WHEN c.rows_written >= $10 THEN c.last_record_id ELSE $11 END
                       RETURNING c.minute, c.last_record_id IS NOT DISTINCT FROM $11 AS written
                   ), workspace AS (
                       UPDATE audit_denial_counts c
                       SET count = c.count + 1, rows_written = c.rows_written + 1, last_record_id = $11
                       FROM last
                       WHERE last.written AND c.minute = last.minute AND c.key_hash = ANY ($12::bytea[])
                       RETURNING 1
                   ), organization AS (
                       UPDATE org_audit_denial_counts c
                       SET count = c.count + 1, rows_written = c.rows_written + 1, last_record_id = $11
                       FROM last
                       WHERE last.written AND c.minute = last.minute AND c.key_hash = ANY ($13::bytea[])
                       RETURNING 1
                   )
                   SELECT CASE WHEN last.written
                       THEN 1 + (SELECT count(*) FROM workspace) + (SELECT count(*) FROM organization)
                   END AS raised
                   FROM last"#,
                material,
                minute,
                key.level,
                key.principal_id,
                key.action,
                key.object_id,
                key.reason_class,
                address,
                name_hash,
                key.cap,
                record_id,
                workspace_keys,
                organization_keys,
            )
            .fetch_one(&mut **tx)
            .await?
        }
    };
    Ok(raised)
}

/// The router copy a count message came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountSender<'a> {
    /// The copy's id.
    pub router_id: &'a str,
    /// The copy's start, in milliseconds since the epoch: a restarted copy is another sender.
    pub incarnation: i64,
}

/// One count of a router's message: `count` refusals of `key` it did not send as single records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusalCount<'a> {
    /// What was refused.
    pub key: RefusalKey<'a>,
    /// The minute the copy names: with the sender and the key, what makes a repeated send the same count.
    pub sent_minute: Timestamp,
    /// The minute it is counted in: `sent_minute`, unless the caller's clock is not there yet (the sweep would
    /// leave the row until it is).
    pub minute: Timestamp,
    /// How many, at least 1.
    pub count: i64,
}

/// Applies a router copy's counts (section 5.4) in one statement: each adds its `count` to its key's row of its
/// minute and nothing to `rows_written`, with no record. A count this sender already had taken for the same minute
/// and key changes nothing (`router_count_receipts`, in the same transaction), so a message whose answer was lost
/// is sent again without counting twice. A count for a minute already swept makes a new row whose whole count
/// becomes a second summary. Needs a workspace transaction. Answers how many were new.
///
/// The rows are locked in the order of `counts`. Order them by minute, then name, the (workspace, name) key before
/// the name's addresses: [`count_denial`] locks a refusal's keys in that order too, so neither waits on the other
/// in a circle.
///
/// # Errors
/// [`StoreError::Refused`] when a count is not positive or a minute is not the start of a minute (nothing is
/// applied); [`StoreError::Database`] when the statement fails.
pub async fn add_refusal_counts(
    tx: &mut TenantTx,
    sender: CountSender<'_>,
    counts: &[RefusalCount<'_>],
) -> Result<i64, StoreError> {
    let mut materials = Vec::with_capacity(counts.len());
    let mut sent = Vec::with_capacity(counts.len());
    let mut minutes = Vec::with_capacity(counts.len());
    let mut levels = Vec::with_capacity(counts.len());
    let mut addresses: Vec<Option<String>> = Vec::with_capacity(counts.len());
    let mut names: Vec<Option<String>> = Vec::with_capacity(counts.len());
    let mut adds = Vec::with_capacity(counts.len());
    for c in counts {
        if c.count < 1 {
            return Err(StoreError::Refused(format!(
                "a refusal count is at least 1, not {}",
                c.count
            )));
        }
        let key = refusal_key(c.key);
        materials.push(key.material());
        sent.push(minute_start(c.sent_minute, "a refusal count's sent")?);
        minutes.push(minute_start(c.minute, "a refusal count's")?);
        levels.push(key.level.to_owned());
        addresses.push(key.source_address.map(|a| a.to_string()));
        names.push(key.name.map(str::to_owned));
        adds.push(c.count);
    }
    let taken = sqlx::query_scalar!(
        r#"WITH sent AS (
               SELECT sha256(convert_to(s.material, 'UTF8')) AS key_hash, to_timestamp(s.sent) AS sent_minute,
                      to_timestamp(s.minute) AS minute, s.key_level, s.address::inet AS address, s.name, s.n, s.ord
               FROM unnest($1::text[], $2::bigint[], $3::bigint[], $4::text[], $5::text[], $6::text[], $7::bigint[])
                    WITH ORDINALITY AS s (material, sent, minute, key_level, address, name, n, ord)
           ), summed AS (
               SELECT key_hash, sent_minute, minute, key_level, address, name, sum(n) AS n, min(ord) AS ord
               FROM sent GROUP BY key_hash, sent_minute, minute, key_level, address, name
           ), fresh AS (
               INSERT INTO router_count_receipts (org_id, workspace_id, router_id, incarnation, minute, key_hash)
               SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid,
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid,
                      $8, $9, sent_minute, key_hash
               FROM summed ORDER BY ord
               ON CONFLICT DO NOTHING
               RETURNING minute, key_hash
           ), counted AS (
               INSERT INTO audit_denial_counts AS c (org_id, workspace_id, key_hash, minute, key_level, action,
                                                     source_address, name, count)
               SELECT nullif(current_setting('krishiv.org_id', true), '')::uuid,
                      nullif(current_setting('krishiv.workspace_id', true), '')::uuid,
                      s.key_hash, s.minute, s.key_level, $10, s.address, s.name, sum(s.n)::bigint
               FROM summed s JOIN fresh f ON f.key_hash = s.key_hash AND f.minute = s.sent_minute
               GROUP BY s.key_hash, s.minute, s.key_level, s.address, s.name
               ORDER BY min(s.ord)
               ON CONFLICT (org_id, workspace_id, key_hash, minute)
               DO UPDATE SET count = c.count + EXCLUDED.count
           )
           SELECT count(*) AS "taken!" FROM fresh"#,
        &materials,
        &sent,
        &minutes,
        &levels,
        &addresses as &[Option<String>],
        &names as &[Option<String>],
        &adds,
        sender.router_id,
        sender.incarnation,
        REFUSAL_ACTION,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(taken)
}

/// Sweeps up to `batch` counter rows of one holder whose minute ended at least two minutes ago, in the
/// cross-organization role's transaction: each row is deleted and, when its cap stopped denials, its summary record
/// (`repeat_count` = `count - rows_written`, the key's fields, `at` the sweep's time, `details.minute` the minute
/// counted) goes into `audit_records` or `org_audit_records` in the same statement.
///
/// The role writes only under a holder's settings (`tenancy.md` section 5 "Who deletes rows"): with no holder set
/// it reads the oldest due row of either table, then sets that row's organization (and workspace, for
/// `audit_denial_counts`) local to the transaction, so the delete and the summaries pass the tables' one `tenancy`
/// policy and touch that holder only. One holder per transaction: the caller runs it again while it answers more
/// than zero. A second sweep at once waits on the first's deleted rows and then deletes none of them, so a summary
/// is written once. The holder lookup reads `audit_denial_counts_minute` and `org_audit_denial_counts_minute`, one
/// ordered probe per table (each side has its own `LIMIT 1`), so a step reads two rows instead of scanning and
/// sorting both tables. The cutoff is a subquery because a volatile `clock_timestamp()` cannot be an index
/// condition. Answers the rows deleted: zero when nothing is due, and also when another sweep holds the oldest
/// holder's rows, which ends this run early; the other holders are swept by the next run a minute later.
///
/// # Errors
/// [`StoreError::Database`] when a statement fails.
pub async fn sweep_denials(tx: &mut CrossOrgTx, batch: i64) -> Result<i64, StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', '', true) AS org, set_config('krishiv.workspace_id', '', true) AS ws"
    )
    .fetch_one(&mut **tx)
    .await?;
    // The test `records_denials::the_sweeps_holder_lookup_reads_the_two_minute_indexes` EXPLAINs a copy of this
    // text (`query!` needs a literal): change both together.
    let Some(holder) = sqlx::query!(
        r#"SELECT org_id AS "org_id!", workspace_id FROM (
               (SELECT org_id, workspace_id, minute FROM audit_denial_counts
                WHERE minute <= (SELECT clock_timestamp() - interval '3 minutes')
                ORDER BY minute LIMIT 1)
               UNION ALL
               (SELECT org_id, NULL::uuid, minute FROM org_audit_denial_counts
                WHERE minute <= (SELECT clock_timestamp() - interval '3 minutes')
                ORDER BY minute LIMIT 1)
           ) due ORDER BY minute LIMIT 1"#
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(0);
    };
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
        holder.org_id.to_string(),
        holder.workspace_id.map_or_else(String::new, |w| w.to_string()),
    )
    .fetch_one(&mut **tx)
    .await?;
    let swept = if holder.workspace_id.is_some() {
        sqlx::query_scalar!(
            r#"WITH due AS (
                   SELECT c.key_hash, c.minute FROM audit_denial_counts c
                   WHERE c.minute <= clock_timestamp() - interval '3 minutes'
                   ORDER BY c.minute, c.key_hash
                   LIMIT $1
               ), gone AS (
                   DELETE FROM audit_denial_counts c USING due
                   WHERE c.key_hash = due.key_hash AND c.minute = due.minute
                   RETURNING c.*
               ), summaries AS (
                   INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, client_ip, action,
                                              object_id, object_name, outcome, reason_class, details, repeat_count)
                   SELECT g.org_id, g.workspace_id, clock_timestamp(), gen_random_uuid(), 'platform', g.principal_id,
                          g.source_address, g.action, g.object_id, g.name, 'denied',
                          coalesce(g.reason_class,
                                   CASE g.key_level WHEN 'workspace_name' THEN 'many_sources' ELSE 'many_attempts' END),
                          jsonb_strip_nulls(jsonb_build_object(
                              'minute', g.minute, 'key_level', g.key_level, 'last_record_id', g.last_record_id)),
                          g.count - g.rows_written
                   FROM gone g WHERE g.count > g.rows_written
               )
               SELECT count(*) AS "swept!" FROM gone"#,
            batch,
        )
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar!(
            r#"WITH due AS (
                   SELECT c.key_hash, c.minute FROM org_audit_denial_counts c
                   WHERE c.minute <= clock_timestamp() - interval '3 minutes'
                   ORDER BY c.minute, c.key_hash
                   LIMIT $1
               ), gone AS (
                   DELETE FROM org_audit_denial_counts c USING due
                   WHERE c.key_hash = due.key_hash AND c.minute = due.minute
                   RETURNING c.*
               ), summaries AS (
                   INSERT INTO org_audit_records (org_id, at, id, source, principal_id, client_ip, action, object_id,
                                                  outcome, reason_class, details, repeat_count)
                   SELECT g.org_id, clock_timestamp(), gen_random_uuid(), 'platform', g.principal_id, g.source_address,
                          coalesce(g.action, $2), g.object_id, 'denied',
                          coalesce(g.reason_class,
                                   CASE g.key_level WHEN 'principal' THEN 'many_objects' ELSE 'many_attempts' END),
                          jsonb_strip_nulls(jsonb_build_object(
                              'minute', g.minute, 'key_level', g.key_level, 'name_hash', encode(g.name_hash, 'hex'),
                              'last_record_id', g.last_record_id)),
                          g.count - g.rows_written
                   FROM gone g WHERE g.count > g.rows_written
               )
               SELECT count(*) AS "swept!" FROM gone"#,
            batch,
            PRINCIPAL_SUMMARY_ACTION,
        )
        .fetch_one(&mut **tx)
        .await?
    };
    Ok(swept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_different_fields_never_share_a_text() {
        let a = Denial::Data {
            principal_id: "p",
            action: "table.select",
            object_id: "o;1",
            reason_class: "r",
        };
        let b = Denial::Data {
            principal_id: "p",
            action: "table.select",
            object_id: "o",
            reason_class: "1;r",
        };
        let call = Denial::CountedCall {
            principal_id: "p",
            action: "table.select",
        };
        let texts: Vec<String> = [a, b, call]
            .iter()
            .map(|d| d.chain()[1].material())
            .collect();
        assert_ne!(texts[0], texts[1]);
        assert_ne!(texts[0], texts[2]);
        // Data denials and counted calls of one principal share the principal key.
        assert_eq!(a.chain()[0].material(), call.chain()[0].material());
    }

    #[test]
    fn hidden_objects_have_a_principal_key_of_their_own() {
        let data = |object_id, reason_class| Denial::Data {
            principal_id: "p",
            action: "table.select",
            object_id,
            reason_class,
        };
        let org = Denial::OrgData {
            principal_id: "p",
            action: "org_grant.create",
            object_id: "team/t",
            reason_class: HIDDEN_REASON,
        };
        let widest = |d: &Denial<'_>| d.chain()[0].material();
        let hidden = widest(&data("a", HIDDEN_REASON));
        assert_eq!(hidden, widest(&data("b", HIDDEN_REASON)));
        assert_eq!(hidden, widest(&org));
        assert_ne!(hidden, widest(&data("a", "permission_denied")));
        assert_eq!(data("a", HIDDEN_REASON).chain()[0].cap, 100);
    }

    #[test]
    fn an_ipv4_mapped_address_is_the_ipv4_key() {
        let mapped = IpAddr::from(std::net::Ipv6Addr::new(
            0, 0, 0, 0, 0, 0xffff, 0xc000, 0x0201,
        ));
        let plain = IpAddr::from([192, 0, 2, 1]);
        let sign_in = |source_address| Denial::SignIn {
            source_address,
            name_hash: [7; 32],
        };
        let refusal = |source_address| Denial::Refusal {
            source_address,
            name: "ep",
        };
        for (a, b) in [
            (sign_in(mapped), sign_in(plain)),
            (refusal(mapped), refusal(plain)),
        ] {
            let texts = |d: &Denial<'_>| d.chain().iter().map(Key::material).collect::<Vec<_>>();
            assert_eq!(texts(&a), texts(&b));
        }
    }

    #[test]
    fn chains_are_widest_first_with_their_caps() {
        let refusal = Denial::Refusal {
            source_address: IpAddr::from([192, 0, 2, 1]),
            name: "ws-endpoint",
        };
        let caps: Vec<(&str, i64)> = refusal.chain().iter().map(|k| (k.level, k.cap)).collect();
        assert_eq!(caps, [("workspace_name", 100), ("identical", 10)]);
        let org = Denial::OrgData {
            principal_id: "p",
            action: "org_grant.create",
            object_id: "team/t",
            reason_class: "r",
        };
        let keys: Vec<(Table, &str, i64)> = org
            .chain()
            .iter()
            .map(|k| (k.table, k.level, k.cap))
            .collect();
        assert_eq!(
            keys,
            [
                (Table::Organization, "principal", 100),
                (Table::Organization, "identical", 10)
            ]
        );
        let sign_in = Denial::SignIn {
            source_address: IpAddr::from([192, 0, 2, 1]),
            name_hash: [7; 32],
        };
        let caps: Vec<(&str, i64)> = sign_in.chain().iter().map(|k| (k.level, k.cap)).collect();
        assert_eq!(
            caps,
            [
                ("organization", 1_000),
                ("source_address", 100),
                ("identical", 10)
            ]
        );
    }

    #[test]
    fn hex_is_lower_case_two_digits_a_byte() {
        assert_eq!(hex(&[0, 0xab, 0x0f]), "00ab0f");
    }
}
