// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the access check reads from a request alone (`tests/access_check.rs` has the route over Postgres).

use serde_json::{Value, json};

use super::{AccessReason, AccessRequest, confirmed_program, program_fields, proven, well_formed};

const STATEMENTS: &str = "spiffe://o1/platformd/statements";

fn request(fields: &Value) -> Result<AccessRequest, serde_json::Error> {
    let mut body = json!({
        "kind": "token",
        "compute_id": "w/c",
        "verb": "RUN",
        "session_id": "s",
        "subject": { "name": "p" },
    });
    if let (Some(body), Some(fields)) = (body.as_object_mut(), fields.as_object()) {
        body.extend(fields.clone());
    }
    serde_json::from_value(body)
}

#[test]
fn a_reason_is_counted_under_the_word_the_answer_gives() -> Result<(), serde_json::Error> {
    for reason in [
        AccessReason::NoRun,
        AccessReason::UnknownSubject,
        AccessReason::TokenNotLive,
        AccessReason::ActorMismatch,
        AccessReason::ProgramNotAllowed,
    ] {
        assert_eq!(serde_json::to_value(reason)?, reason.as_str());
    }
    Ok(())
}

#[test]
fn a_subject_is_proven_by_a_platform_token_or_by_the_statements_certificate_only()
-> Result<(), serde_json::Error> {
    let subject = |method: &str| json!({ "name": "p", "method": method });
    for (fields, trusted, want) in [
        (json!({ "subject": subject("oidc") }), None, true),
        (
            json!({ "subject": subject("oidc"), "delegated_by": STATEMENTS }),
            Some(STATEMENTS),
            false,
        ),
        (
            json!({ "subject": subject("mtls"), "delegated_by": STATEMENTS }),
            Some(STATEMENTS),
            true,
        ),
        (
            json!({ "subject": subject("mtls"), "delegated_by": STATEMENTS }),
            None,
            false,
        ),
        (
            json!({ "subject": subject("mtls"), "delegated_by": "spiffe://o2/platformd/statements" }),
            Some(STATEMENTS),
            false,
        ),
        (
            json!({ "subject": subject("mtls") }),
            Some(STATEMENTS),
            false,
        ),
        (json!({ "subject": subject("mtls") }), None, false),
        (json!({ "subject": subject("OIDC") }), None, false),
        (json!({ "subject": subject("basic") }), None, false),
        (json!({}), None, false),
        (
            json!({ "delegated_by": STATEMENTS }),
            Some(STATEMENTS),
            false,
        ),
    ] {
        assert_eq!(proven(&request(&fields)?, trusted), want, "{fields}");
    }
    Ok(())
}

#[test]
fn the_program_fields_go_with_the_kind_program_and_only_with_it() -> Result<(), serde_json::Error> {
    let program = json!({ "name": confirmed_program(), "sha256": "ab" });
    assert_eq!(program["name"], "krishiv-dataplane/platform-mcp");
    let whole = json!({ "kind": "program", "actor": "c", "jti": "j", "program": program });
    let read = request(&whole)?;
    let fields = program_fields(&read).ok().flatten();
    assert_eq!(fields, Some(("c", "j", "krishiv-dataplane/platform-mcp")));
    assert!(matches!(program_fields(&request(&json!({}))?), Ok(None)));

    for absent in ["actor", "jti", "program"] {
        let mut partial = whole.clone();
        partial[absent] = Value::Null;
        assert!(program_fields(&request(&partial)?).is_err(), "no {absent}");
        let alone = json!({ absent: whole[absent] });
        assert!(
            program_fields(&request(&alone)?).is_err(),
            "{absent} with the kind token"
        );
    }
    let mut delegated = whole;
    delegated["delegated_by"] = json!(STATEMENTS);
    assert!(program_fields(&request(&delegated)?).is_err());
    Ok(())
}

#[test]
fn what_a_record_keeps_is_an_id_or_a_fingerprint() -> Result<(), serde_json::Error> {
    let with = |session: &str, jti: &str, sha256: &str| {
        request(&json!({
            "kind": "program",
            "session_id": session,
            "actor": "c",
            "jti": jti,
            "program": { "name": confirmed_program(), "sha256": sha256 },
        }))
    };
    let (hex, long) = ("aB3".repeat(21) + "0", "é".repeat(256));
    assert!(well_formed(&request(&json!({}))?).is_ok(), "no program");
    assert!(well_formed(&with(&long, &long, &hex)?).is_ok());
    let over = format!("{long}x");
    for (session, jti, sha256) in [
        ("", "j", hex.as_str()),
        (&over, "j", &hex),
        ("s\n", "j", &hex),
        ("s", "", &hex),
        ("s", &over, &hex),
        ("s", "j\0", &hex),
        ("s", "j", ""),
        ("s", "j", &hex[1..]),
        ("s", "j", &format!("{hex}0")),
        ("s", "j", &format!("g{}", &hex[1..])),
    ] {
        assert!(
            well_formed(&with(session, jti, sha256)?).is_err(),
            "{session:?} {jti:?} {sha256:?}"
        );
    }
    Ok(())
}
