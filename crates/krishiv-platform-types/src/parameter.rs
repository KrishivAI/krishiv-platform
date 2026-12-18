// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The value of a statement's named parameter.

use std::fmt;

/// A typed value bound to a `:name` of a statement. It goes to the engine beside the text, never in it. Its `Debug`
/// leaves the value out: it may hold what a log must not.
#[derive(Clone, PartialEq)]
pub enum ParameterValue {
    /// `NULL`.
    Null,
    /// A `STRING`.
    String(String),
    /// A `BIGINT`.
    Long(i64),
    /// A `DOUBLE`.
    Double(f64),
    /// A `BOOLEAN`.
    Boolean(bool),
    /// A `DATE`, in days since 1970-01-01.
    Date(i32),
    /// A `TIMESTAMP`, in microseconds since 1970-01-01T00:00:00Z.
    Timestamp(i64),
}

impl fmt::Debug for ParameterValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Null => "Null",
            Self::String(_) => "String(..)",
            Self::Long(_) => "Long(..)",
            Self::Double(_) => "Double(..)",
            Self::Boolean(_) => "Boolean(..)",
            Self::Date(_) => "Date(..)",
            Self::Timestamp(_) => "Timestamp(..)",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ParameterValue;

    #[test]
    fn debug_leaves_the_value_out() {
        let shown = format!("{:?}", ParameterValue::String("secret".to_owned()));
        assert_eq!(shown, "String(..)");
    }
}
