// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Names on the source, as Postgres stores them, and how they are written into a statement.

use std::fmt;

/// Postgres cuts a longer name without an error, and would then mean another object.
const MAX_BYTES: usize = 63;

/// Why a name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// The name is empty.
    #[error("a name cannot be empty")]
    Empty,
    /// The name is longer than Postgres keeps.
    #[error("a name can have at most {MAX_BYTES} bytes")]
    TooLong,
    /// The name has a character that does not show, or that changes the order in which text shows. The admin reads
    /// the script before running it, so it must look like what it does.
    #[error("a name cannot have control or text-direction characters")]
    Hidden,
    /// Postgres reads the name in a `GRANT` as something other than one role, or keeps it for its own roles.
    #[error("a role cannot be public or start with pg_")]
    Reserved,
}

/// One name, exactly as the source stores it: `Orders` is not `orders`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct Identifier(String);

impl Identifier {
    /// Checks a name.
    ///
    /// # Errors
    /// [`NameError`] for an empty name, one over 63 bytes, or one with hidden characters.
    pub fn new(name: impl Into<String>) -> Result<Self, NameError> {
        let name = name.into();
        if name.is_empty() {
            return Err(NameError::Empty);
        }
        if name.len() > MAX_BYTES {
            return Err(NameError::TooLong);
        }
        if name.chars().any(hidden) {
            return Err(NameError::Hidden);
        }
        Ok(Self(name))
    }

    /// Checks the name of a role that a script grants to.
    ///
    /// # Errors
    /// [`NameError`] as for [`Identifier::new`], or [`NameError::Reserved`] for `public`, which means every role
    /// even in quotes, and for a `pg_` name.
    pub fn role(name: impl Into<String>) -> Result<Self, NameError> {
        let role = Self::new(name)?;
        if role.0 == "public" || role.0.starts_with("pg_") {
            return Err(NameError::Reserved);
        }
        Ok(role)
    }

    /// The name itself, unquoted.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name as an identifier in a statement. Always in quotes: a list of words that need them differs between
    /// server versions.
    #[must_use]
    pub fn quoted(&self) -> String {
        format!("\"{}\"", self.0.replace('"', "\"\""))
    }

    /// The name as a string in a statement, whatever `standard_conforming_strings` says.
    pub(crate) fn literal(&self) -> String {
        let quoted = self.0.replace('\'', "''");
        if quoted.contains('\\') {
            format!("E'{}'", quoted.replace('\\', "\\\\"))
        } else {
            format!("'{quoted}'")
        }
    }
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// A table and its schema.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct TableName {
    /// The schema.
    pub schema: Identifier,
    /// The table.
    pub table: Identifier,
}

impl TableName {
    /// Checks both names.
    ///
    /// # Errors
    /// [`NameError`] of the first name that is refused.
    pub fn new(schema: impl Into<String>, table: impl Into<String>) -> Result<Self, NameError> {
        Ok(Self {
            schema: Identifier::new(schema)?,
            table: Identifier::new(table)?,
        })
    }

    /// The table as it is written in a statement.
    #[must_use]
    pub fn quoted(&self) -> String {
        format!("{}.{}", self.schema.quoted(), self.table.quoted())
    }
}

impl fmt::Display for TableName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.quoted())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_quoted_whole() -> Result<(), NameError> {
        let odd = Identifier::new(r#"a"; DROP TABLE x; --"#)?;
        assert_eq!(odd.quoted(), r#""a""; DROP TABLE x; --""#);
        assert_eq!(
            TableName::new("public", "order")?.quoted(),
            r#""public"."order""#
        );
        assert_eq!(Identifier::new("o'b")?.literal(), "'o''b'");
        assert_eq!(Identifier::new(r"o\'b")?.literal(), r"E'o\\''b'");
        Ok(())
    }

    #[test]
    fn a_role_is_not_public_nor_one_of_postgres_own() {
        for reserved in ["public", "pg_monitor", "pg_"] {
            assert_eq!(Identifier::role(reserved), Err(NameError::Reserved));
        }
        // Quoted, these are ordinary roles: the comparison keeps the case.
        for ordinary in ["Public", "PG_reader", "cdc_public"] {
            assert!(Identifier::role(ordinary).is_ok(), "{ordinary}");
        }
        assert_eq!(Identifier::role(""), Err(NameError::Empty));
    }

    #[test]
    fn a_table_is_refused_for_either_of_its_names() {
        assert_eq!(TableName::new("", "orders"), Err(NameError::Empty));
        assert_eq!(
            TableName::new("public", "a".repeat(64)),
            Err(NameError::TooLong)
        );
    }

    #[test]
    fn names_postgres_would_change_or_a_reader_would_miss_are_refused() {
        assert_eq!(Identifier::new(""), Err(NameError::Empty));
        assert!(Identifier::new("a".repeat(63)).is_ok());
        assert_eq!(Identifier::new("é".repeat(32)), Err(NameError::TooLong));
        for hidden in ["a\nb", "a\0", "a\u{202e}b", "a\u{200b}b"] {
            assert_eq!(
                Identifier::new(hidden),
                Err(NameError::Hidden),
                "{hidden:?}"
            );
        }
    }
}
