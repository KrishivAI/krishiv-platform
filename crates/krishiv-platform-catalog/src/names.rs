// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Names of the catalog: case-insensitive, case-preserving, NFC.
//!
//! Every named row stores `name` (as written, in NFC) and `name_key` = `nfc(fold(nfc(name)))`; uniqueness is an index
//! on the key, never Postgres `lower()` (which follows the database collation). [`fold`] is the engine's fold, Rust's
//! full Unicode [`str::to_lowercase`] (`krishiv-plan` `analyzer/bind.rs` `fold`). The engine does not export it as
//! one shared function yet (engine need EN-C9), so it is written here once, and moves to EN-C9's function when that
//! exists; the property test of `catalog.md` compares the two then.
//!
//! The NFC after the fold: for 23 letters (`ΐ` U+0390, `ǰ` U+01F0, polytonic Greek) the lower case is one code
//! point and the upper case is not, and `fold` of the capital gives the decomposed form; without the second NFC a
//! name in capitals would get another key than the same name in lower case. For every single code point the second
//! NFC changes nothing.
//!
//! The fold can change without a code change: `to_lowercase` follows the Unicode tables of the toolchain, and NFC
//! those of `unicode-normalization`. So the key carries [`FOLD_VERSION`]; a test pins a digest of both over every
//! code point and the two crates' Unicode versions, and a bump that changes either fails it and needs a new version
//! and a migration that recomputes every `name_key` (failing on a new collision). The digest alone cannot see
//! everything a table bump changes (a sequence's NFC reads its neighbours' combining classes; the final sigma reads
//! whether its neighbours are letters), which is why the versions are pinned too. A name holds only assigned,
//! non-private code points ([`Name::new`]), so by Unicode's stability rules a later version cannot change the
//! NFC of a stored name; the fold's context rules are the reason a table bump is still always a decision. The two
//! tables differ today (the toolchain's fold is Unicode 17, the NFC tables 18): a code point new in 18 is assigned
//! but uncased, so a toolchain on 18 may give it a lower case and two stored names one key, which is why the
//! recompute migration fails on a collision rather than merging. The
//! database stores the version its keys were made with; [`check_fold_version`](crate::check_fold_version) compares it at start.

use unicode_normalization::UnicodeNormalization;

/// The version of [`name_key`]: of the fold and the NFC tables together. Stored by the catalog's migration as the install setting
/// `catalog.fold_version`; [`check_fold_version`](crate::check_fold_version) refuses a database of another version, and `platformd` will
/// call it at start when it composes the catalog module (CT-T3a, `CAT-B2`, the first route of the catalog).
pub const FOLD_VERSION: u32 = 1;

/// The install setting that holds the fold version of the stored keys.
pub const FOLD_VERSION_SETTING: &str = "catalog.fold_version";

/// Longest name, in characters (Unicode scalar values) of its NFC form.
pub const MAX_NAME_CHARS: usize = 255;

/// Catalog names no one may create or rename to: the four defaults' and the two aliases. Compared by key.
pub const RESERVED_CATALOG_NAMES: [&str; 5] = ["system", "users", "admin", "workspace", "me"];

/// A catalog name may not start with this (compared by key): the names of catalogs shared in.
pub const RESERVED_CATALOG_PREFIX: &str = "share:";

/// The schema name reserved in every catalog (compared by key).
pub const RESERVED_SCHEMA_NAME: &str = "information_schema";

/// No catalog, schema or object name may start with this (the hidden volumes and `__workspace` use it).
pub const RESERVED_PREFIX: &str = "__";

/// The name's form in NFC (before the fold).
#[must_use]
pub fn nfc(name: &str) -> String {
    name.nfc().collect()
}

/// The engine's fold: full Unicode lower case, whatever the quoting.
#[must_use]
pub fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// The key every uniqueness index and lookup compares: `nfc(fold(nfc(name)))` (the module doc says why the
/// second NFC).
#[must_use]
pub fn name_key(name: &str) -> String {
    key_of_nfc(&nfc(name))
}

fn key_of_nfc(name: &str) -> String {
    nfc(&fold(name))
}

/// Whether a code point may be in a name: not U+0000 (Postgres refuses it in `text`), and assigned and not
/// private use in the pinned Unicode version, so the stored key cannot change under a later version's NFC.
fn allowed_char(c: char) -> bool {
    c != '\0' && unicode_normalization::char::is_public_assigned(c)
}

/// What a name names, for the reserved-name rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameLevel {
    /// A catalog (also the check a workspace's create and rename call, since its default catalog takes its name).
    Catalog,
    /// A schema.
    Schema,
    /// An object of a schema: a table, a view, a function, a volume and every other kind of `objects`.
    Object,
}

/// Why a name cannot be created or renamed to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// The name is empty.
    #[error("a name has 1 to 255 characters; this one is empty")]
    Empty,
    /// The name is longer than [`MAX_NAME_CHARS`] characters in NFC.
    #[error("a name has 1 to 255 characters; this one has {chars}")]
    TooLong {
        /// Its length in characters, in NFC.
        chars: usize,
    },
    /// The name holds U+0000, a code point Unicode has not assigned, or a private-use one.
    #[error(
        "a name holds no U+0000, no unassigned and no private-use code point; this one holds U+{code:04X}"
    )]
    BadChar {
        /// The first such code point.
        code: u32,
    },
    /// The name has the form of an id, `<prefix>_<26 characters>`.
    #[error("a name never has the form of an id (`<prefix>_<26 characters>`)")]
    IdShaped,
    /// The name is reserved at this level: answered with `KRISHIV_NAME_RESERVED`.
    #[error("the name `{name}` is reserved")]
    Reserved {
        /// The name as given.
        name: String,
    },
}

impl NameError {
    /// The platform error class of the refusal, where it has one of its own; the others are the API's
    /// plain `invalid_request`.
    #[must_use]
    pub fn error_class(&self) -> Option<&'static str> {
        match self {
            Self::Reserved { .. } => Some("KRISHIV_NAME_RESERVED"),
            Self::Empty | Self::TooLong { .. } | Self::BadChar { .. } | Self::IdShaped => None,
        }
    }
}

/// A name ready to store: the NFC form shown as written, and its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// The name in NFC, case kept (`name`).
    pub name: String,
    /// `nfc(fold(nfc(name)))` (`name_key`).
    pub key: String,
}

impl Name {
    /// The name and key for a lookup. No rule of [`Name::new`] is checked, since a lookup of a name that cannot
    /// exist finds nothing (a reserved name's lookup is `404`), and `system` and the other defaults are looked up by
    /// name. `None` when the name holds a code point no stored name can hold (U+0000, unassigned, private use): the
    /// caller answers "no such name" (`404`) without asking the store, which would refuse U+0000.
    #[must_use]
    pub fn lookup(name: &str) -> Option<Self> {
        if !name.chars().all(allowed_char) {
            return None;
        }
        Some(Self::of(name))
    }

    fn of(name: &str) -> Self {
        let name = nfc(name);
        let key = key_of_nfc(&name);
        Self { name, key }
    }

    /// The name and key for a create or a rename at `level`: the one check every surface reaches (our API, the
    /// Iceberg REST surface and so SQL).
    ///
    /// # Errors
    /// [`NameError`] when the name is empty, too long, holds a code point no name may hold, is shaped like an id
    /// or is reserved at `level`.
    pub fn new(level: NameLevel, name: &str) -> Result<Self, NameError> {
        if let Some(bad) = name.chars().find(|c| !allowed_char(*c)) {
            return Err(NameError::BadChar {
                code: u32::from(bad),
            });
        }
        let found = Self::of(name);
        let chars = found.name.chars().count();
        if chars == 0 {
            return Err(NameError::Empty);
        }
        if chars > MAX_NAME_CHARS {
            return Err(NameError::TooLong { chars });
        }
        if is_reserved(level, &found.key) {
            return Err(NameError::Reserved {
                name: name.to_owned(),
            });
        }
        if is_id_shaped(&found.key) {
            return Err(NameError::IdShaped);
        }
        Ok(found)
    }
}

/// Whether a catalog name is reserved (`reserved_catalog_name`): the check the workspace create and rename call,
/// because a workspace's default catalog takes its name. The 90 days an old workspace name is held are the
/// store's part of the check (`workspace_old_names`), not this function's.
#[must_use]
pub fn reserved_catalog_name(name: &str) -> bool {
    is_reserved(NameLevel::Catalog, &name_key(name))
}

fn is_reserved(level: NameLevel, key: &str) -> bool {
    // `.` and `..` at every level: URL parsers drop them as dot segments, so a REST path could not name
    // them. `__` at every level.
    if key == "." || key == ".." || key.starts_with(RESERVED_PREFIX) {
        return true;
    }
    match level {
        NameLevel::Catalog => {
            RESERVED_CATALOG_NAMES.contains(&key) || key.starts_with(RESERVED_CATALOG_PREFIX)
        }
        NameLevel::Schema => key == RESERVED_SCHEMA_NAME,
        NameLevel::Object => false,
    }
}

/// `<prefix>_<26 characters of the id alphabet>` with a prefix of ASCII lower-case letters and digits that starts
/// with a letter (any prefix: a name must not read as an id of a kind added later either). The key is lower case
/// already, so `TBL_...` is caught too.
fn is_id_shaped(key: &str) -> bool {
    const BODY_LEN: usize = 26;
    let Some((prefix, body)) = key.split_once('_') else {
        return false;
    };
    let mut prefix_chars = prefix.bytes();
    prefix_chars.next().is_some_and(|b| b.is_ascii_lowercase())
        && prefix_chars.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && body.len() == BODY_LEN
        && body
            .bytes()
            .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
}

#[cfg(test)]
mod tests {
    //! Tests of `names.rs` (row "Names" and row "Reserved names", the parts that need no store).

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use std::fmt::Write as _;

    use sha2::{Digest, Sha256};

    use super::*;

    /// The Unicode versions of the two tables [`FOLD_VERSION`] 1 was made with: `to_lowercase`'s (the toolchain's)
    /// and NFC's (`unicode-normalization`'s). A bump of either is a decision even when the digest stays: see the
    /// module doc.
    const UNICODE_VERSIONS_V1: [(u8, u8, u8); 2] = [(17, 0, 0), (18, 0, 0)];

    /// The digest of [`FOLD_VERSION`] 1: SHA-256 over every Unicode scalar value, each as its 4 little-endian bytes,
    /// then its NFC form, `0x00`, its fold, `0xff`. A toolchain or `unicode-normalization` bump that changes a
    /// single answer changes it: then raise `FOLD_VERSION`, write the migration that recomputes every `name_key`, and
    /// pin the new digest here (rustc 1.99.1, unicode-normalization 0.1.26).
    const FOLD_DIGEST_V1: &str = "adc7802cbdfc59103d6b51da2cffe872255428bd68320011a7c89b866313a744";

    fn fold_digest() -> String {
        let mut hash = Sha256::new();
        for c in (0..=0x10_FFFF_u32).filter_map(char::from_u32) {
            let one = c.to_string();
            hash.update(u32::from(c).to_le_bytes());
            hash.update(nfc(&one).as_bytes());
            hash.update([0x00]);
            hash.update(fold(&one).as_bytes());
            hash.update([0xff]);
        }
        hash.finalize().iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
    }

    #[test]
    fn the_fold_digest_is_pinned_to_the_fold_version() {
        assert_eq!(FOLD_VERSION, 1, "a new version pins its own digest below");
        assert_eq!(fold_digest(), FOLD_DIGEST_V1);
        assert_eq!(
            [
                char::UNICODE_VERSION,
                unicode_normalization::UNICODE_VERSION
            ],
            UNICODE_VERSIONS_V1
        );
    }

    #[test]
    fn a_name_in_capitals_has_the_key_of_its_lower_case() {
        // `ΐ` U+0390 is one code point; its capital `Ϊ́` is two, and their fold is the decomposed `ΐ`.
        assert_eq!(name_key("ταΐζω"), name_key("ΤΑΪ́ΖΩ"));
        assert_eq!(name_key("\u{1f0}"), name_key("J\u{30c}"));
        // The second NFC changes no single code point's key.
        for c in (0..=0x10_FFFF_u32).filter_map(char::from_u32) {
            let one = c.to_string();
            assert_eq!(name_key(&one), fold(&nfc(&one)), "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn nul_unassigned_and_private_use_code_points_are_refused() {
        for (name, code) in [
            ("a\0b", 0),
            ("x\u{378}", 0x378),
            ("\u{e000}", 0xe000),
            ("\u{10ffff}", 0x10_ffff),
        ] {
            assert_eq!(
                Name::new(NameLevel::Object, name),
                Err(NameError::BadChar { code }),
                "{name:?}"
            );
            assert_eq!(
                Name::new(NameLevel::Object, name)
                    .unwrap_err()
                    .error_class(),
                None
            );
            assert_eq!(Name::lookup(name), None, "{name:?}");
        }
    }

    #[test]
    fn case_is_folded_and_kept() {
        let keys: Vec<_> = ["Orders", "orders", "ORDERS"]
            .iter()
            .map(|n| name_key(n))
            .collect();
        assert!(keys.iter().all(|k| k == "orders"));
        assert_eq!(
            Name::new(NameLevel::Object, "Orders").unwrap().name,
            "Orders"
        );
    }

    #[test]
    fn composed_and_decomposed_are_one_name_stored_in_nfc() {
        let composed = "na\u{ef}ve";
        let decomposed = "nai\u{308}ve";
        assert_eq!(name_key(composed), name_key(decomposed));
        assert_eq!(
            Name::new(NameLevel::Object, decomposed).unwrap().name,
            composed
        );
    }

    #[test]
    fn the_fold_is_full_unicode_lower_case() {
        // Rust's `to_lowercase`: a final sigma in a word, `İ` to `i` and a combining dot, `ß` kept, Greek and Cyrillic
        // folded, none of it ASCII-only.
        assert_eq!(name_key("ΟΔΟΣ"), "οδος");
        assert_eq!(name_key("Σ"), "σ");
        assert_eq!(name_key("İ"), "i\u{307}");
        assert_eq!(name_key("Straße"), "straße");
        assert_ne!(name_key("STRASSE"), name_key("Straße"));
        assert_eq!(name_key("ЗАКАЗЫ"), "заказы");
    }

    #[test]
    fn length_is_counted_in_nfc_characters() {
        assert_eq!(Name::new(NameLevel::Object, ""), Err(NameError::Empty));
        assert!(Name::new(NameLevel::Object, &"a".repeat(255)).is_ok());
        assert_eq!(
            Name::new(NameLevel::Object, &"a".repeat(256)),
            Err(NameError::TooLong { chars: 256 })
        );
        // 255 decomposed `é` are 510 code points as written and 255 characters in NFC.
        assert!(Name::new(NameLevel::Object, &"e\u{301}".repeat(255)).is_ok());
        assert_eq!(
            Name::new(NameLevel::Object, &"ä".repeat(256)),
            Err(NameError::TooLong { chars: 256 })
        );
    }

    #[test]
    fn reserved_names_at_every_level() {
        for level in [NameLevel::Catalog, NameLevel::Schema, NameLevel::Object] {
            for name in [".", "..", "__x", "__", "__Workspace", "__models"] {
                let refused = Name::new(level, name).unwrap_err();
                assert_eq!(
                    refused.error_class(),
                    Some("KRISHIV_NAME_RESERVED"),
                    "{level:?} {name}"
                );
            }
            // Only the whole value counts, and one `_` is not the prefix.
            for name in ["...", "a..b", "_x", "x__", ".hidden"] {
                assert!(Name::new(level, name).is_ok(), "{level:?} {name}");
            }
        }
    }

    #[test]
    fn reserved_catalog_names_compare_by_key() {
        for name in [
            "system",
            "SYSTEM",
            "Users",
            "admin",
            "workspace",
            "Me",
            "share:acme",
            "SHARE:x",
        ] {
            assert!(reserved_catalog_name(name), "{name}");
            assert!(matches!(
                Name::new(NameLevel::Catalog, name),
                Err(NameError::Reserved { .. })
            ));
            // Not reserved for a schema or an object, apart from the rules of every level.
            assert!(Name::new(NameLevel::Schema, name).is_ok(), "{name}");
            assert!(Name::new(NameLevel::Object, name).is_ok(), "{name}");
        }
        for name in ["systems", "my", "share", "acme"] {
            assert!(!reserved_catalog_name(name), "{name}");
        }
    }

    #[test]
    fn information_schema_is_reserved_for_a_schema_only() {
        for name in ["information_schema", "INFORMATION_SCHEMA"] {
            assert!(matches!(
                Name::new(NameLevel::Schema, name),
                Err(NameError::Reserved { .. })
            ));
            assert!(Name::new(NameLevel::Catalog, name).is_ok());
            assert!(Name::new(NameLevel::Object, name).is_ok());
        }
    }

    #[test]
    fn a_name_never_has_the_form_of_an_id() {
        let body = "01h0000000000000000000000z";
        assert_eq!(body.len(), 26);
        for name in [
            format!("tbl_{body}"),
            format!("TBL_{body}"),
            format!("x9_{body}"),
        ] {
            assert_eq!(
                Name::new(NameLevel::Object, &name),
                Err(NameError::IdShaped),
                "{name}"
            );
            assert_eq!(
                Name::new(NameLevel::Object, &name)
                    .unwrap_err()
                    .error_class(),
                None
            );
        }
        // One character short or long, a letter outside the alphabet (`u`), a prefix starting with a digit, or two
        // `_`: names.
        for name in [
            format!("tbl_{}", &body[..25]),
            format!("tbl_{body}0"),
            format!("tbl_{}u", &body[..25]),
            format!("9t_{body}"),
            format!("tbl__{body}"),
            format!("_{body}"),
        ] {
            assert!(Name::new(NameLevel::Object, &name).is_ok(), "{name}");
        }
    }

    #[test]
    fn a_lookup_checks_no_rule() {
        let found = Name::lookup("SYSTEM").unwrap();
        assert_eq!(
            (found.name.as_str(), found.key.as_str()),
            ("SYSTEM", "system")
        );
        assert_eq!(Name::lookup("..").unwrap().key, "..");
    }
}
