// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! OpenAPI schemas of request fields whose rules the routes check by hand, so the published document states them.
//!
//! Each schema is at least as strict as its check: a value it admits is never refused for its form (the release's
//! API scan sends such values and fails on a `400`). Where a rule cannot be written exactly (a name is trimmed and
//! put in NFC first; an address and a password are limited in bytes), the schema admits a subset: no surrounding
//! space, and a length that fits the byte limit even in four-byte characters.

use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{Object, Schema};

use crate::credential::password::{MAX_PASSWORD_BYTES, MIN_PASSWORD_CHARS};
use crate::device::CLIENT_NAME_CHARS;
use crate::setup::{MAX_EMAIL_BYTES, MAX_NAME_CHARS};

/// A name as `setup::valid_name` and `device::client_name` read it: space (Unicode `White_Space`, what `str::trim`
/// removes) may surround it; inside, no control character (`char::is_control`: C0, DEL and C1); at least one
/// character that is neither. Written with explicit classes, not `\s`, whose set differs between regex engines.
const NAME: &str = concat!(
    "^[\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000]*",
    "[^\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000\\x00-\\x1F\\x7F-\\x9F]",
    "(?:[^\\x00-\\x1F\\x7F-\\x9F]*",
    "[^\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000\\x00-\\x1F\\x7F-\\x9F])?",
    "[\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000]*$",
);

/// An address as `setup::checked_email` takes it: no space or control character, an `@` that is neither first nor
/// last (the first `@` is the one checked, so the part before it has none). Surrounding space, which the check
/// trims, is not admitted: a subset.
const EMAIL: &str = concat!(
    "^[^@\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000\\x00-\\x1F\\x7F-\\x9F]+",
    "@[^\\t\\n\\x0B\\x0C\\r \\x85\\xA0\\u1680\\u2000-\\u200A\\u2028\\u2029\\u202F\\u205F\\u3000\\x00-\\x1F\\x7F-\\x9F]+$",
);

/// A person's or an organization's name (`setup::valid_name`).
#[must_use]
pub fn person_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "1 to 255 characters, no control character.",
        "minLength": 1,
        "maxLength": MAX_NAME_CHARS,
        "pattern": NAME,
    }))
}

/// An organization's name where it may be absent (setup by a recover link).
#[must_use]
pub fn optional_person_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": ["string", "null"],
        "description": "1 to 255 characters, no control character.",
        "minLength": 1,
        "maxLength": MAX_NAME_CHARS,
        "pattern": NAME,
    }))
}

/// A person's address (`setup::checked_email`).
#[must_use]
pub fn email() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "An address: one `@` with text on both sides, no space; at most 254 bytes.",
        "maxLength": MAX_EMAIL_BYTES / 4,
        "pattern": EMAIL,
    }))
}

/// A password a person chooses (`password::check_new`).
#[must_use]
pub fn new_password() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "format": "password",
        "description": "At least 8 characters, at most 1,024 bytes.",
        "minLength": MIN_PASSWORD_CHARS,
        "maxLength": MAX_PASSWORD_BYTES / 4,
    }))
}

/// The name a CLI gives itself on a device sign-in (`device::client_name`).
#[must_use]
pub fn client_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "The client's name, shown on the device page: 1 to 200 characters, no control character.",
        "minLength": 1,
        "maxLength": CLIENT_NAME_CHARS,
        "pattern": NAME,
    }))
}

fn read(value: serde_json::Value) -> RefOr<Schema> {
    // Every value above is a fixed, valid schema; the test below proves each one reads.
    serde_json::from_value(value).unwrap_or_else(|_| RefOr::T(Schema::Object(Object::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_reads() {
        for schema in [
            person_name(),
            optional_person_name(),
            email(),
            new_password(),
            client_name(),
        ] {
            let text = serde_json::to_string(&schema).unwrap_or_default();
            assert!(text.contains("description"), "{text}");
        }
    }

    /// The values the patterns admit pass the checks they describe.
    #[test]
    fn admitted_values_pass_the_checks() {
        for name in ["a", "Asha Rao", "x y", "名前"] {
            assert!(crate::setup::valid_name("name", name).is_ok(), "{name}");
            assert!(crate::device::client_name(name).is_some(), "{name}");
        }
        for name in ["", " ", "a\u{7}b", "a\u{85}b"] {
            assert!(crate::setup::valid_name("name", name).is_err(), "{name:?}");
        }
    }
}
