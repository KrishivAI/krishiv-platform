// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Setting up a customer's Postgres as a source of change data capture.
//!
//! - [`script`]: what the source's admin runs: the role, its grants and the publication.
//! - [`facts`]: one read-only statement that asks the source how it is set up, and its answer.
//! - [`check()`]: what those facts mean for a stream: what refuses it, what is worth a warning, what to do about it.
//!
//! This crate opens no connection and holds no credential. Its caller runs [`facts::BEGIN`] and [`facts::QUERY`] on
//! a connection it has already opened, signed in as the role the stream will use: the answer depends on who asks.
//!
//! **Nothing the source says is repeated.** A finding names a table as the user named it, and numbers; the rest of
//! its text is ours.

pub mod check;
pub mod facts;
pub mod name;
pub mod script;

pub use check::{Code, Finding, Report, Severity, check};
pub use facts::{Facts, FactsError};
pub use name::{Identifier, NameError, TableName};

use std::collections::HashSet;
use std::num::NonZeroU16;

/// The most tables one setup may name: it bounds the script, the statement's parameters and the answer.
pub const MAX_TABLES: usize = 1000;

/// Who makes the publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ownership {
    /// The source's admin makes it, from our script. Our role owns nothing on the source.
    Provided,
    /// The engine makes it. Its role must own every table, and may create in this database.
    Managed {
        /// The database the publication is made in.
        database: Identifier,
    },
}

/// Where the source runs, as the user says. It changes how a role is given the right to replicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    /// PostgreSQL that the customer runs.
    SelfManaged,
    /// Amazon RDS or Aurora: the right to replicate is membership in `rds_replication`.
    AmazonRds,
    /// Any other service, or one the user does not know.
    Other,
}

/// What a source may do about the log it keeps for a slot nobody reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnboundedWal {
    /// An unbounded source is refused.
    Refuse,
    /// Someone who manages the connection has accepted it. **The caller has checked that they may.**
    Accepted,
}

/// A stream to be set up.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The role the stream signs in with.
    pub role: Identifier,
    /// The publication the stream reads.
    pub publication: Identifier,
    /// Who makes the publication.
    pub ownership: Ownership,
    /// Where the source runs.
    pub service: Service,
    /// How many tables are copied at once when the stream starts.
    pub parallel_copies: NonZeroU16,
    /// Whether the stream's own slot exists already: when a table is added or loaded again.
    pub has_slot: bool,
    /// Whether an unbounded log was accepted.
    pub unbounded_wal: UnboundedWal,
    tables: Vec<TableName>,
}

/// Why a list of tables is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TablesError {
    /// The list is empty.
    #[error("name at least one table")]
    None,
    /// The list is too long.
    #[error("name at most {MAX_TABLES} tables")]
    TooMany,
    /// A table is named twice.
    #[error("{0} is named twice")]
    Twice(TableName),
}

impl Setup {
    /// A new stream with a provided publication on a self-managed server, one copy at a time, and no slot yet.
    ///
    /// # Errors
    /// [`TablesError`] for no table, too many, or one named twice.
    pub fn new(
        role: Identifier,
        publication: Identifier,
        tables: Vec<TableName>,
    ) -> Result<Self, TablesError> {
        if tables.is_empty() {
            return Err(TablesError::None);
        }
        if tables.len() > MAX_TABLES {
            return Err(TablesError::TooMany);
        }
        let mut seen = HashSet::new();
        if let Some(twice) = tables.iter().find(|t| !seen.insert(*t)) {
            return Err(TablesError::Twice(twice.clone()));
        }
        Ok(Self {
            role,
            publication,
            ownership: Ownership::Provided,
            service: Service::SelfManaged,
            parallel_copies: NonZeroU16::MIN,
            has_slot: false,
            unbounded_wal: UnboundedWal::Refuse,
            tables,
        })
    }

    /// The stream's tables, in the user's order.
    #[must_use]
    pub fn tables(&self) -> &[TableName] {
        &self.tables
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    fn stream(tables: Vec<TableName>) -> Result<Result<Setup, TablesError>, NameError> {
        Ok(Setup::new(
            Identifier::new("cdc")?,
            Identifier::new("sales")?,
            tables,
        ))
    }

    fn numbered(count: usize) -> Result<Vec<TableName>, NameError> {
        (0..count)
            .map(|n| TableName::new("public", format!("t{n}")))
            .collect()
    }

    #[test]
    fn a_stream_has_at_least_one_table_and_at_most_a_thousand() -> Result<(), Box<dyn Error>> {
        assert_eq!(stream(Vec::new())?.err(), Some(TablesError::None));
        assert_eq!(stream(numbered(1000)?)??.tables().len(), 1000);
        let refused = stream(numbered(1001)?)?.err().ok_or("1001 tables")?;
        assert_eq!(refused, TablesError::TooMany);
        assert_eq!(refused.to_string(), "name at most 1000 tables");
        Ok(())
    }

    #[test]
    fn a_table_is_named_once() -> Result<(), Box<dyn Error>> {
        let orders = TableName::new("public", "orders")?;
        let refused = stream(vec![
            orders.clone(),
            TableName::new("public", "items")?,
            orders.clone(),
        ])?
        .err()
        .ok_or("a table named twice")?;
        assert_eq!(refused, TablesError::Twice(orders.clone()));
        assert_eq!(refused.to_string(), r#""public"."orders" is named twice"#);
        // Another schema or another case is another table.
        let others = vec![
            orders,
            TableName::new("archive", "orders")?,
            TableName::new("public", "Orders")?,
        ];
        assert_eq!(stream(others.clone())??.tables(), others);
        Ok(())
    }

    #[test]
    fn a_new_stream_accepts_no_risk_by_itself() -> Result<(), Box<dyn Error>> {
        let new = stream(numbered(1)?)??;
        assert_eq!(new.ownership, Ownership::Provided);
        assert_eq!(new.unbounded_wal, UnboundedWal::Refuse);
        assert_eq!(new.parallel_copies.get(), 1);
        assert!(!new.has_slot);
        Ok(())
    }
}
