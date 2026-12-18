// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! One table as the Iceberg routes serve it through a branch's warehouse: its base, read from the base file when the
//! create did not know it, and the two rewrites of [`crate::branches::view`] on the table's stored metadata.

use krishiv_platform_store::Store;
use uuid::Uuid;

use crate::branches::view::{self, BranchCommitError, BranchOnTable};
use crate::branches::{BranchBase, BranchTable, ref_name, store};
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::requirements::Requirement;
use crate::iceberg::commit::route::{TableFiles, stored};
use crate::iceberg::commit::updates::Update;
use crate::iceberg::error::IcebergError;

/// A branch on one table, its base known.
#[derive(Debug)]
pub(crate) struct Through {
    ref_name: String,
    base: Option<i64>,
}

impl Through {
    /// Reads the base of `held`. One the create left unresolved is `main`'s snapshot in the base file; it is kept in the
    /// row, so the file is read once and the table's other snapshots are no longer pinned. `current` is the table's
    /// metadata file and what it holds: often it still is the base file.
    ///
    /// # Errors
    /// The base file could not be read, or the store failed.
    pub(crate) async fn read(
        db: &Store,
        (org_id, workspace_id): (Uuid, Uuid),
        files: &dyn TableFiles,
        held: &BranchTable,
        current: (&str, &TableMetadata),
    ) -> Result<Self, IcebergError> {
        let base = match held.base {
            BranchBase::At(id) => Some(id),
            BranchBase::Empty => None,
            BranchBase::Unresolved => {
                let (location, metadata) = current;
                let base = if held.base_metadata_location == location {
                    metadata.current_snapshot_id()
                } else {
                    stored(files, &held.base_metadata_location)
                        .await?
                        .current_snapshot_id()
                };
                let mut tx = db.workspace(org_id, workspace_id).await?;
                store::resolve_base(&mut tx, held, base).await?;
                tx.commit().await?;
                base
            }
        };
        Ok(Self {
            ref_name: ref_name(held.branch_id),
            base,
        })
    }

    fn on<'a>(&'a self, stored: &'a TableMetadata) -> BranchOnTable<'a> {
        BranchOnTable {
            stored,
            ref_name: &self.ref_name,
            base: self.base,
        }
    }

    /// The branch's snapshot on the table, by the table's metadata.
    pub(crate) fn head(&self, metadata: &TableMetadata) -> Option<i64> {
        self.on(metadata).head()
    }

    /// The table's metadata as the branch shows it.
    pub(crate) fn seen(&self, metadata: &TableMetadata) -> TableMetadata {
        view::as_main(metadata, self.head(metadata))
    }

    /// A commit made through the branch, as a commit on the table ([`view::translate`]).
    ///
    /// # Errors
    /// [`BranchCommitError`].
    pub(crate) fn translate(
        &self,
        stored: &TableMetadata,
        requirements: &[Requirement],
        updates: &[Update],
    ) -> Result<(Vec<Requirement>, Vec<Update>), BranchCommitError> {
        view::translate(self.on(stored), requirements.to_vec(), updates.to_vec())
    }
}
