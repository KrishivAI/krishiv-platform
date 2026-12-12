// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The path builder of managed storage. Every segment is an id or a fixed folder name, never a name, so a rename
//! moves nothing; schemas are not in the path, so a table that changes schema within its catalog keeps its files.

use krishiv_platform_types::{
    CatalogId, OperationId, OrgId, PersonId, ServicePrincipalId, TableId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use crate::location::Location;

/// Whose personal schema an object is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal {
    /// A person.
    Person(PersonId),
    /// A service principal.
    ServicePrincipal(ServicePrincipalId),
}

/// Where in a workspace a managed table lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableHome {
    /// A schema of this catalog.
    Catalog(CatalogId),
    /// This principal's personal schema.
    Personal(Principal),
}

/// Where in a workspace a managed volume lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeHome {
    /// A schema of this catalog.
    Catalog(CatalogId),
    /// This principal's personal schema.
    Personal(Principal),
    /// One of the hidden volumes of `system.__workspace`.
    Hidden,
}

/// The root of managed storage and the folders under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRoot(Location);

impl ManagedRoot {
    /// The managed storage whose root is `root`.
    #[must_use]
    pub fn new(root: Location) -> Self {
        Self(root)
    }

    /// The root itself: what [`crate::location::check_external`] compares with.
    #[must_use]
    pub fn location(&self) -> &Location {
        &self.0
    }

    /// The organization's prefix: everything it keeps in managed storage is under it.
    #[must_use]
    pub fn organization(&self, org: OrgId) -> Location {
        self.0.child("o").child(org)
    }

    /// A workspace's folder.
    #[must_use]
    pub fn workspace(&self, org: OrgId, workspace: WorkspaceId) -> Location {
        self.organization(org).child("w").child(workspace)
    }

    /// A managed table's folder: its `location`, exactly.
    #[must_use]
    pub fn table(
        &self,
        org: OrgId,
        workspace: WorkspaceId,
        home: TableHome,
        table: TableId,
    ) -> Location {
        let workspace = self.workspace(org, workspace);
        match home {
            TableHome::Catalog(catalog) => workspace.child("c").child(catalog),
            TableHome::Personal(principal) => personal(&workspace, principal),
        }
        .child("t")
        .child(table)
    }

    /// A managed volume's folder; its files are at their paths below it.
    #[must_use]
    pub fn volume(
        &self,
        org: OrgId,
        workspace: WorkspaceId,
        home: VolumeHome,
        volume: VolumeId,
    ) -> Location {
        let workspace = self.workspace(org, workspace);
        match home {
            VolumeHome::Catalog(catalog) => workspace.child("c").child(catalog),
            VolumeHome::Personal(principal) => personal(&workspace, principal),
            VolumeHome::Hidden => workspace,
        }
        .child("v")
        .child(volume)
    }

    /// The staging folder of an export to a customer bucket; an export is an operation.
    #[must_use]
    pub fn export_staging(&self, org: OrgId, export: OperationId) -> Location {
        self.organization(org).child("_x").child(export)
    }
}

fn personal(workspace: &Location, principal: Principal) -> Location {
    let users = workspace.child("users");
    match principal {
        Principal::Person(id) => users.child(id),
        Principal::ServicePrincipal(id) => users.child(id),
    }
}

/// The metadata file `platformd` writes for a managed table at `folder`: `<n>` is zero-padded to 20 digits, so key
/// order is version order.
#[must_use]
pub fn metadata_file(folder: &Location, version: u64, id: Uuid) -> Location {
    folder
        .child("metadata")
        .child(format_args!("{version:020}-{id}.metadata.json"))
}
