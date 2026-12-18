// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The column grants of a positioned table, as [`super::check`] compares them.

use std::collections::BTreeSet;

use sqlx::PgConnection;

use super::{APP, XORG};

/// The columns the relay alone writes on a positioned table.
pub const RELAY_COLUMNS: [&str; 3] = ["insert_order", "position", "positioned_at"];

/// A positioned table's application role may insert exactly its content columns (every column but
/// [`RELAY_COLUMNS`]), which differ per table: that set of column grants is written as one `INSERT (<content>)`, so
/// the comparison with the helper's scratch table holds. Any other set is left as it is and fails the comparison.
pub(super) async fn fold_content(
    conn: &mut PgConnection,
    oid: i64,
    grants: BTreeSet<(String, String)>,
) -> Result<BTreeSet<(String, String)>, sqlx::Error> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute WHERE attrelid = $1::bigint::oid AND attnum > 0 \
         AND NOT attisdropped ORDER BY attnum",
    )
    .bind(oid)
    .fetch_all(&mut *conn)
    .await?;
    let mut folded = grants;
    for role in [APP, XORG] {
        let content: BTreeSet<(String, String)> = columns
            .iter()
            .filter(|c| !RELAY_COLUMNS.contains(&c.as_str()))
            .map(|c| (role.to_owned(), format!("INSERT ({c})")))
            .collect();
        if content.is_subset(&folded) {
            folded = folded.difference(&content).cloned().collect();
            folded.insert((role.to_owned(), "INSERT (<content>)".to_owned()));
        }
    }
    Ok(folded)
}
