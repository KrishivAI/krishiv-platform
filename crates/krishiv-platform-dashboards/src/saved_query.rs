// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The saved query document: one SQL statement with its typed parameters, saved and versioned on its own.
//!
//! A dashboard panel, a query variable and an alert name a saved query (`PanelSource::SavedQuery`); the statement
//! reads each parameter as `:name` and a run binds typed values (Spark Connect `args`), never text spliced into the
//! SQL. [`SavedQuery::validate`] is the one check save, restore and a `krishiv.yaml` import run.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::document::{DOCUMENT_VERSION, DocumentError, check_name};

/// Most parameters on one saved query.
pub const MAX_PARAMETERS: usize = 32;

/// Longest statement, in bytes (1 MiB: a statement past it belongs in a file, not a saved query).
pub const MAX_SQL_BYTES: usize = 1 << 20;

/// A saved query definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedQuery {
    /// The document version, [`DOCUMENT_VERSION`] when written by this crate.
    pub version: u32,
    /// The title the console lists.
    pub title: String,
    /// What the query answers, in Markdown; may be empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The statement; parameters are `:name`.
    pub sql: String,
    /// The compute it runs on, by name; `None` uses the workspace's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<String>,
    /// The parameters the statement reads, in the order the console shows them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<Parameter>,
}

/// A named, typed parameter of a saved query.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    /// The name, `[a-z][a-z0-9_]*`; the statement reads it as `:name` and a dashboard variable of the same name
    /// fills it.
    pub name: String,
    /// The Spark type the value binds as.
    #[serde(rename = "type")]
    pub kind: ParameterType,
    /// The value used when none is given, as text in the type's literal form; `None` makes the parameter required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// The Spark type a parameter binds as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParameterType {
    /// `STRING`.
    String,
    /// `BIGINT`.
    Long,
    /// `DOUBLE`.
    Double,
    /// `BOOLEAN`.
    Boolean,
    /// `DATE`, as `YYYY-MM-DD`.
    Date,
    /// `TIMESTAMP`, as RFC 3339.
    Timestamp,
}

impl SavedQuery {
    /// Checks the document: version, title, the statement's size, and the parameters' names and defaults.
    ///
    /// # Errors
    /// The first [`DocumentError`] found, in document order.
    pub fn validate(&self) -> Result<(), DocumentError> {
        if self.version != DOCUMENT_VERSION {
            return Err(DocumentError::Version(self.version));
        }
        if self.title.trim().is_empty() {
            return Err(DocumentError::NoTitle);
        }
        if self.sql.trim().is_empty() || self.sql.len() > MAX_SQL_BYTES {
            return Err(DocumentError::Sql);
        }
        if self.parameters.len() > MAX_PARAMETERS {
            return Err(DocumentError::TooMany);
        }
        let mut names = HashSet::new();
        for p in &self.parameters {
            check_name(&p.name)?;
            if !names.insert(p.name.as_str()) {
                return Err(DocumentError::Duplicate(p.name.clone()));
            }
            if let Some(d) = &p.default
                && !p.kind.accepts(d)
            {
                return Err(DocumentError::Default(p.name.clone()));
            }
        }
        Ok(())
    }
}

impl ParameterType {
    /// Whether `text` is a literal of this type, as a run binds it.
    #[must_use]
    pub fn accepts(self, text: &str) -> bool {
        match self {
            Self::String => true,
            Self::Long => text.parse::<i64>().is_ok(),
            Self::Double => text.parse::<f64>().is_ok_and(f64::is_finite),
            Self::Boolean => matches!(text, "true" | "false"),
            Self::Date => is_date(text),
            Self::Timestamp => is_timestamp(text),
        }
    }
}

/// `YYYY-MM-DD`: a real calendar day, leap years included.
fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) =
        (number(&b[0..4]), number(&b[5..7]), number(&b[8..10]))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// RFC 3339 as a run binds it: a date, `T` or a space, `HH:MM[:SS[.fraction]]`, then `Z` or `+HH:MM` / `-HH:MM`.
/// The fraction has 1 to 9 digits.
fn is_timestamp(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() < 17
        || !text.is_char_boundary(10)
        || !is_date(&text[..10])
        || !matches!(b[10], b'T' | b' ')
    {
        return false;
    }
    let mut rest = &b[11..];
    let Some(after) = clock(rest) else {
        return false;
    };
    rest = after;
    if let [b':', tail @ ..] = rest {
        let Some((seconds, tail)) = two_digits(tail) else {
            return false;
        };
        if seconds > 59 {
            return false;
        }
        rest = tail;
        if let [b'.', tail @ ..] = rest {
            let digits = tail.iter().take_while(|c| c.is_ascii_digit()).count();
            if !(1..=9).contains(&digits) {
                return false;
            }
            rest = &tail[digits..];
        }
    }
    match rest {
        [b'Z'] => true,
        [b'+' | b'-', offset @ ..] => clock(offset).is_some_and(<[u8]>::is_empty),
        _ => false,
    }
}

/// `HH:MM` with an hour under 24 and a minute under 60; what follows it.
fn clock(b: &[u8]) -> Option<&[u8]> {
    let (hour, rest) = two_digits(b)?;
    let [b':', rest @ ..] = rest else {
        return None;
    };
    let (minute, rest) = two_digits(rest)?;
    (hour < 24 && minute < 60).then_some(rest)
}

/// Two ASCII digits as a number, and what follows them.
fn two_digits(b: &[u8]) -> Option<(u32, &[u8])> {
    match b {
        [h, l, rest @ ..] if h.is_ascii_digit() && l.is_ascii_digit() => {
            Some((u32::from(h - b'0') * 10 + u32::from(l - b'0'), rest))
        }
        _ => None,
    }
}

/// ASCII digits as a number; `None` for anything else.
fn number(b: &[u8]) -> Option<u32> {
    b.iter().try_fold(0_u32, |n, c| {
        c.is_ascii_digit().then(|| n * 10 + u32::from(c - b'0'))
    })
}
