// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the job module's checks and readings.

use super::*;

#[test]
fn a_body_error_names_no_submitted_value() {
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        #[expect(dead_code, reason = "read by serde only")]
        timeout_seconds: u32,
    }
    let said = |body: &str| {
        object_body::<Body>(body.as_bytes(), "a job")
            .err()
            .map(|e| format!("{e:?}"))
            .unwrap_or_default()
    };
    let typed = said(r#"{"timeout_seconds": "s3cret"}"#);
    assert!(!typed.contains("s3cret"), "{typed}");
    assert!(typed.contains("line 1 column"), "{typed}");
    assert!(said("{}").contains("missing field `timeout_seconds`"));
    assert!(said(r#"{"other": 1}"#).contains("unknown field `other`"));
}

#[test]
fn a_name_is_checked_and_folded() {
    assert_eq!(
        name_key("Nightly Load").ok().as_deref(),
        Some("nightly load")
    );
    for bad in ["", "   ", "a\nb", &"x".repeat(129)] {
        assert_eq!(
            name_key(bad).err().map(|e| e.status()),
            Some(400),
            "{bad:?}"
        );
    }
    assert!(name_key(&"é".repeat(128)).is_ok());
}

#[test]
fn a_list_token_key_round_trips_and_a_bad_one_is_refused() {
    let id = Uuid::nil();
    assert_eq!(after_of(&[json!(5), json!(id.to_string())]), Some((5, id)));
    assert_eq!(after_of(&[json!("5"), json!(id.to_string())]), None);
    assert_eq!(after_of(&[json!(5), json!("x")]), None);
    assert_eq!(after_of(&[]), None);
    assert_eq!(after_of(&[json!(-1), json!(id.to_string())]), None);
    assert_eq!(after_of(&[json!(i64::MAX), json!(id.to_string())]), None);
}

#[test]
fn a_principal_reads_by_its_kind() {
    let id = Uuid::nil();
    assert!(principal(id, Some("service"), None).id.starts_with("sp_"));
    assert!(principal(id, None, None).id.starts_with("usr_"));
    assert_eq!(principal(id, None, Some(String::new())).name, None);
    assert_eq!(principal(id, Some("agent"), None).kind, "agent");
    let person = PersonId::from_uuid(id).to_string();
    assert_eq!(principal_uuid(&person), Some(id));
    assert_eq!(principal_uuid("job_x"), None);
}
