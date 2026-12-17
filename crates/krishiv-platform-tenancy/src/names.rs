// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's name (`tenancy.md` section 3): rule 1 (1 to 63 ASCII letters, digits, `-` and `_`, a letter
//! first), rule 2 (never the form of an id, whatever the prefix) and rule 6 (the reserved list). Checked on
//! create, rename and a restore with a `name`, before any row is written.
//!
//! For rule 1's ASCII names `name_key` is the ASCII lower case (rule 3: the shared fold gives the same for ASCII),
//! so this module needs no Unicode tables. The catalog's own list (`reserved_catalog_name`, rule 6's second check)
//! is not here yet: the catalog crate is a module crate, and the check reaches it through the api crate's catalog
//! trait once that exists; until then `workspace` and `me`, the two names of its list that rule 1 lets through,
//! are on [`RESERVED`] too.

use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem, has_id_form};

/// The longest name (rule 1).
pub const MAX_LEN: usize = 63;

/// Rule 6's list (lower case), with the catalog's `workspace` and `me` (module doc). `default` is made only by
/// the setup link, never through the API.
pub const RESERVED: &[&str] = &[
    "system",
    "admin",
    "users",
    "default",
    "krishiv",
    "workspace",
    "me",
];

/// The error class of a reserved name.
pub const NAME_RESERVED: &str = "KRISHIV_NAME_RESERVED";

/// Checks `name` for a workspace and answers its `name_key`.
///
/// # Errors
/// `400 invalid_request` with the field `name` for a name that breaks rule 1 or 2; with the class
/// [`NAME_RESERVED`] for a reserved one.
pub fn workspace_name_key(name: &str) -> Result<String, ApiError> {
    let bytes = name.as_bytes();
    let well_formed = (1..=MAX_LEN).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_');
    if !well_formed {
        return Err(invalid(
            "1 to 63 ASCII letters, digits, `-` and `_`, beginning with a letter",
        ));
    }
    let key = name.to_ascii_lowercase();
    if has_id_form(&key) {
        return Err(invalid(
            "has the form of an id (letters, `_`, then 26 id characters)",
        ));
    }
    if RESERVED.contains(&key.as_str()) {
        return Err(ApiError::invalid_fields(
            format!("The name `{name}` is reserved."),
            vec![FieldProblem {
                field: "name".to_owned(),
                problem: "is reserved".to_owned(),
            }],
        )
        .with_class(NAME_RESERVED, None));
    }
    Ok(key)
}

fn invalid(problem: &str) -> ApiError {
    let error = ApiError::invalid_fields(
        "The name is not a valid workspace name.",
        vec![FieldProblem {
            field: "name".to_owned(),
            problem: problem.to_owned(),
        }],
    );
    debug_assert_eq!(error.code(), ErrorCode::InvalidRequest);
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::SupportId;

    fn class(name: &str) -> Option<String> {
        workspace_name_key(name)
            .err()
            .and_then(|e| {
                serde_json::to_value(e.into_envelope(SupportId::from_bytes([1; 16]).ok()?)).ok()
            })
            .and_then(|v| v["error"]["class"].as_str().map(str::to_owned))
    }

    #[test]
    fn rule_1_ascii_letter_first_up_to_63() {
        for good in ["a", "Sales", "team-2", "x_y", &"a".repeat(63)] {
            assert!(workspace_name_key(good).is_ok(), "{good} refused");
        }
        for bad in [
            "",
            "2a",
            "-a",
            "_a",
            "a b",
            "a:b",
            "a/b",
            "é",
            "ab.c",
            &"a".repeat(64),
        ] {
            let error = workspace_name_key(bad).err();
            assert_eq!(
                error.map(|e| e.code()),
                Some(ErrorCode::InvalidRequest),
                "{bad}"
            );
            assert_eq!(class(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_key_is_the_ascii_lower_case() {
        assert_eq!(
            workspace_name_key("Sales-EU").ok().as_deref(),
            Some("sales-eu")
        );
    }

    #[test]
    fn rule_2_refuses_an_id_shape_whatever_the_prefix_or_case() {
        let body = "0123456789abcdefghjkmnpqrs";
        for bad in [
            format!("ws_{body}"),
            format!("zz_{body}"),
            format!("WS_{}", body.to_uppercase()),
        ] {
            assert!(workspace_name_key(&bad).is_err(), "{bad} passed");
        }
        // One character short, or a character outside the alphabet (`i`), is a name.
        assert!(workspace_name_key(&format!("ws_{}", &body[1..])).is_ok());
        assert!(workspace_name_key("ws_0123456789abcdefghjkmnpqri").is_ok());
    }

    #[test]
    fn rule_6_reserved_names_answer_the_class_in_any_case() {
        for name in [
            "System",
            "admin",
            "USERS",
            "default",
            "krishiv",
            "Workspace",
            "me",
        ] {
            assert_eq!(class(name).as_deref(), Some(NAME_RESERVED), "{name}");
        }
        assert_eq!(class("systems"), None);
    }

    /// The workspace name's schema (in the identity crate, which this crate builds on) leaves out these names.
    #[test]
    fn the_schema_leaves_out_the_reserved_names() {
        assert_eq!(
            krishiv_platform_identity::tenancy::RESERVED_WORKSPACE_NAMES,
            RESERVED
        );
    }
}
