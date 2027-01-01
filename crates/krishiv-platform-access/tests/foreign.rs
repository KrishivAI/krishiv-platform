// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A foreign catalog's object ids and `read.*` settings.

use krishiv_platform_access::foreign::{ForeignObject, SettingRefusal, check_catalog_setting};
use proptest::prelude::*;
use uuid::Uuid;

fn object(schema: &str, table: Option<&str>) -> ForeignObject {
    ForeignObject {
        catalog: Uuid::from_u128(7),
        schema: schema.to_owned(),
        table: table.map(str::to_owned),
    }
}

/// Names rich in the two characters the encoding changes.
fn name() -> impl Strategy<Value = String> {
    prop_oneof!["[a-zA-Z%/=.25F]{1,8}", "\\PC{1,8}"]
}

proptest! {
    #[test]
    fn writing_then_reading_gives_the_same_names(
        schema in name(),
        table in proptest::option::of(name()),
    ) {
        let written = object(&schema, table.as_deref());
        let id = written.object_id();
        prop_assert_eq!(id.matches('/').count(), 1 + usize::from(table.is_some()));
        prop_assert_eq!(ForeignObject::parse(&id), Some(written));
    }

    #[test]
    fn what_is_read_is_written_back_the_same(rest in "[a-z%/25F]{0,12}") {
        let id = format!("{}/{rest}", Uuid::from_u128(7));
        if let Some(read) = ForeignObject::parse(&id) {
            prop_assert_eq!(read.object_id(), id);
        }
    }
}

#[test]
fn a_slash_in_a_name_is_not_a_separator() {
    let a = object("a/b", Some("c")).object_id();
    let b = object("a", Some("b/c")).object_id();
    assert_ne!(a, b);
    assert!(a.ends_with("/a%2Fb/c"), "{a}");
    assert!(object("Sales%", None).object_id().ends_with("/Sales%25"));
}

#[test]
fn other_strings_are_no_foreign_object() {
    let id = Uuid::from_u128(0xabc);
    for bad in [
        id.to_string(),
        format!("{id}/"),
        format!("{id}/s/"),
        format!("{id}/s/t/u"),
        format!("{id}/%"),
        format!("{id}/%2f"),
        format!("{id}/%41"),
        format!("{}/s", id.to_string().to_uppercase()),
        format!("{}/s", id.simple()),
        "sales/s".to_owned(),
    ] {
        assert_eq!(ForeignObject::parse(&bad), None, "{bad}");
    }
}

#[test]
fn a_catalog_may_only_be_stricter() {
    let lower = Err(SettingRefusal::Looser("lower is stricter"));
    let higher = Err(SettingRefusal::Looser("higher is stricter"));
    let bad = Err(SettingRefusal::BadValue);
    // (setting, the connection's value, the catalog's value, the answer)
    let timeout = "read.statement_timeout_seconds";
    let rows = "read.max_estimated_rows";
    let parallel = "read.parallel_min_rows";
    for (name, held, set, expected) in [
        (timeout, None, "300", Ok(())),
        (timeout, None, "299", Ok(())),
        (timeout, None, "301", lower.clone()),
        (timeout, Some("60"), "61", lower.clone()),
        (timeout, Some("600"), "600", Ok(())),
        // Zero turns Postgres's timeout off.
        (timeout, None, "0", bad.clone()),
        (timeout, None, "+1", bad.clone()),
        (timeout, None, "", bad.clone()),
        (rows, None, "10000000", Ok(())),
        (rows, None, "10000001", lower.clone()),
        (rows, Some("5"), "4", Ok(())),
        (rows, None, "0", bad.clone()),
        (parallel, None, "1000000", Ok(())),
        (parallel, None, "999999", higher.clone()),
        (parallel, Some("5"), "4", higher),
        (parallel, Some("5"), "6", Ok(())),
        (parallel, None, "many", bad.clone()),
        ("read.parallel_on_primary", None, "false", Ok(())),
        ("read.parallel_on_primary", Some("true"), "false", Ok(())),
        (
            "read.parallel_on_primary",
            Some("true"),
            "true",
            Err(SettingRefusal::Looser("a catalog may set false only")),
        ),
        ("read.parallel_on_primary", None, "no", bad.clone()),
        ("read.large_scan_hint", Some("everyone"), "managers", Ok(())),
        (
            "read.large_scan_hint",
            Some("everyone"),
            "everyone",
            Err(SettingRefusal::Looser("a catalog may set managers only")),
        ),
        ("read.large_scan_hint", None, "nobody", bad),
    ] {
        assert_eq!(
            check_catalog_setting(name, set, held),
            expected,
            "{name} {held:?} {set}"
        );
    }
}

#[test]
fn a_connections_setting_and_an_unknown_one_are_refused() {
    for name in ["read.max_sessions", "read.read_only", "read.replica_host"] {
        assert_eq!(
            check_catalog_setting(name, "1", None),
            Err(SettingRefusal::ConnectionOnly),
            "{name}"
        );
    }
    assert_eq!(
        check_catalog_setting("read.max_rows_per_query", "1", None),
        Err(SettingRefusal::Unknown)
    );
}
