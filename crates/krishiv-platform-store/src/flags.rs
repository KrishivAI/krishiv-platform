// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Feature flags' rows: what an organization changed about a declared flag (`flags`) and the values given to a
//! workspace or to the organization (`flag_rules`). A flag nobody changed has no row, and is at version 0.
//!
//! Every function runs in the caller's [`TenantTx`], so row security bounds it to the organization. A write names
//! the version it was made against and does nothing when the row has moved on. A rule is named by its id too: one
//! made after a removal starts at version 1 again, and is not the rule somebody read before.

use std::collections::BTreeMap;

use jiff::Timestamp;
use krishiv_platform_types::flags::{Flag, FlagValue};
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
    /// Its id and version.
    pub revision: RuleRevision,
}

/// A rule as somebody read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleRevision {
    /// The rule's id, new for a rule made after a removal.
    pub id: Uuid,
    /// Raised by every change of the rule.
    pub version: i64,
}

/// What a change sets on a flag; `None` leaves a field as it is.
#[derive(Debug, Clone, Default)]
pub struct FlagChange {
    /// The organization's description; `Some(None)` takes it back.
    pub description: Option<Option<String>>,
    /// The organization's default; `Some(None)` takes it back, and the declared default applies.
    pub default_value: Option<Option<FlagValue>>,
    /// Archived or active.
    pub archived: Option<bool>,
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
        r#"SELECT id, flag_key, workspace_id, value::text AS "value!",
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
                revision: RuleRevision {
                    id: r.id,
                    version: r.version,
                },
            })
        })
        .collect()
}

/// Makes the flag's row if it has none, at version 1.
async fn ensure(tx: &mut TenantTx, org: Uuid, flag: &Flag, by: Uuid) -> Result<bool, StoreError> {
    let made = sqlx::query!(
        "INSERT INTO flags (org_id, key, owner_id) VALUES ($1, $2, $3) \
         ON CONFLICT (org_id, key) DO NOTHING",
        org,
        flag.key,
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
    if let Some(Some(value)) = &change.default_value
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
    let default_value = change
        .default_value
        .as_ref()
        .and_then(Option::as_ref)
        .map(text_of)
        .transpose()?;
    let state = change
        .archived
        .map(|a| if a { "archived" } else { "active" });
    let new = sqlx::query_scalar!(
        r#"UPDATE flags SET description = CASE WHEN $3 THEN $4 ELSE description END,
                  default_value = CASE WHEN $5 THEN $6::text::jsonb ELSE default_value END,
                  state = coalesce($7, state),
                  version = CASE WHEN $8 THEN version ELSE version + 1 END,
                  updated_at = now()
           WHERE org_id = $1 AND key = $2 AND version = $9
           RETURNING version"#,
        org,
        flag.key,
        change.description.is_some(),
        change.description.as_ref().and_then(|d| d.as_deref()),
        change.default_value.is_some(),
        default_value.as_deref(),
        state,
        made,
        expected,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(new)
}

/// Sets the rule of `workspace` (`None`: the organization), made against the rule `seen` (`None` for no rule). The
/// rule's new revision, or `None` when the rule is not that one any more: the caller's transaction must then be
/// rolled back.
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
    seen: Option<RuleRevision>,
) -> Result<Option<RuleRevision>, StoreError> {
    if !flag.accepts(value) {
        return Err(StoreError::Refused(format!(
            "not a value of flag {}",
            flag.key
        )));
    }
    ensure(tx, org, flag, by).await?;
    let value = text_of(value)?;
    let expires = expires_at.map(Timestamp::as_microsecond);
    let new = if let Some(seen) = seen {
        sqlx::query!(
            "UPDATE flag_rules SET value = $4::text::jsonb, \
                    expires_at = timestamptz 'epoch' + $5::bigint * interval '1 microsecond', \
                    version = version + 1 \
             WHERE org_id = $1 AND flag_key = $2 AND workspace_id IS NOT DISTINCT FROM $3 \
                   AND id = $6 AND version = $7 \
             RETURNING id, version",
            org,
            flag.key,
            workspace,
            value,
            expires,
            seen.id,
            seen.version,
        )
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| RuleRevision {
            id: r.id,
            version: r.version,
        })
    } else {
        sqlx::query!(
            "INSERT INTO flag_rules (org_id, flag_key, workspace_id, value, expires_at) \
             VALUES ($1, $2, $3, $4::text::jsonb, \
                     timestamptz 'epoch' + $5::bigint * interval '1 microsecond') \
             ON CONFLICT (org_id, flag_key, workspace_id) DO NOTHING RETURNING id, version",
            org,
            flag.key,
            workspace,
            value,
            expires,
        )
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| RuleRevision {
            id: r.id,
            version: r.version,
        })
    };
    Ok(new)
}

/// Removes the rule `seen` of `workspace` (`None`: the organization); whether it was still there.
///
/// # Errors
/// The database refused the write.
pub async fn remove_rule(
    tx: &mut TenantTx,
    org: Uuid,
    key: &str,
    workspace: Option<Uuid>,
    seen: RuleRevision,
) -> Result<bool, StoreError> {
    let removed = sqlx::query!(
        "DELETE FROM flag_rules WHERE org_id = $1 AND flag_key = $2 \
         AND workspace_id IS NOT DISTINCT FROM $3 AND id = $4 AND version = $5",
        org,
        key,
        workspace,
        seen.id,
        seen.version,
    )
    .execute(&mut **tx)
    .await?;
    Ok(removed.rows_affected() == 1)
}

/// Removes the row and the rules of a flag `registry` no longer declares, at `version`; whether it was at it. A key
/// declared again later then starts from its declaration.
///
/// # Errors
/// The flag is still declared, or the database refused the write.
pub async fn remove_flag(
    tx: &mut TenantTx,
    org: Uuid,
    registry: &[Flag],
    key: &str,
    version: i64,
) -> Result<bool, StoreError> {
    if registry.iter().any(|flag| flag.key == key) {
        return Err(StoreError::Refused(format!(
            "flag {key} is declared: archive it instead"
        )));
    }
    let removed = sqlx::query!(
        "DELETE FROM flags WHERE org_id = $1 AND key = $2 AND version = $3",
        org,
        key,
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

/// Whether the organization has the workspace.
///
/// # Errors
/// The database refused the read.
pub async fn workspace_exists(tx: &mut TenantTx, workspace: Uuid) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM workspaces WHERE id = $1) AS "found!""#,
        workspace,
    )
    .fetch_one(&mut **tx)
    .await?)
}
