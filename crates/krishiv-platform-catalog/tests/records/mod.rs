// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit records a file route's tests read.

use std::error::Error;

use crate::common::Vol;

/// The `[action, outcome]` of the workspace's audit records, oldest first.
pub(crate) async fn records(v: &Vol) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let rows = sqlx::query_as("SELECT action, outcome FROM audit_records ORDER BY at")
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(rows)
}

/// How many of `records` are `action` with `outcome`.
pub(crate) fn count(records: &[(String, String)], action: &str, outcome: &str) -> usize {
    records
        .iter()
        .filter(|(a, o)| a == action && o == outcome)
        .count()
}
