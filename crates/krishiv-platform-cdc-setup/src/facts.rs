// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the source says about itself: one statement, one row, one text column.
//!
//! It reads catalogs that every role may read, so the stream's role needs no `pg_monitor`. It reads no row of any
//! table of the customer's.

use serde::Deserialize;

use crate::Setup;

/// Runs before [`QUERY`], as a batch: the check writes nothing, waits for nobody's lock and does not run long. The
/// caller ends the transaction with `ROLLBACK`.
pub const BEGIN: &str = "BEGIN TRANSACTION READ ONLY; \
     SET LOCAL statement_timeout = '15s'; SET LOCAL lock_timeout = '2s'; SET LOCAL search_path = pg_catalog";

/// True for a table `c` that would break the customer's own `UPDATE` and `DELETE` once published: it, or a
/// partition of it, has no usable replica identity. A deferrable primary key is not one. Both count: the server
/// refuses an `UPDATE` by the identity of the partition, also when the changes go out under the root's name, and then
/// the reader has only the root's identity to tell rows apart.
macro_rules! no_identity {
    () => {
        "EXISTS (SELECT 1 FROM pg_catalog.pg_class r
      WHERE (r.oid = c.oid OR r.oid IN (SELECT p.relid FROM pg_catalog.pg_partition_tree(c.oid) p WHERE p.isleaf))
        AND NOT CASE r.relreplident
          WHEN 'f' THEN true
          WHEN 'd' THEN EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid = r.oid
            AND i.indisprimary AND i.indisvalid AND i.indimmediate)
          WHEN 'i' THEN EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid = r.oid
            AND i.indisreplident AND i.indisvalid)
          ELSE false END)"
    };
}
pub(crate) const NO_IDENTITY: &str = no_identity!();

/// Asks for every fact at once. Parameters: `$1` the publication (`text`), `$2` and `$3` the tables' schemas and
/// names (`text[]`, in the same order); [`params`] makes them. The answer is one `text`, for [`Facts::parse`].
///
/// Any role counts all WAL senders: `pg_stat_replication` hides the details of another role's, not the row.
pub const QUERY: &str = concat!(
    "SELECT pg_catalog.json_build_object(
  'version', pg_catalog.current_setting('server_version_num')::int,
  'replica', pg_catalog.pg_is_in_recovery(),
  'logical', pg_catalog.current_setting('wal_level') = 'logical',
  'slot_wal_mb', (SELECT s.setting::bigint FROM pg_catalog.pg_settings s WHERE s.name = 'max_slot_wal_keep_size'),
  'slots', pg_catalog.current_setting('max_replication_slots')::bigint,
  'slots_used', (SELECT pg_catalog.count(*) FROM pg_catalog.pg_replication_slots),
  'senders', pg_catalog.current_setting('max_wal_senders')::bigint,
  'senders_used', (SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_replication),
  'managed_service', EXISTS (SELECT 1 FROM pg_catalog.pg_settings s
    WHERE pg_catalog.split_part(s.name, '.', 1) IN ('rds', 'cloudsql', 'alloydb', 'azure', 'neon')),
  'can_replicate', EXISTS (SELECT 1 FROM pg_catalog.pg_roles u
    WHERE u.rolname = current_user AND (u.rolsuper OR u.rolreplication))
    OR EXISTS (SELECT 1 FROM pg_catalog.pg_roles g
    WHERE g.rolname = 'rds_replication' AND pg_catalog.pg_has_role(g.oid, 'USAGE')),
  'can_create', pg_catalog.has_database_privilege(pg_catalog.current_database(), 'CREATE'),
  'publication', (SELECT pg_catalog.json_build_object(
      'insert', p.pubinsert, 'update', p.pubupdate, 'delete', p.pubdelete, 'truncate', p.pubtruncate,
      'via_root', COALESCE((pg_catalog.to_jsonb(p) ->> 'pubviaroot')::boolean, false))
    FROM pg_catalog.pg_publication p WHERE p.pubname = $1::text),
  'tables', (SELECT pg_catalog.json_agg(CASE WHEN c.oid IS NULL THEN NULL ELSE pg_catalog.json_build_object(
      'ordinary', c.relkind IN ('r', 'p') AND c.relpersistence = 'p' AND c.oid >= 16384
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_partition_tree(c.oid) p
          JOIN pg_catalog.pg_class l ON l.oid = p.relid
          WHERE l.relkind NOT IN ('r', 'p') OR l.relpersistence <> 'p'),
      'partitioned', c.relkind = 'p',
      'no_identity', ",
    no_identity!(),
    ",
      'readable', pg_catalog.has_schema_privilege(n.oid, 'USAGE') AND pg_catalog.has_table_privilege(c.oid, 'SELECT'),
      'row_security', pg_catalog.row_security_active(c.oid),
      'owned', pg_catalog.pg_has_role(c.relowner, 'USAGE'),
      'published', (n.nspname, c.relname) IN (SELECT t.schemaname, t.tablename
        FROM pg_catalog.pg_publication_tables t WHERE t.pubname = $1::text),
      'partly', EXISTS (SELECT 1 FROM pg_catalog.pg_publication_rel e
        JOIN pg_catalog.pg_publication p ON p.oid = e.prpubid
        WHERE p.pubname = $1::text AND e.prrelid = c.oid
          AND (pg_catalog.to_jsonb(e) ->> 'prqual' IS NOT NULL OR pg_catalog.to_jsonb(e) ->> 'prattrs' IS NOT NULL))
    ) END ORDER BY w.ord)
    FROM ROWS FROM (pg_catalog.unnest($2::text[]), pg_catalog.unnest($3::text[]))
      WITH ORDINALITY AS w(nsp, rel, ord)
    LEFT JOIN pg_catalog.pg_namespace n ON n.nspname = w.nsp
    LEFT JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = w.rel)
)::text"
);

/// The parameters of [`QUERY`]: the publication, the schemas and the tables.
#[must_use]
pub fn params(setup: &Setup) -> (&str, Vec<&str>, Vec<&str>) {
    let (schemas, tables) = setup
        .tables()
        .iter()
        .map(|t| (t.schema.as_str(), t.table.as_str()))
        .unzip();
    (setup.publication.as_str(), schemas, tables)
}

/// The source's answer. Its fields are only what [`crate::check()`] needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Facts {
    pub(crate) version: u32,
    pub(crate) replica: bool,
    pub(crate) logical: bool,
    /// `None` before version 13, which brought the setting.
    pub(crate) slot_wal_mb: Option<i64>,
    pub(crate) slots: u64,
    pub(crate) slots_used: u64,
    pub(crate) senders: u64,
    pub(crate) senders_used: u64,
    pub(crate) managed_service: bool,
    pub(crate) can_replicate: bool,
    pub(crate) can_create: bool,
    pub(crate) publication: Option<PublicationFacts>,
    /// One per table asked for, in that order; `None` for a table that is not there.
    pub(crate) tables: Vec<Option<TableFacts>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct PublicationFacts {
    pub(crate) insert: bool,
    pub(crate) update: bool,
    pub(crate) delete: bool,
    pub(crate) truncate: bool,
    pub(crate) via_root: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct TableFacts {
    pub(crate) ordinary: bool,
    pub(crate) partitioned: bool,
    pub(crate) no_identity: bool,
    pub(crate) readable: bool,
    pub(crate) row_security: bool,
    pub(crate) owned: bool,
    pub(crate) published: bool,
    pub(crate) partly: bool,
}

/// The source's answer is not one of [`QUERY`]. It says no more: the answer is the source's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the source gave an answer that is not the check's")]
pub struct FactsError;

impl Facts {
    /// Reads the answer to [`QUERY`] asked with this setup's [`params`].
    ///
    /// # Errors
    /// [`FactsError`] when it is not such an answer, or not one per table.
    pub fn parse(setup: &Setup, answer: &str) -> Result<Self, FactsError> {
        let facts: Self = serde_json::from_str(answer).map_err(|_| FactsError)?;
        if facts.tables.len() == setup.tables().len() {
            Ok(facts)
        } else {
            Err(FactsError)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;
    use crate::{Identifier, TableName};

    #[test]
    fn the_parameters_pair_each_table_with_its_schema() -> Result<(), Box<dyn Error>> {
        let setup = Setup::new(
            Identifier::new("cdc")?,
            Identifier::new("sales")?,
            vec![
                TableName::new("shop", "orders")?,
                TableName::new("archive", "Orders")?,
                TableName::new("shop", r#"a"b"#)?,
            ],
        )?;
        // They are values, so they are not quoted.
        assert_eq!(
            params(&setup),
            (
                "sales",
                vec!["shop", "archive", "shop"],
                vec!["orders", "Orders", r#"a"b"#]
            )
        );
        Ok(())
    }
}
