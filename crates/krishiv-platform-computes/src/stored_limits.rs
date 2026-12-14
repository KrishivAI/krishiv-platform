// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The limits that wait for an admin's confirmation (`computes.md` section 8.2; T8 K2.1): 0.1 stored a compute's limits and
//! sent none of them to the engine, so an upgrade does not put them in force by itself
//! ([`crate::settings::Limits::confirmed_by`]). `platformd upgrade-check` prints this list.

use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

/// A compute with at least one limit that no admin has confirmed.
#[derive(Debug, Clone, PartialEq)]
pub struct Unconfirmed {
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The compute.
    pub compute_id: Uuid,
    /// Its name.
    pub name: String,
    /// The limits that wait, by field name, with their stored values.
    pub limits: Vec<(String, serde_json::Value)>,
}

/// Every live compute of the install with a limit that waits, in a fixed order. A `registered` one is left out: the
/// platform never puts its limits in force (`enforcement` answers `not_applicable`), so there is nothing to confirm.
/// Reads only, with no holder set (the `cross_org` policy).
///
/// The column of confirmed limits is read through `to_jsonb`, so the list is the same before this release's migration,
/// when the column is not there yet: every stored limit waits. The stored objects are compared field by field and not
/// through [`crate::settings::Limits`], so a row that type refuses is listed and does not hide the others.
///
/// # Errors
/// The database refused the read.
pub async fn unconfirmed(store: &Store) -> Result<Vec<Unconfirmed>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let rows = sqlx::query!(
        r#"SELECT c.workspace_id, c.id, c.name, c.limits,
                  coalesce(to_jsonb(c) -> 'limits_confirmed', '{}') AS "confirmed!"
           FROM computes c
           WHERE c.deleted_at IS NULL AND c.backend <> 'registered' AND jsonb_strip_nulls(c.limits) <> '{}'
           ORDER BY c.org_id, c.workspace_id, c.name_key, c.id"#
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let limits = waiting(&row.limits, &row.confirmed);
            (!limits.is_empty()).then_some(Unconfirmed {
                workspace_id: row.workspace_id,
                compute_id: row.id,
                name: row.name,
                limits,
            })
        })
        .collect())
}

/// The fields set in `stored` whose value `confirmed` does not hold.
fn waiting(
    stored: &serde_json::Value,
    confirmed: &serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    stored
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(field, value)| !value.is_null() && confirmed.get(field.as_str()) != Some(value))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::waiting;
    use crate::settings::Limits;

    /// What waits is what `confirmed_by` keeps from a member: the two must not drift apart.
    #[test]
    fn a_limit_waits_exactly_when_confirmed_by_drops_it() {
        let stored = Limits {
            concurrency: Some(4),
            memory_per_query_bytes: Some(1 << 30),
            time_limit_seconds: Some(600),
            max_queued: Some(0),
            ..Limits::default()
        };
        let confirmed = Limits {
            concurrency: Some(4),
            memory_per_query_bytes: Some(1 << 20),
            max_queued: Some(0),
            ..Limits::default()
        };
        for confirmed in [Limits::default(), confirmed, stored] {
            let waits = waiting(&stored.to_json(), &confirmed.to_json());
            let applies = stored.confirmed_by(&confirmed).to_json();
            for (field, value) in stored.to_json().as_object().into_iter().flatten() {
                let listed = waits.iter().any(|(f, v)| f == field && v == value);
                let kept = applies.get(field).is_some_and(|v| !v.is_null());
                assert_eq!(listed, !value.is_null() && !kept, "{field}");
            }
        }
    }
}
