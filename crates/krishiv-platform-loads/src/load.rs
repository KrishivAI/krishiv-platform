// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What identifies a stream, and what one of its loads covers.

use std::cmp::Ordering;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::definition::Mode;

/// The source side of a stream: with the target table it is the stream's whole identity. The mode and the cursor
/// column are settings, so all loads of a stream share one row of numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceKey {
    /// The connection's id.
    pub connection: Uuid,
    /// The object's name in the source.
    pub remote: String,
}

impl SourceKey {
    /// What the write key of every load of this stream starts with.
    #[must_use]
    pub fn prefix(&self) -> String {
        // The id has a fixed length, so no two pairs give the same bytes.
        let hash = Sha256::new()
            .chain_update(self.connection.as_bytes())
            .chain_update(self.remote.as_bytes())
            .finalize();
        let mut prefix = String::from("ingest/v1/");
        for byte in hash {
            // Writing to a `String` does not fail.
            let _ = write!(prefix, "{byte:02x}");
        }
        prefix.push('/');
        prefix
    }

    /// The write key of load `number`. It is readable in the table's metadata, so it names no source and no value.
    #[must_use]
    pub fn write_key(&self, number: u64) -> String {
        format!("{}{number}", self.prefix())
    }
}

/// A value of a cursor column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    /// A whole number.
    Number(i128),
    /// A time, in microseconds since 1970 in UTC.
    Time(i64),
}

impl PartialOrd for Position {
    /// None for a number and a time: the column's type changed, and neither is after the other.
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => Some(a.cmp(b)),
            (Self::Time(a), Self::Time(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

/// The settings that a position belongs to: with other ones it means nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The stream's mode.
    pub mode: Mode,
    /// Its cursor column.
    pub cursor: Option<String>,
}

/// The rows a load covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// Rows above this position; none reads from the start.
    pub from: Option<Position>,
    /// Up to and with this position, fixed before the read; none for a `full` load, which has no cursor.
    pub to: Option<Position>,
    /// Whether the load replaces the table's rows instead of adding to them.
    pub replace: bool,
}

/// The row of an issued load, written before the load starts. It says what the load covers and not whether it
/// happened: that is in the table's history. It outlives the stream's definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Load {
    /// Its number in the stream.
    pub number: u64,
    /// The settings it was issued with.
    pub settings: Settings,
    /// What it covers.
    pub range: Range,
    /// The run it was issued for.
    pub run: Uuid,
    /// The table's current snapshot when it was issued; none if the table had none.
    pub base: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(connection: u128, remote: &str) -> SourceKey {
        SourceKey {
            connection: Uuid::from_u128(connection),
            remote: remote.to_owned(),
        }
    }

    /// The key is in the metadata of tables that exist: a change of its form loads their rows twice.
    #[test]
    fn the_write_key_keeps_its_form() {
        assert_eq!(
            key(1, "public.orders").write_key(7),
            "ingest/v1/bda6784c659c82b5a278c17b514e9a730084c8ddd8e03e4efc26c33796193f7a/7"
        );
    }

    #[test]
    fn the_write_key_is_short_ascii_and_does_not_name_the_source() {
        let written = key(1, &"größe".repeat(500)).write_key(u64::MAX);
        assert!(written.is_ascii());
        assert!(written.len() <= 96, "{}", written.len());
        assert!(!key(1, "orders").write_key(1).contains("orders"));
    }

    #[test]
    fn another_connection_or_object_is_another_stream() {
        let prefix = key(1, "orders").prefix();
        assert_ne!(prefix, key(2, "orders").prefix());
        assert_ne!(prefix, key(1, "order").prefix());
    }

    #[test]
    fn a_number_and_a_time_have_no_order() {
        assert!(Position::Number(1) < Position::Number(2));
        assert!(Position::Time(1) < Position::Time(2));
        assert_eq!(Position::Number(1).partial_cmp(&Position::Time(2)), None);
    }
}
