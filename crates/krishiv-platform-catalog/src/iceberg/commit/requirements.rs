// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Step 3 of the commit path: the Iceberg REST requirements (`TableRequirement` of the REST specification)
//! checked against the stored metadata. A mismatch is `409 CommitFailedException`, which a client answers by
//! reloading the table and retrying. The checks follow Iceberg's `UpdateRequirement` classes: a branch or tag
//! asserted absent (`snapshot-id: null`) fails when it exists, and one asserted at a snapshot fails when it is
//! missing or elsewhere.

use serde::Deserialize;

use crate::iceberg::commit::metadata::TableMetadata;

/// One requirement of a commit request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Requirement {
    /// The table must not exist (a create transaction).
    #[serde(rename = "assert-create")]
    Create,
    /// The table's UUID.
    #[serde(rename = "assert-table-uuid")]
    TableUuid {
        /// The UUID the client read.
        uuid: String,
    },
    /// A branch or tag is at a snapshot, or absent when `snapshot_id` is `None`.
    #[serde(rename = "assert-ref-snapshot-id")]
    RefSnapshotId {
        /// The branch or tag.
        #[serde(rename = "ref")]
        name: String,
        /// The snapshot, or `None` for "does not exist".
        #[serde(rename = "snapshot-id")]
        snapshot_id: Option<i64>,
    },
    /// `last-column-id`.
    #[serde(rename = "assert-last-assigned-field-id")]
    LastAssignedFieldId {
        /// The value the client read.
        #[serde(rename = "last-assigned-field-id")]
        id: i64,
    },
    /// `current-schema-id`.
    #[serde(rename = "assert-current-schema-id")]
    CurrentSchemaId {
        /// The value the client read.
        #[serde(rename = "current-schema-id")]
        id: i64,
    },
    /// `last-partition-id`.
    #[serde(rename = "assert-last-assigned-partition-id")]
    LastAssignedPartitionId {
        /// The value the client read.
        #[serde(rename = "last-assigned-partition-id")]
        id: i64,
    },
    /// `default-spec-id`.
    #[serde(rename = "assert-default-spec-id")]
    DefaultSpecId {
        /// The value the client read.
        #[serde(rename = "default-spec-id")]
        id: i64,
    },
    /// `default-sort-order-id`.
    #[serde(rename = "assert-default-sort-order-id")]
    DefaultSortOrderId {
        /// The value the client read.
        #[serde(rename = "default-sort-order-id")]
        id: i64,
    },
}

/// A requirement the stored metadata does not meet (`409 CommitFailedException`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Requirement failed: {0}")]
pub struct CommitFailed(pub String);

fn mismatch(what: &str, expected: i64, found: i64) -> Result<(), CommitFailed> {
    if expected == found {
        Ok(())
    } else {
        Err(CommitFailed(format!(
            "{what} changed: expected id {expected} != {found}"
        )))
    }
}

impl Requirement {
    /// Checks the requirement against the stored metadata, `None` when the table does not exist yet.
    ///
    /// # Errors
    /// [`CommitFailed`] when the metadata does not meet it.
    pub fn check(&self, base: Option<&TableMetadata>) -> Result<(), CommitFailed> {
        let Some(base) = base else {
            return match self {
                Self::Create | Self::LastAssignedFieldId { .. } => Ok(()),
                _ => Err(CommitFailed("table does not exist".to_owned())),
            };
        };
        match self {
            Self::Create => Err(CommitFailed("table already exists".to_owned())),
            Self::TableUuid { uuid } => match base.table_uuid() {
                Some(found) if found.eq_ignore_ascii_case(uuid) => Ok(()),
                found => Err(CommitFailed(format!(
                    "UUID does not match: expected {uuid} != {}",
                    found.unwrap_or("null")
                ))),
            },
            Self::RefSnapshotId { name, snapshot_id } => {
                match (base.ref_snapshot_id(name), snapshot_id) {
                    (Some(_), None) => Err(CommitFailed(format!(
                        "reference {name} was created concurrently"
                    ))),
                    (Some(found), Some(expected)) => {
                        mismatch(&format!("reference {name}"), *expected, found)
                    }
                    (None, Some(expected)) => Err(CommitFailed(format!(
                        "reference {name} is missing; expected {expected}"
                    ))),
                    (None, None) => Ok(()),
                }
            }
            Self::LastAssignedFieldId { id } => match base.last_column_id() {
                Some(found) => mismatch("last assigned field id", *id, found),
                None => Err(CommitFailed(format!(
                    "last assigned field id changed: expected id {id} != null"
                ))),
            },
            Self::CurrentSchemaId { id } => {
                mismatch("current schema", *id, base.current_schema_id())
            }
            Self::LastAssignedPartitionId { id } => {
                mismatch("last assigned partition id", *id, base.last_partition_id())
            }
            Self::DefaultSpecId { id } => {
                mismatch("default partition spec", *id, base.default_spec_id())
            }
            Self::DefaultSortOrderId { id } => {
                mismatch("default sort order", *id, base.default_sort_order_id())
            }
        }
    }
}

/// Checks every requirement in order; the first unmet one is the refusal.
///
/// # Errors
/// [`CommitFailed`] for the first requirement the metadata does not meet.
pub fn check_all(
    requirements: &[Requirement],
    base: Option<&TableMetadata>,
) -> Result<(), CommitFailed> {
    requirements.iter().try_for_each(|r| r.check(base))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use serde_json::{Value, json};

    use super::*;

    fn base() -> TableMetadata {
        TableMetadata::from_value(json!({
            "table-uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1", "last-column-id": 7,
            "current-schema-id": 3, "last-partition-id": 1004, "default-spec-id": 2,
            "default-sort-order-id": 1, "current-snapshot-id": 55,
            "refs": {"main": {"snapshot-id": 55, "type": "branch"}}
        }))
        .expect("object")
    }

    fn req(v: Value) -> Requirement {
        serde_json::from_value(v).expect("requirement")
    }

    fn ok(v: Value) -> bool {
        req(v).check(Some(&base())).is_ok()
    }

    #[test]
    fn every_requirement_parses_from_the_rest_shape() {
        let all = json!([
            {"type": "assert-create"},
            {"type": "assert-table-uuid", "uuid": "9C12D441-03FE-4693-9A96-A0705DDF69C1"},
            {"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": 55},
            {"type": "assert-ref-snapshot-id", "ref": "dev", "snapshot-id": null},
            {"type": "assert-last-assigned-field-id", "last-assigned-field-id": 7},
            {"type": "assert-current-schema-id", "current-schema-id": 3},
            {"type": "assert-last-assigned-partition-id", "last-assigned-partition-id": 1004},
            {"type": "assert-default-spec-id", "default-spec-id": 2},
            {"type": "assert-default-sort-order-id", "default-sort-order-id": 1}
        ]);
        let reqs: Vec<Requirement> = serde_json::from_value(all).expect("requirements");
        assert_eq!(reqs.len(), 9);
        assert_eq!(
            check_all(&reqs[1..], Some(&base())),
            Ok(()),
            "all but assert-create hold"
        );
        assert!(check_all(&reqs, Some(&base())).is_err());
        assert!(serde_json::from_value::<Requirement>(json!({"type": "assert-nothing"})).is_err());
    }

    #[test]
    fn a_changed_value_fails_the_commit() {
        assert!(!ok(json!({"type": "assert-table-uuid", "uuid": "other"})));
        assert!(!ok(
            json!({"type": "assert-last-assigned-field-id", "last-assigned-field-id": 6})
        ));
        assert!(!ok(
            json!({"type": "assert-current-schema-id", "current-schema-id": 4})
        ));
        assert!(!ok(
            json!({"type": "assert-last-assigned-partition-id", "last-assigned-partition-id": 1000})
        ));
        assert!(!ok(
            json!({"type": "assert-default-spec-id", "default-spec-id": 0})
        ));
        assert!(!ok(
            json!({"type": "assert-default-sort-order-id", "default-sort-order-id": 0})
        ));
        let e = req(json!({"type": "assert-current-schema-id", "current-schema-id": 4}))
            .check(Some(&base()))
            .expect_err("changed");
        assert_eq!(
            e.to_string(),
            "Requirement failed: current schema changed: expected id 4 != 3"
        );
    }

    #[test]
    fn refs_follow_icebergs_rules() {
        assert!(ok(
            json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": 55})
        ));
        assert!(!ok(
            json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": 54})
        ));
        assert!(!ok(
            json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": null})
        ));
        assert!(!ok(
            json!({"type": "assert-ref-snapshot-id", "ref": "dev", "snapshot-id": 55})
        ));
        assert!(ok(
            json!({"type": "assert-ref-snapshot-id", "ref": "dev", "snapshot-id": null})
        ));
    }

    #[test]
    fn a_table_without_a_value_fails_where_iceberg_would() {
        let bare = TableMetadata::from_value(json!({})).expect("object");
        let r = req(json!({"type": "assert-last-assigned-field-id", "last-assigned-field-id": 1}));
        assert!(r.check(Some(&bare)).is_err());
        let r = req(json!({"type": "assert-table-uuid", "uuid": "u"}));
        assert!(r.check(Some(&bare)).is_err());
    }

    #[test]
    fn a_missing_table_meets_only_create() {
        assert_eq!(req(json!({"type": "assert-create"})).check(None), Ok(()));
        assert!(
            req(json!({"type": "assert-last-assigned-field-id", "last-assigned-field-id": 1}))
                .check(None)
                .is_ok()
        );
        assert!(
            req(json!({"type": "assert-current-schema-id", "current-schema-id": 0}))
                .check(None)
                .is_err()
        );
        assert!(!ok(json!({"type": "assert-create"})));
    }
}
