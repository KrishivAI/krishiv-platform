// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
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

use unicode_normalization::UnicodeNormalization;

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
    nfc(&fold(&nfc(name)))
}

/// The key the one-address rule compares (D 6): the address trimmed, then [`name_key`]. Every writer of
/// `principals.email_key` and every lookup by address calls it.
#[must_use]
pub fn email_key(email: &str) -> String {
    name_key(email.trim())
}

#[cfg(test)]
mod tests {
    use super::{email_key, name_key};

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
}
