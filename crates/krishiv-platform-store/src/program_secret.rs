// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bootstrap secrets of the platform's programs: what the store keeps of
//! each (a SHA-256, never the secret), per program and role.
//!
//! The value lives in `install_settings` under
//! `program_bootstrap.<program>.<role>`. A rotation keeps every replaced hash
//! until 24 hours after the rotation that replaced it.

use serde_json::{Value, json};
use uuid::Uuid;

use crate::records::audit::{AuditRecord, Object, Outcome, RecordTable, write_cross_org_record};
use crate::{CrossOrgTx, StoreError};

/// How long a replaced hash still works after `--rotate`.
pub const PREVIOUS_SECS: i64 = 24 * 60 * 60;

const PREFIX: &str = "program_bootstrap.";

/// How [`set`] treats a pair that already has a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replace {
    /// Refuse.
    Never,
    /// Keep the current hash as a previous one for [`PREVIOUS_SECS`].
    Rotate,
    /// Drop the current hash and every previous one.
    RotateNow,
}

/// One program and role that has a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The program's name.
    pub program: String,
    /// The role.
    pub role: String,
    /// The database times, in seconds since 1970, until which replaced
    /// secrets are still accepted, oldest first.
    pub previous_until: Vec<i64>,
}

#[derive(Default)]
struct State {
    current: Option<String>,
    previous: Vec<(String, i64)>,
}

impl State {
    fn decode(value: &str, now: i64) -> Result<Self, StoreError> {
        let bad = || StoreError::Schema("a program_bootstrap setting does not parse".to_owned());
        let value: Value = serde_json::from_str(value).map_err(|_| bad())?;
        let current = value
            .get("current")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut previous = Vec::new();
        for item in value
            .get("previous")
            .and_then(Value::as_array)
            .ok_or_else(bad)?
        {
            let hash = item.get("hash").and_then(Value::as_str).ok_or_else(bad)?;
            let until = item.get("until").and_then(Value::as_i64).ok_or_else(bad)?;
            if until > now {
                previous.push((hash.to_owned(), until));
            }
        }
        Ok(Self { current, previous })
    }

    fn encode(&self) -> String {
        let previous: Vec<Value> = self
            .previous
            .iter()
            .map(|(hash, until)| json!({"hash": hash, "until": until}))
            .collect();
        json!({"current": self.current, "previous": previous}).to_string()
    }
}

async fn database_seconds(tx: &mut CrossOrgTx) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// The pair's state, with its row locked until the transaction ends.
async fn lock(tx: &mut CrossOrgTx, key: &str) -> Result<State, StoreError> {
    sqlx::query(
        "INSERT INTO install_settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING",
    )
    .bind(key)
    .bind(State::default().encode())
    .execute(&mut **tx)
    .await?;
    let value: String =
        sqlx::query_scalar("SELECT value FROM install_settings WHERE key = $1 FOR UPDATE")
            .bind(key)
            .fetch_one(&mut **tx)
            .await?;
    let now = database_seconds(tx).await?;
    State::decode(&value, now)
}

async fn save(tx: &mut CrossOrgTx, key: &str, state: &State) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE install_settings SET value = $2, version = version + 1, \
         set_at = clock_timestamp() WHERE key = $1",
    )
    .bind(key)
    .bind(state.encode())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The organization's audit record of a change. Before `setup` the
/// organization has no row and so no audit log: nothing is recorded then.
async fn record(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    action: &str,
    pair: &str,
    details: &[(&str, &str)],
) -> Result<(), StoreError> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1)")
            .bind(org_id)
            .fetch_one(&mut **tx)
            .await?;
    if !exists {
        return Ok(());
    }
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "program_secret",
        id: None,
        name: Some(pair),
    });
    record.details = details;
    write_cross_org_record(tx, org_id, &record).await?;
    Ok(())
}

/// Store `hash` (hex SHA-256) as the pair's current one, and record it once
/// the organization exists.
///
/// `program` and `role` are the caller's to validate.
///
/// # Errors
/// [`StoreError::Refused`] when the pair has a secret and `replace` is
/// [`Replace::Never`]; a database error otherwise.
pub async fn set(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    program: &str,
    role: &str,
    hash: &str,
    replace: Replace,
) -> Result<(), StoreError> {
    let key = format!("{PREFIX}{program}.{role}");
    let mut state = lock(tx, &key).await?;
    let pair = format!("{program}:{role}");
    let how = match (&state.current, replace) {
        (Some(_), Replace::Never) => {
            return Err(StoreError::Refused(format!(
                "{pair} already has a secret; pass --rotate (the old one works for 24h more) \
                 or --rotate --now (it stops working at once)"
            )));
        }
        (Some(current), Replace::Rotate) => {
            let until = database_seconds(tx).await? + PREVIOUS_SECS;
            state.previous.push((current.clone(), until));
            "rotate"
        }
        (_, Replace::RotateNow) => {
            state.previous.clear();
            "rotate_now"
        }
        (None, _) => "new",
    };
    state.current = Some(hash.to_owned());
    save(tx, &key, &state).await?;
    record(tx, org_id, "program_secret.set", &pair, &[("how", how)]).await
}

/// The organization of this install; `None` before the first `init`.
///
/// # Errors
/// A database error, or a stored id that is not a UUID.
pub async fn installed_org(tx: &mut CrossOrgTx) -> Result<Option<Uuid>, StoreError> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT value FROM install_settings WHERE key = 'org_id'")
            .fetch_optional(&mut **tx)
            .await?;
    row.map(|(id,)| {
        Uuid::parse_str(&id).map_err(|_| {
            StoreError::Schema(format!("install_settings org_id `{id}` is not a UUID"))
        })
    })
    .transpose()
}

/// Drop the pair's current and previous hashes, and record it once the
/// organization exists. Answers whether there was one.
///
/// # Errors
/// A database error.
pub async fn remove(
    tx: &mut CrossOrgTx,
    org_id: Uuid,
    program: &str,
    role: &str,
) -> Result<bool, StoreError> {
    let key = format!("{PREFIX}{program}.{role}");
    let state = lock(tx, &key).await?;
    if state.current.is_none() && state.previous.is_empty() {
        return Ok(false);
    }
    save(tx, &key, &State::default()).await?;
    let pair = format!("{program}:{role}");
    record(tx, org_id, "program_secret.remove", &pair, &[]).await?;
    Ok(true)
}

/// Every pair that has a secret, ordered by program and role.
///
/// # Errors
/// A database error.
pub async fn list(tx: &mut CrossOrgTx) -> Result<Vec<Entry>, StoreError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, value FROM install_settings \
         WHERE starts_with(key, $1) ORDER BY key COLLATE \"C\"",
    )
    .bind(PREFIX)
    .fetch_all(&mut **tx)
    .await?;
    let now = database_seconds(tx).await?;
    let mut entries = Vec::new();
    for (key, value) in rows {
        let state = State::decode(&value, now)?;
        let Some((program, role)) = key.strip_prefix(PREFIX).and_then(|p| p.split_once('.')) else {
            continue;
        };
        if state.current.is_some() {
            entries.push(Entry {
                program: program.to_owned(),
                role: role.to_owned(),
                previous_until: state.previous.iter().map(|(_, until)| *until).collect(),
            });
        }
    }
    Ok(entries)
}
