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
use crate::time_zone_names::TIME_ZONE_NAMES;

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

/// The characters an organization's name may hold inside (`krishiv_platform_tenancy::org::org_name`: no control
/// character, Cc, and no format character, Cf), as code point ranges of the Basic Multilingual Plane only. A JSON
/// Schema pattern is ECMA-262 and the release's API scan reads it with Python's `re`: the two share no escape for a
/// character past U+FFFF, so the pattern admits none (a subset: the check itself takes them).
pub const ORG_NAME_INSIDE: &[(char, char)] = &[
    ('\u{20}', '\u{7E}'),
    ('\u{A0}', '\u{AC}'),
    ('\u{AE}', '\u{5FF}'),
    ('\u{606}', '\u{61B}'),
    ('\u{61D}', '\u{6DC}'),
    ('\u{6DE}', '\u{70E}'),
    ('\u{710}', '\u{88F}'),
    ('\u{892}', '\u{8E1}'),
    ('\u{8E3}', '\u{180D}'),
    ('\u{180F}', '\u{200A}'),
    ('\u{2010}', '\u{2029}'),
    ('\u{202F}', '\u{205F}'),
    ('\u{2065}', '\u{2065}'),
    ('\u{2070}', '\u{D7FF}'),
    ('\u{E000}', '\u{FEFE}'),
    ('\u{FF00}', '\u{FFF8}'),
    ('\u{FFFC}', '\u{FFFD}'),
];

/// [`ORG_NAME_INSIDE`] without white space (what `str::trim` removes): the first and the last character. The check
/// trims surrounding space; the pattern admits none (a subset).
pub const ORG_NAME_EDGE: &[(char, char)] = &[
    ('\u{21}', '\u{7E}'),
    ('\u{A1}', '\u{AC}'),
    ('\u{AE}', '\u{5FF}'),
    ('\u{606}', '\u{61B}'),
    ('\u{61D}', '\u{6DC}'),
    ('\u{6DE}', '\u{70E}'),
    ('\u{710}', '\u{88F}'),
    ('\u{892}', '\u{8E1}'),
    ('\u{8E3}', '\u{167F}'),
    ('\u{1681}', '\u{180D}'),
    ('\u{180F}', '\u{1FFF}'),
    ('\u{2010}', '\u{2027}'),
    ('\u{2030}', '\u{205E}'),
    ('\u{2065}', '\u{2065}'),
    ('\u{2070}', '\u{2FFF}'),
    ('\u{3001}', '\u{D7FF}'),
    ('\u{E000}', '\u{FEFE}'),
    ('\u{FF00}', '\u{FFF8}'),
    ('\u{FFFC}', '\u{FFFD}'),
];

/// The longest organization name, in characters (`krishiv_platform_tenancy::org::MAX_NAME_CHARS` checks against it).
pub const MAX_ORG_NAME_CHARS: usize = 100;

/// A regex class of `ranges`, every code point as `\uXXXX` (all are in the Basic Multilingual Plane).
fn class(ranges: &[(char, char)]) -> String {
    let code = |c: char| format!("\\u{:04X}", u32::from(c));
    let inner: String = ranges
        .iter()
        .map(|&(a, b)| {
            if a == b {
                code(a)
            } else {
                format!("{}-{}", code(a), code(b))
            }
        })
        .collect();
    format!("[{inner}]")
}

/// The pattern of an organization's name: an edge character, then optionally inside characters and an edge one.
#[must_use]
pub fn org_name_pattern() -> String {
    let (edge, inside) = (class(ORG_NAME_EDGE), class(ORG_NAME_INSIDE));
    format!("^{edge}(?:{inside}*{edge})?$")
}

/// An organization's new name (`PATCH /api/v1/org`).
#[must_use]
pub fn org_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "The organization's name: 1 to 100 characters after surrounding space is dropped, no control or \
            format characters.",
        "minLength": 1,
        "maxLength": MAX_ORG_NAME_CHARS,
        "pattern": org_name_pattern(),
    }))
}

/// A person's new name (`PATCH /api/v1/me`, `setup::valid_name`).
#[must_use]
pub fn me_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "A person's new name: 1 to 255 characters after surrounding space is dropped, no control \
            character. A service principal's is `403 name_admin_only` (an admin renames it); `null` is `400`. The \
            address is the organization admin's to change, never the person's.",
        "minLength": 1,
        "maxLength": MAX_NAME_CHARS,
        "pattern": NAME,
    }))
}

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
        "description": "At least 8 characters, at most 1,024 bytes, not only spaces.",
        "minLength": MIN_PASSWORD_CHARS,
        "maxLength": MAX_PASSWORD_BYTES / 4,
    }))
}

/// The name a CLI or an MCP client gives itself at a sign-in (`device::client_name`).
#[must_use]
pub fn client_name() -> RefOr<Schema> {
    read(serde_json::json!({
        "type": "string",
        "description": "The client's name, shown on the page where the person allows it: 1 to 200 characters, no control character.",
        "minLength": 1,
        "maxLength": CLIENT_NAME_CHARS,
        "pattern": NAME,
    }))
}

/// A person's time zone in a patch (`PATCH /api/v1/me`, `profile::update`): a listed name or `null`. The check also
/// takes a name only the database knows, so the list is a subset (`time_zone_names`).
#[must_use]
pub fn me_time_zone() -> RefOr<Schema> {
    let mut names: Vec<serde_json::Value> = TIME_ZONE_NAMES.iter().map(|&n| n.into()).collect();
    names.push(serde_json::Value::Null);
    read(serde_json::json!({
        "type": ["string", "null"],
        "description": "The time zone: an IANA name, or `null` to follow the browser again. Every listed name is \
            taken; another name is taken when the server's database knows it, otherwise it is `400 time_zone`.",
        "enum": names,
    }))
}

/// The name of a team or a service principal (`krishiv_platform_types::names::resource_name_key`).
pub fn resource_name() -> RefOr<Schema> {
    name_but(&krishiv_platform_types::names::RESERVED_NAMES)
}

/// A resource's name in the form every resource has, not the form of an id and not one of `reserved`, in any case.
pub fn name_but(reserved: &[&str]) -> RefOr<Schema> {
    // A reserved name in any case: every letter as either case, so the schema needs no case-insensitive flag.
    let mut not: Vec<serde_json::Value> = reserved
        .iter()
        .map(|name| {
            let any_case: String = name
                .chars()
                .map(|c| format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()))
                .collect();
            serde_json::json!({"pattern": format!("^{any_case}$")})
        })
        .collect();
    // The form of an id, whatever the prefix: letters, `_`, then 26 characters of the id alphabet in either case.
    not.push(serde_json::json!({"pattern": "^[A-Za-z]+_[0-9a-hjkmnp-tv-zA-HJKMNP-TV-Z]{26}$"}));
    read(serde_json::json!({
        "description": "1 to 63 ASCII letters, digits, `-` and `_`, beginning with a letter; not the form of an id \
                        and not a reserved name.",
        "type": "string",
        "pattern": "^[A-Za-z][A-Za-z0-9_-]{0,62}$",
        // `not` under `krishiv-platform-http`'s `NOT_MARK`: utoipa's model drops a bare `not`, the document renames it.
        "x-krishiv-not": {"anyOf": not},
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
            org_name(),
            me_name(),
            me_time_zone(),
            resource_name(),
        ] {
            let text = serde_json::to_string(&schema).unwrap_or_default();
            assert!(text.contains("description"), "{text}");
        }
    }

    /// The edge set is the inside set without white space, and the pattern is built from both.
    #[test]
    fn org_name_classes_agree() {
        let within = |c: char, set: &[(char, char)]| set.iter().any(|&(a, b)| (a..=b).contains(&c));
        for c in ('\u{0}'..='\u{FFFF}').filter(|c| within(*c, ORG_NAME_INSIDE)) {
            assert_eq!(
                within(c, ORG_NAME_EDGE),
                !c.is_whitespace(),
                "{:04X}",
                u32::from(c)
            );
        }
        for c in ('\u{0}'..='\u{FFFF}').filter(|c| within(*c, ORG_NAME_EDGE)) {
            assert!(within(c, ORG_NAME_INSIDE), "{:04X}", u32::from(c));
        }
        let pattern = org_name_pattern();
        assert!(pattern.starts_with("^[\\u0021-\\u007E"), "{pattern}");
        assert!(pattern.contains("\\u2065\\u2070"), "{pattern}");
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
