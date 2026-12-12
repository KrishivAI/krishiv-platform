// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The location rules. No store is needed.

use std::collections::BTreeMap;

use krishiv_platform_catalog::location::{
    Location, LocationError, PATH_PROPERTIES, check_external, check_managed,
};

const FOLDER: &str = "s3://lake/o/org/w/ws/c/cat/t/tbl";
const CLASS: Option<&str> = Some("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED");

fn at(url: &str) -> Result<Location, LocationError> {
    Location::parse(url)
}

#[test]
fn the_normal_form_rewrites_only_the_scheme_and_the_final_slash() -> Result<(), LocationError> {
    for (given, normal) in [
        ("s3://lake/a/b/", "s3://lake/a/b"),
        ("s3a://lake/a", "s3://lake/a"),
        ("S3N://lake/a", "s3://lake/a"),
        ("s3://lake", "s3://lake"),
        ("s3://lake/", "s3://lake"),
        ("file:///srv/lake", "file:///srv/lake"),
        ("file:///", "file://"),
        (
            "s3://lake/name=a%2Fb/%2e%2E/x y",
            "s3://lake/name=a%2Fb/%2e%2E/x y",
        ),
    ] {
        assert_eq!(at(given)?.as_str(), normal, "{given}");
    }
    Ok(())
}

#[test]
fn a_form_that_is_not_understood_is_refused() {
    for url in [
        "",
        "/srv/lake",
        "file:/srv/lake",
        "://lake/a",
        "3s://lake/a",
        "s3://x@lake/a",
        "s3://x:y@lake/a",
        "https://lake.s3.amazonaws.com/a",
        "http://lake/a",
        "gs://lake/a",
        "abfss://c@acc.dfs.core.windows.net/a",
        "wasbs://c@acc.blob.core.windows.net/a",
        "s 3://lake/a",
        "s3:///a",
        "s3://",
        "file://localhost/srv",
        "s3://Lake/a",
        "s3://./a",
        "s3://../a",
        "s3://.lake/a",
        "s3://lake./a",
        "s3://-lake/a",
        "s3://lake-/a",
        "s3://lake:80/a",
        "s3://la%6Be/a",
        "s3://lake//a",
        "s3://lake/a//",
        "s3://lake//",
        "s3://lake/a/./b",
        "s3://lake/a/../b",
        "s3://lake/..",
        "s3://lake/a\nb",
        "s3://lake/a\0",
        "s3://lake/a?b",
        "s3://lake/a#b",
    ] {
        let refused = Location::parse(url);
        assert!(
            matches!(refused, Err(LocationError::Invalid { .. })),
            "{url:?}: {refused:?}"
        );
    }
}

#[test]
fn lies_under_compares_whole_segments_of_the_literal_key() -> Result<(), LocationError> {
    let folder = at(FOLDER)?;
    assert!(folder.contains(&at(&format!("{FOLDER}/data/f.parquet"))?));
    assert!(folder.contains(&at("s3a://lake/o/org/w/ws/c/cat/t/tbl/data/p=a%2Fb/f")?));
    assert!(!folder.contains(&folder));
    assert!(folder.covers(&folder));
    for outside in [
        "s3://lake/o/org/w/ws/c/cat/t/tbl2/f",
        "s3://lake/o/org/w/ws/c/cat/t",
        "s3://lake/o/org/w/ws/c/cat/t/tbl%2Ff",
        "s3://lake2/o/org/w/ws/c/cat/t/tbl/f",
        "file:///o/org/w/ws/c/cat/t/tbl/f",
    ] {
        assert!(!folder.covers(&at(outside)?), "{outside}");
    }
    assert!(at("s3://lake")?.contains(&at("s3://lake/a")?));
    assert!(at("file://")?.contains(&at("file:///a")?));
    Ok(())
}

#[test]
fn a_managed_object_takes_only_its_own_folder() -> Result<(), LocationError> {
    let folder = at(FOLDER)?;
    let none = BTreeMap::new();
    assert_eq!(check_managed(&folder, None, &none), Ok(()));
    assert_eq!(
        check_managed(&folder, Some(&format!("{FOLDER}/")), &none),
        Ok(())
    );
    for other in [
        "s3://lake/o/org/w/ws/c/cat/t/other",
        "s3://lake/o/org/w/ws/c/cat/t/tbl/sub",
        "s3://elsewhere/t",
        "not a url",
    ] {
        let refused = check_managed(&folder, Some(other), &none);
        assert_eq!(
            refused,
            Err(LocationError::ManagedNotAllowed { field: "location" }),
            "{other}"
        );
        assert_eq!(refused.err().and_then(|e| e.error_class()), CLASS);
    }
    Ok(())
}

#[test]
fn every_path_property_lies_under_the_folder() -> Result<(), LocationError> {
    let folder = at(FOLDER)?;
    for field in PATH_PROPERTIES {
        let one = |value: String| BTreeMap::from([(field.to_owned(), value)]);
        for inside in [format!("{FOLDER}/data"), format!("{FOLDER}/data/")] {
            assert_eq!(
                check_managed(&folder, None, &one(inside)),
                Ok(()),
                "{field}"
            );
        }
        for outside in [
            FOLDER.to_owned(),
            "s3://lake/o/org/w/ws".to_owned(),
            format!("{FOLDER}/../other"),
            format!("{FOLDER}x"),
            String::new(),
        ] {
            assert_eq!(
                check_managed(&folder, None, &one(outside)),
                Err(LocationError::ManagedNotAllowed { field })
            );
        }
    }
    let unrelated = BTreeMap::from([("comment".to_owned(), "s3://elsewhere".to_owned())]);
    assert_eq!(check_managed(&folder, None, &unrelated), Ok(()));
    Ok(())
}

#[test]
fn a_managed_table_takes_no_location_provider() -> Result<(), LocationError> {
    let folder = at(FOLDER)?;
    let field = "write.location-provider.impl";
    for value in ["com.example.Elsewhere", ""] {
        let properties = BTreeMap::from([(field.to_owned(), value.to_owned())]);
        let refused = check_managed(&folder, None, &properties);
        assert_eq!(refused, Err(LocationError::ManagedNotAllowed { field }));
        assert_eq!(refused.err().and_then(|e| e.error_class()), CLASS);
    }
    Ok(())
}

#[test]
fn managed_storage_is_never_an_external_location() -> Result<(), LocationError> {
    let root = at("s3://lake/managed")?;
    for url in [
        "s3://lake/managed",
        "s3a://lake/managed/o/org/",
        "s3://lake",
    ] {
        let refused = check_external(&root, url);
        assert_eq!(
            refused,
            Err(LocationError::ManagedNotAllowed { field: "url" }),
            "{url}"
        );
        assert_eq!(refused.err().and_then(|e| e.error_class()), CLASS);
    }
    for url in [
        "s3://lake/managed2",
        "s3://lake/other",
        "s3://other/managed",
    ] {
        assert_eq!(check_external(&root, url), Ok(at(url)?));
    }
    // Other spellings a reader resolves to the managed bucket are not locations at all.
    for url in [
        "s3://lake/other/../managed",
        "s3://x@lake/managed",
        "https://lake.s3.amazonaws.com/managed",
    ] {
        let refused = check_external(&root, url);
        assert!(
            matches!(refused, Err(LocationError::Invalid { .. })),
            "{url}: {refused:?}"
        );
    }
    Ok(())
}
