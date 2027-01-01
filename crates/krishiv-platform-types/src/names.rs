// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The key a name is unique by (`tenancy.md` section 2 rule 3; `catalog.md` section 3.2): case-insensitive,
//! case-preserving, NFC. A row stores `name` as written (in NFC) and `name_key` = `nfc(fold(nfc(name)))`, and
//! uniqueness is an index on the key, never Postgres `lower()` (which follows the database collation).
//!
//! [`fold`] is the engine's fold, Rust's full Unicode [`str::to_lowercase`] (`krishiv-plan` `analyzer/bind.rs`
//! `fold`), written here once until the engine exports it as one shared function (EN-C9). The NFC after the fold:
//! for 23 letters (`ΐ` U+0390, `ǰ` U+01F0, polytonic Greek) the lower case is one code point and the upper case is
//! not, so without it a name in capitals would get another key than the same name in lower case.
//!
//! [`email_key`] is the same key for an e-mail address (the one-address rule).
//!
//! Every module that stores a `name_key` (identity, tenancy, the catalog) calls [`name_key`]: one definition, so
//! an organization, a workspace and a catalog object compare names the same way.
//!
//! [`resource_name_key`] is the check of a resource's name (`tenancy.md` section 3 rules 1, 2 and 6): the names of
//! workspaces, teams, service principals, computes, jobs, pipelines, connections and webhooks. People's names
//! and the names of SQL objects have rules of their own.

use unicode_normalization::UnicodeNormalization;

use crate::{ApiError, FieldProblem, has_id_form};

/// The longest name of a resource, in characters (all of them ASCII).
pub const MAX_RESOURCE_NAME: usize = 63;

/// The names no resource takes (`tenancy.md` section 3 rule 6), as keys. The setup link makes the workspace
/// `default` itself; the API never does.
pub const RESERVED_NAMES: [&str; 5] = ["system", "admin", "users", "default", "krishiv"];

/// The error class of a reserved name.
pub const NAME_RESERVED: &str = "KRISHIV_NAME_RESERVED";

/// Why [`resource_name_key`] refused a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResourceNameError {
    /// Rule 1: the length, the characters or the first character.
    #[error("1 to 63 ASCII letters, digits, `-` and `_`, beginning with a letter")]
    Malformed,
    /// Rule 2: the name reads as an id.
    #[error("has the form of an id (letters, `_`, then 26 id characters)")]
    IdForm,
    /// Rule 6: the name is on a reserved list.
    #[error("is reserved")]
    Reserved,
}

impl ResourceNameError {
    /// The refusal as the API answers it: `400 invalid_request` with the problem on `field`, and the class
    /// [`NAME_RESERVED`] for a reserved name. `what` is the resource in the message ("workspace").
    #[must_use]
    pub fn into_api_error(self, what: &str, field: &str, name: &str) -> ApiError {
        let message = match self {
            Self::Reserved => format!("The name `{name}` is reserved."),
            Self::Malformed | Self::IdForm => format!("The name is not a valid {what} name."),
        };
        let error = ApiError::invalid_fields(
            message,
            vec![FieldProblem {
                field: field.to_owned(),
                problem: self.to_string(),
            }],
        );
        match self {
            Self::Reserved => error.with_class(NAME_RESERVED, None),
            Self::Malformed | Self::IdForm => error,
        }
    }
}

/// Checks the name of a resource and answers its key.
///
/// # Errors
/// [`ResourceNameError`]: the first rule the name breaks.
pub fn resource_name_key(name: &str) -> Result<String, ResourceNameError> {
    let bytes = name.as_bytes();
    let well_formed = (1..=MAX_RESOURCE_NAME).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_');
    if !well_formed {
        return Err(ResourceNameError::Malformed);
    }
    let key = name_key(name);
    if has_id_form(&key) {
        return Err(ResourceNameError::IdForm);
    }
    if RESERVED_NAMES.contains(&key.as_str()) {
        return Err(ResourceNameError::Reserved);
    }
    Ok(key)
}

/// Whether a code point may be in a stored name of the catalog: not U+0000 (Postgres refuses it in `text`), and
/// assigned and not private use in the pinned Unicode version, so the stored key cannot change under a later
/// version's NFC.
#[must_use]
pub fn in_names(c: char) -> bool {
    c != '\0' && unicode_normalization::char::is_public_assigned(c)
}

/// The name's form in NFC (on input and on every lookup, before the fold).
#[must_use]
pub fn nfc(name: &str) -> String {
    name.nfc().collect()
}

/// The engine's fold: full Unicode lower case.
#[must_use]
pub fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// The key every uniqueness index and lookup compares: `nfc(fold(nfc(name)))`.
#[must_use]
pub fn name_key(name: &str) -> String {
    key_of_nfc(&nfc(name))
}

/// [`name_key`] of a name that is in NFC already: it saves the first normalisation.
#[must_use]
pub fn key_of_nfc(name: &str) -> String {
    nfc(&fold(name))
}

/// The key the one-address rule compares (D 6): the address trimmed, then [`name_key`]. Every writer of
/// `principals.email_key` and every lookup by address calls it.
#[must_use]
pub fn email_key(email: &str) -> String {
    name_key(email.trim())
}

#[cfg(test)]
mod tests {
    use super::{
        NAME_RESERVED, RESERVED_NAMES, ResourceNameError, email_key, name_key, resource_name_key,
    };
    use crate::SupportId;

    #[test]
    fn an_address_has_one_key_whatever_its_case_composition_and_spaces() {
        assert_eq!(
            email_key(" \u{e9}@Example.com"),
            email_key("E\u{301}@EXAMPLE.COM ")
        );
        assert_eq!(email_key("asha@example.com"), "asha@example.com");
    }

    #[test]
    fn case_and_composition_give_one_key() {
        assert_eq!(name_key("Acme"), name_key("ACME"));
        // `é` composed (U+00E9) and decomposed (`e` U+0301).
        assert_eq!(name_key("Jos\u{e9}"), name_key("JOSE\u{301}"));
        // U+0390's capital folds to a decomposed sequence; the second NFC composes it again.
        assert_eq!(name_key("\u{390}"), name_key(&"\u{390}".to_uppercase()));
        assert_eq!(name_key("default"), "default");
    }

    #[test]
    fn a_resource_name_is_1_to_63_ascii_characters_with_a_letter_first() {
        for good in ["a", "Sales", "team-2", "x_y", &"a".repeat(63)] {
            assert_eq!(
                resource_name_key(good),
                Ok(good.to_ascii_lowercase()),
                "{good}"
            );
        }
        for bad in [
            "",
            "2a",
            "-a",
            "_a",
            "a b",
            "a:b",
            "a/b",
            "\u{e9}",
            // The Kelvin sign: its lower case is an ASCII `k`.
            "\u{212a}rishiv",
            "ab.c",
            "ab\n",
            &"a".repeat(64),
        ] {
            assert_eq!(
                resource_name_key(bad),
                Err(ResourceNameError::Malformed),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_resource_name_never_has_the_form_of_an_id() {
        let body = "0123456789abcdefghjkmnpqrs";
        for bad in [
            format!("ws_{body}"),
            format!("zz_{body}"),
            format!("WS_{}", body.to_uppercase()),
        ] {
            assert_eq!(
                resource_name_key(&bad),
                Err(ResourceNameError::IdForm),
                "{bad}"
            );
        }
        // One character short, or a character outside the alphabet (`i`), is a name.
        assert!(resource_name_key(&format!("ws_{}", &body[1..])).is_ok());
        assert!(resource_name_key("ws_0123456789abcdefghjkmnpqri").is_ok());
    }

    #[test]
    fn the_reserved_names_are_refused_in_any_case_with_their_class() {
        assert_eq!(
            RESERVED_NAMES,
            ["system", "admin", "users", "default", "krishiv"]
        );
        for reserved in RESERVED_NAMES {
            assert_eq!(name_key(reserved), reserved, "the list holds keys");
            for name in [reserved.to_owned(), reserved.to_uppercase()] {
                assert_eq!(
                    resource_name_key(&name),
                    Err(ResourceNameError::Reserved),
                    "{name}"
                );
            }
        }
        assert!(resource_name_key("systems").is_ok());

        let class = |error: ResourceNameError| {
            let envelope = error
                .into_api_error("team", "name", "System")
                .into_envelope(SupportId::from_bytes([1; 16]).ok()?);
            serde_json::to_value(envelope).ok()?["error"]["class"]
                .as_str()
                .map(str::to_owned)
        };
        assert_eq!(
            class(ResourceNameError::Reserved).as_deref(),
            Some(NAME_RESERVED)
        );
        assert_eq!(class(ResourceNameError::Malformed), None);
        assert_eq!(class(ResourceNameError::IdForm), None);
    }
}
