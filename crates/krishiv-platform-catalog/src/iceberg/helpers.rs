// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The helper tables of AUTO CDC datasets. A pipeline that fills a table with AUTO CDC keeps a second table beside it,
//! [`HELPER_PREFIX`] and the target's name, with what the next run needs: the deleted keys, or the changes that came
//! out of order. It holds values of the target, and none of the target's grants, masks and row filters covers it.
//!
//! So only a run of the pipeline that fills the target uses it. The layer that knows the run puts a [`PipelineRun`] in
//! the request, and each transaction that the request opens names the run's targets to the database ([`open`]). For
//! every other transaction the database hides the helper's row (the policy `helper_hidden` on `objects`): a list, a
//! load, a search or a grant answers as for a table that is not there, also for an admin and for the owner.

use std::sync::Arc;

use sqlx::PgConnection;
use uuid::Uuid;

use crate::iceberg::error::IcebergError;
use crate::iceberg::store::SchemaRow;
use crate::names::{MAX_NAME_CHARS, Name, NameError, RESERVED_PREFIX};

/// What the name of a helper table starts with; the target's name follows.
pub const HELPER_PREFIX: &str = "__spark_autocdc_aux_state_";

/// The open run of a pipeline that makes a request, as the authentication layer found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineRun {
    /// The run.
    pub id: Uuid,
    /// The tables that the pipeline fills with AUTO CDC: the run uses their helpers.
    pub targets: Arc<[Uuid]>,
}

/// The name of the helper table of `target`, which has the form of a stored name.
///
/// # Errors
/// [`NameError::TooLong`] when no name is left for it: the prefix takes its part of the 255 characters.
pub fn helper_name(target: &str) -> Result<String, NameError> {
    let name = format!("{HELPER_PREFIX}{target}");
    let chars = name.chars().count();
    if chars > MAX_NAME_CHARS {
        return Err(NameError::TooLong { chars });
    }
    Ok(name)
}

/// Opens the helpers of `run`'s targets to the transaction of `conn`, until it ends. Without a run nothing changes.
pub(crate) async fn open(
    conn: &mut PgConnection,
    run: Option<&PipelineRun>,
) -> Result<(), sqlx::Error> {
    let Some(run) = run.filter(|run| !run.targets.is_empty()) else {
        return Ok(());
    };
    let targets: Vec<String> = run.targets.iter().map(Uuid::to_string).collect();
    sqlx::query("SELECT set_config('krishiv.helpers', $1, true)")
        .bind(targets.join(","))
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether `table` is a helper that `run` commits to. It has no quality checks: an alert would name it to people who
/// see the target.
pub(crate) async fn is_one(
    conn: &mut PgConnection,
    run: Option<&PipelineRun>,
    table: Uuid,
) -> Result<bool, sqlx::Error> {
    if run.is_none_or(|run| run.targets.is_empty()) {
        return Ok(false);
    }
    let found: Option<bool> =
        sqlx::query_scalar("SELECT helper_of IS NOT NULL FROM objects WHERE id = $1")
            .bind(table)
            .fetch_optional(conn)
            .await?;
    Ok(found == Some(true))
}

/// The name and the target of the table `name` that a request creates in `schema`, when it is the helper of a target
/// of `run`. `None` for every other name, which the create then checks as any name: a name with the prefix is a
/// reserved one. The target is locked, so that it is not dropped or renamed until the create has committed.
pub(crate) async fn named(
    conn: &mut PgConnection,
    schema: &SchemaRow,
    name: &str,
    run: Option<&PipelineRun>,
) -> Result<Option<(Name, Uuid)>, IcebergError> {
    let (Some(run), Some(asked)) = (run, Name::lookup(name)) else {
        return Ok(None);
    };
    let Some(target) = target_key(&asked.key) else {
        return Ok(None);
    };
    let found: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, name_key FROM objects WHERE schema_id = $1 AND name_key = $2 AND id = ANY($3) \
         AND helper_of IS NULL AND state = 'live' AND deleted_at IS NULL \
         AND kind IN ('table', 'streaming_table') FOR SHARE",
    )
    .bind(schema.id)
    .bind(target)
    .bind(&*run.targets)
    .fetch_optional(conn)
    .await?;
    let Some((id, target, key)) = found else {
        return Ok(None);
    };
    // The target's name as it is stored, so a rename of the target gives the helper the same name as this create.
    let name = Name {
        name: helper_name(&target)?,
        key: format!("{HELPER_PREFIX}{key}"),
    };
    Ok(Some((name, id)))
}

/// The key of the target whose helper has the key `key`; `None` for a name that is no helper's.
fn target_key(key: &str) -> Option<&str> {
    key.strip_prefix(HELPER_PREFIX)
        .filter(|target| !target.is_empty() && !target.starts_with(RESERVED_PREFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_is_named_after_its_target() {
        assert_eq!(
            helper_name("Orders").ok().as_deref(),
            Some("__spark_autocdc_aux_state_Orders")
        );
        let key = Name::lookup("__SPARK_autocdc_aux_state_Orders").map(|name| name.key);
        assert_eq!(key.as_deref().and_then(target_key), Some("orders"));
    }

    #[test]
    fn a_target_whose_helper_has_no_room_for_a_name_is_refused() {
        let longest = MAX_NAME_CHARS - HELPER_PREFIX.len();
        assert!(helper_name(&"ä".repeat(longest)).is_ok());
        assert_eq!(
            helper_name(&"ä".repeat(longest + 1)),
            Err(NameError::TooLong {
                chars: MAX_NAME_CHARS + 1
            })
        );
    }

    #[test]
    fn no_other_name_is_a_helpers() {
        for key in [
            "orders",
            "__orders",
            "__spark_autocdc_aux_state_",
            "__spark_autocdc_aux_state___workspace",
            "x__spark_autocdc_aux_state_orders",
        ] {
            assert_eq!(target_key(key), None, "{key}");
        }
    }
}
