// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The folders of managed storage.

use krishiv_platform_catalog::location::{Location, LocationError, check_external, check_managed};
use krishiv_platform_catalog::paths::{
    ManagedRoot, Principal, TableHome, VolumeHome, metadata_file,
};
use krishiv_platform_types::{
    CatalogId, OperationId, OrgId, PersonId, PlatformId, ServicePrincipalId, TableId, VolumeId,
    WorkspaceId,
};
use uuid::Uuid;

fn id<T: PlatformId>(n: u128) -> T {
    T::from_uuid(Uuid::from_u128(n))
}

fn root() -> Result<ManagedRoot, LocationError> {
    Location::parse("s3a://lake/managed/").map(ManagedRoot::new)
}

#[test]
fn every_folder_is_made_of_ids() -> Result<(), LocationError> {
    let root = root()?;
    assert_eq!(root.location().as_str(), "s3://lake/managed");
    let org: OrgId = id(1);
    let ws: WorkspaceId = id(2);
    let cat: CatalogId = id(3);
    let tbl: TableId = id(4);
    let vol: VolumeId = id(5);
    let usr: PersonId = id(6);
    let sp: ServicePrincipalId = id(7);
    let export: OperationId = id(8);

    let o = format!("s3://lake/managed/o/{org}");
    let w = format!("{o}/w/{ws}");
    assert_eq!(root.organization(org).as_str(), o);
    assert_eq!(root.workspace(org, ws).as_str(), w);

    let table = |home| root.table(org, ws, home, tbl).as_str().to_owned();
    assert_eq!(
        table(TableHome::Catalog(cat)),
        format!("{w}/c/{cat}/t/{tbl}")
    );
    assert_eq!(
        table(TableHome::Personal(Principal::Person(usr))),
        format!("{w}/users/{usr}/t/{tbl}")
    );

    let volume = |home| root.volume(org, ws, home, vol).as_str().to_owned();
    assert_eq!(
        volume(VolumeHome::Catalog(cat)),
        format!("{w}/c/{cat}/v/{vol}")
    );
    assert_eq!(
        volume(VolumeHome::Personal(Principal::ServicePrincipal(sp))),
        format!("{w}/users/{sp}/v/{vol}")
    );
    assert_eq!(volume(VolumeHome::Hidden), format!("{w}/v/{vol}"));

    assert_eq!(
        root.export_staging(org, export).as_str(),
        format!("{o}/_x/{export}")
    );
    Ok(())
}

#[test]
fn a_built_folder_reads_back_and_passes_the_rules() -> Result<(), LocationError> {
    let root = root()?;
    let folder = root.table(id(1), id(2), TableHome::Catalog(id(3)), id(4));
    assert_eq!(Location::parse(folder.as_str())?, folder);
    assert!(root.organization(id(1)).contains(&folder));
    assert!(!root.organization(id(9)).covers(&folder));
    check_managed(&folder, Some(folder.as_str()), &Default::default())?;
    assert_eq!(
        check_external(root.location(), folder.as_str()),
        Err(LocationError::ManagedNotAllowed { field: "url" })
    );
    Ok(())
}

#[test]
fn metadata_files_sort_by_version() {
    let folder = Location::parse("file:///data/t");
    let names: Vec<String> = [9, 10, u64::MAX]
        .into_iter()
        .filter_map(|n| {
            Some(
                metadata_file(folder.as_ref().ok()?, n, Uuid::nil())
                    .as_str()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        names.first().map(String::as_str),
        Some(
            "file:///data/t/metadata/00000000000000000009-00000000-0000-0000-0000-000000000000.metadata.json"
        )
    );
    assert_eq!(names.len(), 3);
    assert!(names.is_sorted());
}
