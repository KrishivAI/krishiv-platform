// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Feature flags' rows: what an organization changed about a declared flag (`flags`) and the values given to a
//! workspace or to the organization (`flag_rules`). A flag nobody changed has no row, and is at version 0.
//!
//! Every function runs in the caller's [`TenantTx`], so row security bounds it to the organization. A write names
//! the version it was made against and does nothing when the row has moved on.

use std::collections::BTreeMap;

use jiff::Timestamp;
use krishiv_platform_types::flags::{Flag, FlagKind, FlagValue};
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// A flag an organization changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFlag {
    /// Its key.
    pub key: String,
    /// The organization's own description, over the declared one.
    pub description: Option<String>,
    /// The organization's default, over the declared one.
    pub default_value: Option<FlagValue>,
    /// Whether it is archived: an archived flag's rules and default are not applied.
    pub archived: bool,
    /// Raised by every change of the row.
    pub version: i64,
}

/// A value given to a workspace, or to the organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The flag.
    pub flag_key: String,
    /// The workspace; `None` for the organization's rule.
    pub workspace_id: Option<Uuid>,
    /// The value.
    pub value: FlagValue,
    /// From when it no longer applies.
    pub expires_at: Option<Timestamp>,
    /// Raised by every change of the rule.
    pub version: i64,
}

/// What a change sets on a flag; `None` leaves a field as it is.
#[derive(Debug, Clone, Default)]
pub struct FlagChange {
    /// The description.
    pub description: Option<String>,
    /// The organization's default.
    pub default_value: Option<FlagValue>,
    /// Archived or active.
    pub archived: Option<bool>,
}

fn kind_word(kind: FlagKind) -> &'static str {
    match kind {
        FlagKind::Bool { .. } => "bool",
        FlagKind::Variant { .. } => "variant",
    }
}

fn text_of(value: &FlagValue) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::Schema(format!("a flag value: {e}")))
}

fn value_of(text: &str) -> Result<FlagValue, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::Schema(format!("a flag value: {e}")))
}

fn time_of(micros: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(micros)
        .map_err(|e| StoreError::Schema(format!("a flag rule's time: {e}")))
}

/// The organization's changed flags, by key.
///
/// # Errors
/// The database refused the read.
pub async fn stored(tx: &mut TenantTx) -> Result<Vec<StoredFlag>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT key, description, default_value::text AS default_value, state, version
           FROM flags ORDER BY key"#
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(StoredFlag {
                key: r.key,
                description: r.description,
                default_value: r.default_value.as_deref().map(value_of).transpose()?,
                archived: r.state == "archived",
                version: r.version,
            })
        })
        .collect()
}

/// The organization's rules, or one flag's, by key, the organization's before the workspaces'.
///
/// # Errors
/// The database refused the read.
pub async fn rules(tx: &mut TenantTx, key: Option<&str>) -> Result<Vec<Rule>, StoreError> {
    let rows = sqlx::query!(
        r#"SELECT flag_key, workspace_id, value::text AS "value!",
                  (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_us, version
           FROM flag_rules WHERE $1::text IS NULL OR flag_key = $1
           ORDER BY flag_key, workspace_id NULLS FIRST"#,
        key,
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Rule {
                flag_key: r.flag_key,
                workspace_id: r.workspace_id,
                value: value_of(&r.value)?,
                expires_at: r.expires_us.map(time_of).transpose()?,
                version: r.version,
            })
        })
        .collect()
}

/// Makes the flag's row if it has none, at version 1.
async fn ensure(tx: &mut TenantTx, org: Uuid, flag: &Flag, by: Uuid) -> Result<bool, StoreError> {
    let made = sqlx::query!(
        "INSERT INTO flags (org_id, key, kind, owner_id) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (org_id, key) DO NOTHING",
        org,
        flag.key,
        kind_word(flag.kind),
        by,
    )
    .execute(&mut **tx)
    .await?;
    Ok(made.rows_affected() == 1)
}

/// Applies `change` to `flag`, made against `version` (0 for a flag with no row). The new version, or `None` when
/// the row is at another version: the caller's transaction must then be rolled back.
///
/// # Errors
/// The database refused the write, or the value is not one the flag holds.
pub async fn change(
    tx: &mut TenantTx,
    org: Uuid,
    flag: &Flag,
    change: &FlagChange,
    by: Uuid,
    version: i64,
) -> Result<Option<i64>, StoreError> {
    if let Some(value) = &change.default_value
        && !flag.accepts(value)
    {
        return Err(StoreError::Refused(format!(
            "not a value of flag {}",
            flag.key
        )));
    }
    let made = ensure(tx, org, flag, by).await?;
    // A row just made stands for "version 0".
    let expected = if made { version + 1 } else { version };
    let default_value = change.default_value.as_ref().map(text_of).transpose()?;
    let state = change
        .archived
        .map(|a| if a { "archived" } else { "active" });
    let new = sqlx::query_scalar!(
        r#"UPDATE flags SET description = coalesce($3, description),
                  default_value = coalesce($4::text::jsonb, default_value),
                  state = coalesce($5, state),
                  version = CASE WHEN $6 THEN version ELSE version + 1 END,
                  updated_at = now()
           WHERE org_id = $1 AND key = $2 AND version = $7
           RETURNING version"#,
        org,
        flag.key,
        change.description.as_deref(),
        default_value.as_deref(),
        state,
        made,
        expected,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(new)
}

/// Sets the rule of `workspace` (`None`: the organization), made against `version` (0 for no rule). The new
/// version, or `None` when the rule is at another version: the caller's transaction must then be rolled back.
///
/// # Errors
/// The database refused the write, or the value is not one the flag holds.
#[expect(
    clippy::too_many_arguments,
    reason = "the rule's columns, each used once"
)]
pub async fn set_rule(
    tx: &mut TenantTx,
    org: Uuid,
    flag: &Flag,
    workspace: Option<Uuid>,
    value: &FlagValue,
    expires_at: Option<Timestamp>,
    by: Uuid,
    version: i64,
) -> Result<Option<i64>, StoreError> {
    if !flag.accepts(value) {
        return Err(StoreError::Refused(format!(
            "not a value of flag {}",
            flag.key
        )));
    }
    ensure(tx, org, flag, by).await?;
    let value = text_of(value)?;
    let expires = expires_at.map(Timestamp::as_microsecond);
    let new = if version == 0 {
        sqlx::query_scalar!(
            "INSERT INTO flag_rules (org_id, flag_key, workspace_id, value, expires_at) \
             VALUES ($1, $2, $3, $4::text::jsonb, \
                     timestamptz 'epoch' + $5::bigint * interval '1 microsecond') \
             ON CONFLICT (org_id, flag_key, workspace_id) DO NOTHING RETURNING version",
            org,
            flag.key,
            workspace,
            value,
            expires,
        )
        .fetch_optional(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar!(
            "UPDATE flag_rules SET value = $4::text::jsonb, \
                    expires_at = timestamptz 'epoch' + $5::bigint * interval '1 microsecond', \
                    version = version + 1 \
             WHERE org_id = $1 AND flag_key = $2 AND workspace_id IS NOT DISTINCT FROM $3 AND version = $6 \
             RETURNING version",
            org,
            flag.key,
            workspace,
            value,
            expires,
            version,
        )
        .fetch_optional(&mut **tx)
        .await?
    };
    Ok(new)
}

/// Removes the rule of `workspace` (`None`: the organization) at `version`; whether there was one at it.
///
/// # Errors
/// The database refused the write.
pub async fn remove_rule(
    tx: &mut TenantTx,
    org: Uuid,
    key: &str,
    workspace: Option<Uuid>,
    version: i64,
) -> Result<bool, StoreError> {
    let removed = sqlx::query!(
        "DELETE FROM flag_rules WHERE org_id = $1 AND flag_key = $2 \
         AND workspace_id IS NOT DISTINCT FROM $3 AND version = $4",
        org,
        key,
        workspace,
        version,
    )
    .execute(&mut **tx)
    .await?;
    Ok(removed.rows_affected() == 1)
}

/// The value of every flag of `registry` in `workspace` at `now`.
///
/// # Errors
/// The database refused the read.
pub async fn evaluate(
    tx: &mut TenantTx,
    registry: &[Flag],
    workspace: Uuid,
    now: Timestamp,
) -> Result<BTreeMap<&'static str, FlagValue>, StoreError> {
    let flags: BTreeMap<String, StoredFlag> = stored(tx)
        .await?
        .into_iter()
        .map(|f| (f.key.clone(), f))
        .collect();
    let mut set: BTreeMap<(String, Option<Uuid>), FlagValue> = rules(tx, None)
        .await?
        .into_iter()
        .filter(|r| r.expires_at.is_none_or(|at| at > now))
        .filter(|r| r.workspace_id.is_none_or(|w| w == workspace))
        .map(|r| ((r.flag_key, r.workspace_id), r.value))
        .collect();
    Ok(registry
        .iter()
        .map(|flag| {
            let stored = flags.get(flag.key);
            let value = if stored.is_some_and(|f| f.archived) {
                flag.default_value()
            } else {
                let of = |w| (flag.key.to_owned(), w);
                let ws = set.remove(&of(Some(workspace)));
                let org = set.remove(&of(None));
                flag.evaluate(
                    ws.as_ref(),
                    org.as_ref(),
                    stored.and_then(|f| f.default_value.as_ref()),
                )
            };
            (flag.key, value)
        })
        .collect())
}
