// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `proposals` rows, read and written in the caller's workspace transaction.

use krishiv_platform_agent::prepare::{Prepared, PreparedPayload};
use krishiv_platform_agent::proposal::{
    APPLY_WITHIN_SECONDS, ProposalKind, ProposalState, REPEAT_WINDOW_SECONDS,
};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// The columns that a row of a list shows. The payload is read only by [`get`].
macro_rules! columns {
    () => {
        "id, kind, proposer_id, proposer_name, summary, target, base_version, object_type, object_id, verb, \
         state, payload_bytes, version, decided_by, error_class, \
         (extract(epoch FROM created_at) * 1000000)::bigint AS created_us, \
         (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us"
    };
}

/// One proposal, without its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalRow {
    /// Its id.
    pub id: Uuid,
    /// What it changes.
    pub kind: ProposalKind,
    /// The principal that filed it.
    pub proposer_id: Uuid,
    /// That principal's name when it filed.
    pub proposer_name: String,
    /// The proposer's one line.
    pub summary: String,
    /// The operation's id or the file's.
    pub target: String,
    /// Of a diff, the version read.
    pub base_version: Option<String>,
    /// The object it changes.
    pub object_type: String,
    /// That object's id.
    pub object_id: String,
    /// The verb the approver must hold.
    pub verb: String,
    /// Where it stands.
    pub state: ProposalState,
    /// The size of its payload.
    pub payload_bytes: u64,
    /// Its version.
    pub version: i64,
    /// Who decided, once somebody has.
    pub decided_by: Option<Uuid>,
    /// Of a failed one, the error's class.
    pub error_class: Option<String>,
    /// When it was filed, in microseconds since the epoch.
    pub created_us: i64,
    /// When it lapses unless somebody decides, in microseconds since the epoch.
    pub expires_us: i64,
}

fn parse<T: serde::de::DeserializeOwned>(text: String) -> Result<T, sqlx::Error> {
    serde_json::from_value(serde_json::Value::String(text))
        .map_err(|e| sqlx::Error::Decode(Box::new(e)))
}

fn text<T: serde::Serialize>(value: T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

fn proposal(row: &sqlx::postgres::PgRow) -> Result<ProposalRow, sqlx::Error> {
    let bytes: i64 = row.try_get("payload_bytes")?;
    Ok(ProposalRow {
        id: row.try_get("id")?,
        kind: parse(row.try_get("kind")?)?,
        proposer_id: row.try_get("proposer_id")?,
        proposer_name: row.try_get("proposer_name")?,
        summary: row.try_get("summary")?,
        target: row.try_get("target")?,
        base_version: row.try_get("base_version")?,
        object_type: row.try_get("object_type")?,
        object_id: row.try_get("object_id")?,
        verb: row.try_get("verb")?,
        state: parse(row.try_get("state")?)?,
        payload_bytes: u64::try_from(bytes).unwrap_or(0),
        version: row.try_get("version")?,
        decided_by: row.try_get("decided_by")?,
        error_class: row.try_get("error_class")?,
        created_us: row.try_get("created_us")?,
        expires_us: row.try_get("expires_us")?,
    })
}

/// Who files a proposal, and where.
#[derive(Debug, Clone)]
pub struct Proposer<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The agent's principal.
    pub principal_id: Uuid,
    /// The agent's name.
    pub name: &'a str,
}

/// What [`file()`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filed {
    /// A new proposal.
    New(ProposalRow),
    /// The same agent filed the same change in the last ten minutes: this open proposal answers it.
    Repeat(ProposalRow),
}

/// Files a prepared proposal, or answers with the open one that it repeats.
///
/// The caller holds the workspace transaction; two filings at once are told apart by the advisory lock on the
/// proposer.
///
/// # Errors
/// The store failed.
pub async fn file(
    conn: &mut PgConnection,
    who: &Proposer<'_>,
    prepared: &Prepared,
    open_ttl_seconds: i64,
) -> Result<Filed, sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "proposal:{}:{}",
            who.workspace_id, who.principal_id
        ))
        .execute(&mut *conn)
        .await?;
    let repeat = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM proposals \
         WHERE proposer_id = $1 AND kind = $2 AND target = $3 AND payload_sha256 = $4 AND state = 'open' \
           AND base_version IS NOT DISTINCT FROM $5 \
           AND created_at > now() - make_interval(secs => $6) AND expires_at > statement_timestamp() \
         ORDER BY created_at DESC LIMIT 1"
    ))
    .bind(who.principal_id)
    .bind(text(prepared.kind))
    .bind(&prepared.target)
    .bind(prepared.payload_sha256.as_slice())
    .bind(&prepared.base_version)
    .bind(
        // Seconds as a double: the interval takes no integer.
        f64::from(u32::try_from(REPEAT_WINDOW_SECONDS).unwrap_or(600)),
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = repeat {
        return Ok(Filed::Repeat(proposal(&row)?));
    }
    let (inline, object) = match &prepared.payload {
        PreparedPayload::Here(v) => (Some(v.to_string()), None),
        PreparedPayload::Storage(key) => (None, Some(key.clone())),
    };
    let row = sqlx::query(concat!(
        "INSERT INTO proposals \
           (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, summary, target, base_version, \
            object_type, object_id, verb, payload, payload_object, payload_sha256, payload_bytes, expires_at) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, 'mcp', $6, $7, $8, $9, $10, $11, $12::jsonb, $13, $14, $15, \
                 now() + make_interval(secs => $16)) RETURNING ",
        columns!()
    ))
    .bind(who.org_id)
    .bind(who.workspace_id)
    .bind(text(prepared.kind))
    .bind(who.principal_id)
    .bind(who.name)
    .bind(&prepared.summary)
    .bind(&prepared.target)
    .bind(&prepared.base_version)
    .bind(&prepared.object_type)
    .bind(&prepared.object_id)
    .bind(&prepared.verb)
    .bind(inline)
    .bind(object)
    .bind(prepared.payload_sha256.as_slice())
    .bind(i64::try_from(prepared.payload_bytes).unwrap_or(i64::MAX))
    .bind(open_ttl_seconds as f64)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Filed::New(proposal(&row)?))
}

/// Which proposals a list reads.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Only proposals in this state.
    pub state: Option<ProposalState>,
    /// Only proposals of this proposer.
    pub proposer: Option<Uuid>,
    /// Only proposals after this place: their creation time and id.
    pub after: Option<(i64, Uuid)>,
}

/// Up to `limit` proposals, newest first.
///
/// # Errors
/// The store failed.
pub async fn list(
    conn: &mut PgConnection,
    filter: &Filter,
    limit: i64,
) -> Result<Vec<ProposalRow>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM proposals \
         WHERE ($1::text IS NULL OR state = $1) AND ($2::uuid IS NULL OR proposer_id = $2) \
           AND ($3::bigint IS NULL OR (extract(epoch FROM created_at) * 1000000)::bigint < $3 \
                OR ((extract(epoch FROM created_at) * 1000000)::bigint = $3 AND id < $4)) \
         ORDER BY created_at DESC, id DESC LIMIT $5"
    ))
    .bind(filter.state.map(text))
    .bind(filter.proposer)
    .bind(filter.after.map(|a| a.0))
    .bind(filter.after.map(|a| a.1))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(proposal).collect()
}

/// The proposal of the id.
///
/// # Errors
/// The store failed.
pub async fn get(conn: &mut PgConnection, id: Uuid) -> Result<Option<ProposalRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM proposals WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(proposal).transpose()
}

/// Takes an open proposal back, for its proposer.
///
/// Answers `None` when the proposal is absent, is not the proposer's or is no longer open.
///
/// # Errors
/// The store failed.
pub async fn withdraw(
    conn: &mut PgConnection,
    id: Uuid,
    proposer: Uuid,
) -> Result<Option<ProposalRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "UPDATE proposals SET state = 'withdrawn', version = version + 1 \
         WHERE id = $1 AND proposer_id = $2 AND state = 'open' RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(proposer)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(proposal).transpose()
}

/// Approves an open proposal that has not lapsed, as `decided_by`: the one check-and-set that a decision is.
///
/// Answers `None` when the proposal is absent, not open or past its time.
///
/// # Errors
/// The store failed.
pub async fn approve(
    conn: &mut PgConnection,
    id: Uuid,
    decided_by: Uuid,
) -> Result<Option<ProposalRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "UPDATE proposals SET state = 'approved', decided_by = $2, decided_at = now(), \
                apply_by = now() + make_interval(secs => $3), version = version + 1 \
         WHERE id = $1 AND state = 'open' AND expires_at > clock_timestamp() RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(decided_by)
    // Seconds as a double: the interval takes no integer.
    .bind(f64::from(
        u32::try_from(APPLY_WITHIN_SECONDS).unwrap_or(3600),
    ))
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(proposal).transpose()
}

/// Rejects an open proposal that has not lapsed, as `decided_by`.
///
/// Answers `None` when the proposal is absent, not open or past its time.
///
/// # Errors
/// The store failed.
pub async fn reject(
    conn: &mut PgConnection,
    id: Uuid,
    decided_by: Uuid,
) -> Result<Option<ProposalRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "UPDATE proposals SET state = 'rejected', decided_by = $2, decided_at = now(), version = version + 1 \
         WHERE id = $1 AND state = 'open' AND expires_at > clock_timestamp() RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(decided_by)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(proposal).transpose()
}

/// Writes how an approved proposal's change ended: applied, or failed with its error's class. The transaction that
/// approved it applies it, so nobody sees it in between.
///
/// # Errors
/// The store failed, or the proposal is not approved.
pub async fn finish(
    conn: &mut PgConnection,
    id: Uuid,
    error_class: Option<&str>,
) -> Result<ProposalRow, sqlx::Error> {
    let row = sqlx::query(concat!(
        "UPDATE proposals SET state = CASE WHEN $2::text IS NULL THEN 'applied' ELSE 'failed' END, \
                applied_at = CASE WHEN $2::text IS NULL THEN now() END, error_class = $2, \
                version = version + 1 \
         WHERE id = $1 AND state = 'approved' RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(error_class)
    .fetch_one(&mut *conn)
    .await?;
    proposal(&row)
}

/// Expires up to `limit` open proposals of the workspace whose time has passed, and answers them.
///
/// # Errors
/// The store failed.
pub async fn expire(conn: &mut PgConnection, limit: i64) -> Result<Vec<ProposalRow>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "UPDATE proposals SET state = 'expired', version = version + 1 \
         WHERE state = 'open' AND id IN ( \
             SELECT id FROM proposals WHERE state = 'open' AND expires_at <= statement_timestamp() \
             ORDER BY expires_at, id LIMIT $1 FOR UPDATE SKIP LOCKED) RETURNING ",
        columns!()
    ))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(proposal).collect()
}

/// Where a proposal's payload is held.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredPayload {
    /// In the row.
    Here(serde_json::Value),
    /// An object in the organization's storage.
    Object {
        /// Where.
        object: String,
        /// The SHA-256 of what will be applied, in hexadecimal.
        sha256: String,
        /// Its size.
        bytes: u64,
    },
}

/// The payload of the proposal of the id.
///
/// # Errors
/// The store failed.
pub async fn payload(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<StoredPayload>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT payload, payload_object, encode(payload_sha256, 'hex') AS sha256, payload_bytes \
         FROM proposals WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let object: Option<String> = row.try_get("payload_object")?;
    Ok(Some(match object {
        Some(object) => {
            let bytes: i64 = row.try_get("payload_bytes")?;
            StoredPayload::Object {
                object,
                sha256: row.try_get("sha256")?,
                bytes: u64::try_from(bytes).unwrap_or(0),
            }
        }
        None => StoredPayload::Here(row.try_get("payload")?),
    }))
}
