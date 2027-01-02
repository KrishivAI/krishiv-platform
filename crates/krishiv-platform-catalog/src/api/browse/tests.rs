// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Unit tests of the browse routes.

use super::*;

#[test]
fn a_dotted_name_is_read_as_it_is_written() {
    for name in [
        &["main"][..],
        &["main", "sales", "t"],
        &["a.b", "x`y", "``", "é"],
    ] {
        let name: Vec<String> = name.iter().map(|p| (*p).to_owned()).collect();
        assert_eq!(parts(&dotted(&name)), Some(name));
    }
    assert_eq!(parts("my-cat.é"), Some(vec!["my-cat".into(), "é".into()]));
    for bad in [
        "", ".", "a.", ".a", "a..b", "`a", "``", "`a`b", "a`b", "a.`",
    ] {
        assert_eq!(parts(bad), None, "{bad}");
    }
}

#[test]
fn a_token_of_another_list_is_refused() {
    let id = Uuid::from_u128(7).to_string();
    let key = |k: Value| after_of(k.as_array().map_or(&[][..], Vec::as_slice));
    let named = key(serde_json::json!(["bytes", "a", id]));
    assert!(named.is_ok_and(|a| a.0 == "a"));
    for bad in [
        serde_json::json!([]),
        serde_json::json!(["bytes"]),
        serde_json::json!(["bytes", 1, id]),
        serde_json::json!(["bytes", "a", "b"]),
        serde_json::json!(["bytes", "a\0", id]),
        serde_json::json!(["bytes", "a", id, id]),
        serde_json::json!(["other", "a", id]),
        serde_json::json!([1, id]),
        serde_json::json!(["a", "b"]),
    ] {
        assert!(key(bad).is_err_and(|e| e == bad_token()));
    }
}

#[test]
fn a_token_of_an_earlier_release_says_to_start_again() {
    let id = Uuid::from_u128(7).to_string();
    let nameless = after_of(&["bytes".into(), Value::Null, id.clone().into()]);
    assert!(nameless.is_err_and(|e| e == page::no_longer_valid()));
    for name in [Value::Null, "a".into(), "bytes".into()] {
        let old = after_of(&[name, id.clone().into()]);
        assert!(old.is_err_and(|e| e == page::no_longer_valid()));
    }
}
