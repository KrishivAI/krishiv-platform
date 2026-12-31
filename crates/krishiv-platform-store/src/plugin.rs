// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The tables a plug-in brings: its own migrations beside the platform's, and what a restore and the removal of a
//! workspace do with their rows.
//!
//! A plug-in `abc` owns the tables `ext_abc_…` and no other. Its migrations are recorded in `_ext_abc_migrations`, so
//! their versions never meet the platform's. [`migrate_with`](crate::migrate::migrate_with) applies them.

use std::collections::BTreeSet;

use sqlx::PgConnection;
use sqlx::migrate::{Migration, Migrator};

use crate::StoreError;
use crate::restore::{Rule, TableRule};

/// The longest name of a plug-in.
const NAME_MAX: usize = 20;
/// The longest name Postgres keeps whole.
const TABLE_MAX: usize = 63;

/// What the removal of a deleted workspace does with a table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purge {
    /// The workspace's rows go. The table has the columns `org_id` and `workspace_id`.
    Rows,
    /// The rows stay: the table holds an organization's rows, or records that outlive the workspace.
    Keep,
}

/// A table of a plug-in.
#[derive(Debug, Clone, Copy)]
pub struct PluginTable {
    /// Its name and what a restore does with its rows.
    pub rule: TableRule,
    /// What the removal of a workspace does with them.
    pub purge: Purge,
}

/// The schema of a plug-in.
#[derive(Debug, Clone, Copy)]
pub struct PluginSchema {
    /// The plug-in's name.
    pub name: &'static str,
    /// Its migrations: `sqlx::migrate!()` in the plug-in's crate. The settings of the value are not used.
    pub migrator: &'static Migrator,
    /// Every table they make, a table before the ones its foreign keys name: the order their rows are deleted in.
    pub tables: &'static [PluginTable],
}

/// Whether `name` names a plug-in: a lower case letter, then lower case letters and digits, at most 20 in all. With no
/// `_` in it, no plug-in's prefix is the start of another's.
#[must_use]
pub fn is_plugin_name(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

impl PluginSchema {
    fn prefix(&self) -> String {
        format!("ext_{}_", self.name)
    }

    /// What is wrong with the declaration; empty when it can be used.
    #[must_use]
    pub fn faults(&self) -> Vec<String> {
        let mut faults = Vec::new();
        if !is_plugin_name(self.name) {
            faults.push(format!(
                "`{}` is no plug-in name: a lower case letter, then lower case letters and digits, at most {NAME_MAX}",
                self.name
            ));
        }
        let prefix = self.prefix();
        let mut seen = BTreeSet::new();
        for PluginTable { rule, .. } in self.tables {
            let table = rule.table;
            let own = table.strip_prefix(&prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            });
            if !own || table.len() > TABLE_MAX {
                faults.push(format!(
                    "the table `{table}` is not `{prefix}` and lower case letters, digits and `_`, at most \
                     {TABLE_MAX} in all"
                ));
            }
            if !seen.insert(table) {
                faults.push(format!("the table `{table}` is declared twice"));
            }
            if rule.rule == Rule::Check {
                faults.push(format!(
                    "the table `{table}` has the restore rule `Check`, which is for the platform's stored files"
                ));
            } else if rule.rule != Rule::Keep && !rule.has_statements() {
                faults.push(format!(
                    "the table `{table}` has the restore rule `{:?}` and no statement for it",
                    rule.rule
                ));
            }
        }
        faults
    }

    /// The migrator over the plug-in's own record table; the caller holds the lock.
    fn own_migrator(&self) -> Migrator {
        let migrations: Vec<Migration> = self.migrator.iter().cloned().collect();
        let mut own = Migrator::with_migrations(migrations);
        own.set_ignore_missing(true);
        own.set_locking(false);
        own.dangerous_set_table_name(format!("_ext_{}_migrations", self.name));
        own
    }

    /// Applies the migrations, then holds the tables that are there against the declared ones.
    pub(crate) async fn apply(&self, conn: &mut PgConnection) -> Result<(), StoreError> {
        // As before the platform's own: the file before may have lowered it.
        sqlx::query("SET lock_timeout = '60s'")
            .execute(&mut *conn)
            .await?;
        self.own_migrator().run(&mut *conn).await?;
        let found: Vec<(String, bool, bool)> = sqlx::query_as(
            "SELECT c.relname::text, c.relrowsecurity AND c.relforcerowsecurity, \
                    (SELECT count(*) = 2 FROM pg_attribute a WHERE a.attrelid = c.oid AND NOT a.attisdropped \
                       AND a.attname IN ('org_id', 'workspace_id')) \
             FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p') \
               AND NOT c.relispartition AND starts_with(c.relname::text, $1) ORDER BY 1",
        )
        .bind(self.prefix())
        .fetch_all(&mut *conn)
        .await?;
        let mut faults = Vec::new();
        for (table, forced, keyed) in &found {
            let Some(declared) = self.tables.iter().find(|t| t.rule.table == table) else {
                faults.push(format!("the table `{table}` is not declared"));
                continue;
            };
            if !forced {
                faults.push(format!(
                    "the table `{table}` is not under forced row security: its migration calls `tenancy_apply`"
                ));
            }
            if declared.purge == Purge::Rows && !keyed {
                faults.push(format!(
                    "the table `{table}` is purged with its workspace and lacks `org_id` or `workspace_id`"
                ));
            }
        }
        for declared in self.tables {
            let table = declared.rule.table;
            if !found.iter().any(|(name, ..)| name == table) {
                faults.push(format!("no migration makes the declared table `{table}`"));
            }
        }
        refuse(self.name, &faults)
    }
}

/// Refuses the plug-in `name` when it has `faults`.
pub(crate) fn refuse(name: &str, faults: &[String]) -> Result<(), StoreError> {
    if faults.is_empty() {
        return Ok(());
    }
    Err(StoreError::Schema(format!(
        "the plug-in `{name}`: {}",
        faults.join("; ")
    )))
}

/// The tables of `schemas` that the database does not have: `migrate` has not run with these plug-ins.
///
/// # Errors
/// The database refused the read.
pub async fn missing_tables(
    conn: &mut PgConnection,
    schemas: &[PluginSchema],
) -> Result<Vec<String>, StoreError> {
    let tables: Vec<String> = schemas
        .iter()
        .flat_map(|schema| schema.tables)
        .map(|table| table.rule.table.to_owned())
        .collect();
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(
        "SELECT t.name FROM unnest($1::text[]) WITH ORDINALITY AS t (name, n) \
         WHERE to_regclass('public.' || quote_ident(t.name)) IS NULL ORDER BY t.n",
    )
    .bind(tables)
    .fetch_all(conn)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    static NONE: Migrator = Migrator::DEFAULT;

    const fn keep(table: &'static str) -> PluginTable {
        PluginTable {
            rule: TableRule::new(table, Rule::Keep),
            purge: Purge::Keep,
        }
    }

    fn faults(name: &'static str, tables: &'static [PluginTable]) -> usize {
        PluginSchema {
            name,
            migrator: &NONE,
            tables,
        }
        .faults()
        .len()
    }

    #[test]
    fn a_plugin_owns_only_tables_under_its_own_prefix() {
        const GOOD: &[PluginTable] = &[keep("ext_abc_notes"), keep("ext_abc_note_tags2")];
        assert_eq!(faults("abc", GOOD), 0);
        assert_eq!(faults("ab", GOOD), 2, "another plug-in's");
        const BAD: &[PluginTable] = &[
            keep("notes"),
            keep("ext_abc_"),
            keep("ext_abc_Notes"),
            keep("ext_abc_a;b"),
            keep("ext_abc_a23456789b123456789c123456789d123456789e123456789f1234567"),
        ];
        assert_eq!(faults("abc", BAD), BAD.len());
        const TWICE: &[PluginTable] = &[keep("ext_abc_a"), keep("ext_abc_a")];
        assert_eq!(faults("abc", TWICE), 1);
    }

    #[test]
    fn a_name_has_no_separator_in_it() {
        for good in ["a", "abc", "a1", "abcdefghijklmnopqrst"] {
            assert!(is_plugin_name(good), "{good}");
        }
        for bad in ["", "1a", "a_b", "A", "a-b", "é", "abcdefghijklmnopqrstu"] {
            assert!(!is_plugin_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_restore_rule_that_changes_rows_has_its_statement() {
        const DELETE: TableRule = TableRule::new("ext_abc_a", Rule::Delete);
        const NO_STATEMENT: &[PluginTable] = &[PluginTable {
            rule: DELETE,
            purge: Purge::Keep,
        }];
        assert_eq!(faults("abc", NO_STATEMENT), 1);
        const STATEMENT: &[PluginTable] = &[PluginTable {
            rule: DELETE.restore(&["DELETE FROM ext_abc_a"]),
            purge: Purge::Keep,
        }];
        assert_eq!(faults("abc", STATEMENT), 0);
        const CHECK: &[PluginTable] = &[PluginTable {
            rule: TableRule::new("ext_abc_a", Rule::Check),
            purge: Purge::Keep,
        }];
        assert_eq!(faults("abc", CHECK), 1);
    }
}
