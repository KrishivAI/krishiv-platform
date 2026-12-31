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
    /// The rows stay: the table holds an organization's rows, or records that outlive the workspace. A `workspace_id`
    /// that is not null still needs the policy of a workspace's table.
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
    /// Every table they make, a table before the ones its foreign keys name: the order their rows are deleted in. A
    /// foreign key names one of these, `organizations` or `workspaces`, and has the tenancy columns in it: a row never
    /// refers to another workspace's.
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
            }
            // The schedules and holding periods of the last two may start at the release; what the others end must
            // not be of use while the install is held.
            let has_its_statement = match rule.rule {
                Rule::Keep | Rule::Check => true,
                Rule::Next | Rule::Hold => rule.has_statements(),
                _ => rule.on_restore_any(),
            };
            if !has_its_statement {
                faults.push(format!(
                    "the table `{table}` has the restore rule `{:?}` and no statement for it",
                    rule.rule
                ));
            }
            // The release does not know whether the restore kept the tokens.
            if rule.rule == Rule::Suspend && rule.on_release_any() {
                faults.push(format!(
                    "the table `{table}` has the restore rule `Suspend` and a statement of the release"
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

    /// The table that records the plug-in's migrations.
    fn record(&self) -> String {
        format!("_ext_{}_migrations", self.name)
    }

    /// Applies the migrations, then holds the tables that are there against the declared ones.
    pub(crate) async fn apply(&self, conn: &mut PgConnection) -> Result<(), StoreError> {
        // As before the platform's own: the file before may have lowered it.
        sqlx::query("SET lock_timeout = '60s'")
            .execute(&mut *conn)
            .await?;
        self.own_migrator().run(&mut *conn).await?;
        // The start of a serving process reads as this role whether the migrations are applied.
        sqlx::query("SELECT set_config('krishiv.plugin_record', $1, false)")
            .bind(self.record())
            .execute(&mut *conn)
            .await?;
        sqlx::query(GRANT_RECORD).execute(&mut *conn).await?;
        refuse(self.name, &self.schema_faults(conn).await?)
    }

    /// What is wrong with the plug-in's schema in the database; empty when it can be served.
    async fn schema_faults(&self, conn: &mut PgConnection) -> Result<Vec<String>, StoreError> {
        let record = self.record();
        let there: bool = sqlx::query_scalar("SELECT to_regclass('public.' || $1) IS NOT NULL")
            .bind(&record)
            .fetch_one(&mut *conn)
            .await?;
        // The name is a checked plug-in name between fixed words.
        let applied: Vec<(i64, Vec<u8>)> = if there && is_plugin_name(self.name) {
            let sql = format!("SELECT version, checksum FROM public.{record} WHERE success");
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .fetch_all(&mut *conn)
                .await?
        } else {
            Vec::new()
        };
        let known = |version: i64| self.migrator.iter().any(|m| m.version == version);
        let wrong = |m: &Migration| match applied.iter().find(|(version, _)| *version == m.version)
        {
            None => Some(format!("the migration {} is not applied", m.version)),
            Some((_, checksum)) if *checksum != *m.checksum => Some(format!(
                "the migration {} is not the one that was applied",
                m.version
            )),
            Some(_) => None,
        };
        let up = self
            .migrator
            .iter()
            .filter(|m| !m.migration_type.is_down_migration());
        let pending: Vec<String> = up.filter_map(wrong).collect();
        if !pending.is_empty() {
            return Ok(pending);
        }
        // The next release's migrations may have run already, and its tables are not in this declaration.
        let newer = applied.iter().any(|(version, _)| !known(*version));
        let found: Vec<FoundTable> = sqlx::query_as(FOUND_TABLES)
            .bind(self.prefix())
            .fetch_all(&mut *conn)
            .await?;
        let keys: Vec<FoundKey> = sqlx::query_as(FOUND_KEYS)
            .bind(self.prefix())
            .fetch_all(&mut *conn)
            .await?;
        let mut faults = self.table_faults(&found, newer);
        faults.extend(self.key_faults(&keys, &found));
        Ok(faults)
    }

    fn declared(&self, table: &str) -> Option<(usize, &'static PluginTable)> {
        let mut tables = self.tables.iter().enumerate();
        tables.find(|(_, declared)| declared.rule.table == table)
    }

    fn table_faults(&self, found: &[FoundTable], newer: bool) -> Vec<String> {
        let mut faults = Vec::new();
        for table in found {
            let name = &table.name;
            let Some((_, declared)) = self.declared(name) else {
                if !newer {
                    faults.push(format!("the table `{name}` is not declared"));
                }
                continue;
            };
            if !table.forced || !(table.of_workspace || table.of_organization) {
                faults.push(format!(
                    "the table `{name}` is not under forced row security with the policies of `tenancy_apply` alone"
                ));
            } else if !table.of_workspace && (declared.purge == Purge::Rows || table.keyed) {
                faults.push(format!(
                    "the table `{name}` holds a workspace's rows, and its policy lets the whole organization read \
                     them: its migration calls `tenancy_apply` with 'workspace'"
                ));
            }
            if declared.purge == Purge::Rows && !table.purgeable {
                faults.push(format!(
                    "the removal of a workspace may not read and delete the rows of `{name}`: its migration calls \
                     `tenancy_apply` without a list of columns or commands"
                ));
            }
        }
        for declared in self.tables {
            let table = declared.rule.table;
            if !found.iter().any(|found| found.name == table) {
                faults.push(format!("no migration makes the declared table `{table}`"));
            }
        }
        faults
    }

    /// A key to another table of the platform, or of another plug-in, would let this plug-in's rows stop the deletes of
    /// a restore or a purge; so would one to a table of its own that is emptied first. Row security does not hold for
    /// what a key does, so the key itself has the tenancy columns.
    fn key_faults(&self, keys: &[FoundKey], found: &[FoundTable]) -> Vec<String> {
        let of_workspace = |name: &str| {
            found
                .iter()
                .any(|table| table.name == name && table.of_workspace)
        };
        let mut faults = Vec::new();
        for FoundKey {
            name,
            target,
            on_delete,
            pairs,
            cleared,
            required,
        } in keys
        {
            let Some((at, child)) = self.declared(name) else {
                continue;
            };
            let platform = ["organizations", "workspaces"].contains(&target.as_str());
            let own = self.declared(target);
            if platform || own.is_some() {
                let (org, workspace) = match target.as_str() {
                    "organizations" => ("org_id>id", None),
                    "workspaces" => ("org_id>org_id", Some("workspace_id>id")),
                    own => (
                        "org_id>org_id",
                        of_workspace(own).then_some("workspace_id>workspace_id"),
                    ),
                };
                let workspace = workspace.filter(|_| of_workspace(name));
                for pair in [Some(org), workspace].into_iter().flatten() {
                    if !pairs.iter().any(|found| found == pair) {
                        let column = pair.split('>').next().unwrap_or(pair);
                        faults.push(format!(
                            "a foreign key of the table `{name}` to `{target}` does not have the row's own `{column}` \
                             in it: it could refer to a row of another tenant"
                        ));
                    }
                }
            }
            if on_delete == "d" {
                faults.push(format!(
                    "the table `{name}` has a foreign key to `{target}` with `ON DELETE SET DEFAULT`, and the default \
                     may not be there: use `SET NULL`"
                ));
            }
            // `ON DELETE SET NULL (column)` leaves the tenancy columns of the key as they are.
            for column in cleared {
                if required.contains(column)
                    || column == "org_id"
                    || (column == "workspace_id" && of_workspace(name))
                {
                    faults.push(format!(
                        "a foreign key of the table `{name}` to `{target}` sets `{column}` to null, which the row \
                         needs: name the columns, `ON DELETE SET NULL (…)`"
                    ));
                }
            }
            if platform {
                continue;
            }
            let Some((target_at, parent)) = own else {
                faults.push(format!(
                    "the table `{name}` has a foreign key to `{target}`: only `organizations`, `workspaces` and the \
                     plug-in's own tables can have one"
                ));
                continue;
            };
            if on_delete == "n" || on_delete == "d" {
                continue;
            }
            if on_delete != "c" && at >= target_at {
                faults.push(format!(
                    "the table `{name}` has a foreign key to `{target}` without `ON DELETE CASCADE` and is not \
                     declared before it"
                ));
            }
            if (parent.purge == Purge::Rows && child.purge != Purge::Rows)
                || (parent.rule.rule == Rule::Delete && child.rule.rule != Rule::Delete)
            {
                faults.push(format!(
                    "the table `{name}` keeps rows that a foreign key ties to deleted rows of `{target}`"
                ));
            }
        }
        faults
    }
}

/// A table with a plug-in's prefix.
#[derive(Debug, sqlx::FromRow)]
struct FoundTable {
    name: String,
    /// Whether row security is enabled and forced.
    forced: bool,
    /// Whether each row has a workspace: a `workspace_id` that is not null.
    keyed: bool,
    /// Whether its policies are the helper's for a workspace's table, and no other.
    of_workspace: bool,
    /// The same for an organization's.
    of_organization: bool,
    /// Whether the role that removes a workspace's rows may read and delete them.
    purgeable: bool,
}

/// A foreign key of such a table.
#[derive(Debug, sqlx::FromRow)]
struct FoundKey {
    name: String,
    target: String,
    /// `pg_constraint.confdeltype`.
    on_delete: String,
    /// Its columns, each as `column>column of the target`.
    pairs: Vec<String>,
    /// The columns that the delete of the target's row sets to null.
    cleared: Vec<String>,
    /// Those of `cleared` that are `NOT NULL`.
    required: Vec<String>,
}

/// The policies are held against those of two platform tables that `tenancy_apply` made, as this server prints them.
const FOUND_TABLES: &str = "WITH policies AS ( \
        SELECT p.polrelid AS oid, array_agg(format('%s %s %s %s %s %s', p.polname, p.polcmd, p.polpermissive, \
                   p.polroles, pg_get_expr(p.polqual, p.polrelid), pg_get_expr(p.polwithcheck, p.polrelid)) \
                   ORDER BY p.polname) AS list \
        FROM pg_policy p GROUP BY p.polrelid) \
    SELECT c.relname::text AS name, c.relrowsecurity AND c.relforcerowsecurity AS forced, \
           EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attname = 'workspace_id' \
                   AND NOT a.attisdropped AND a.attnotnull) AS keyed, \
           coalesce(p.list = (SELECT list FROM policies WHERE oid = 'public.workspace_members'::regclass), false) \
               AS of_workspace, \
           coalesce(p.list = (SELECT list FROM policies WHERE oid = 'public.principals'::regclass), false) \
               AS of_organization, \
           has_table_privilege('krishiv_platform_xorg', c.oid, 'SELECT') \
               AND has_table_privilege('krishiv_platform_xorg', c.oid, 'DELETE') AS purgeable \
    FROM pg_class c LEFT JOIN policies p ON p.oid = c.oid \
    WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
      AND starts_with(c.relname::text, $1) ORDER BY 1";

/// A key of or to a partition counts as its table's.
const FOUND_KEYS: &str = "SELECT c.relname::text AS name, r.relname::text AS target, k.confdeltype::text AS on_delete, \
           ARRAY(SELECT a.attname || '>' || b.attname FROM unnest(k.conkey, k.confkey) AS u (own, other) \
                 JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.own \
                 JOIN pg_attribute b ON b.attrelid = k.confrelid AND b.attnum = u.other) AS pairs, \
           ARRAY(SELECT a.attname::text FROM pg_attribute a WHERE k.confdeltype = 'n' AND a.attrelid = k.conrelid \
                 AND a.attnum = ANY (coalesce(k.confdelsetcols, k.conkey))) AS cleared, \
           ARRAY(SELECT a.attname::text FROM pg_attribute a WHERE k.confdeltype = 'n' AND a.attrelid = k.conrelid \
                 AND a.attnum = ANY (coalesce(k.confdelsetcols, k.conkey)) AND a.attnotnull) AS required \
    FROM pg_constraint k JOIN pg_class c ON c.oid = coalesce(pg_partition_root(k.conrelid), k.conrelid) \
    JOIN pg_class r ON r.oid = coalesce(pg_partition_root(k.confrelid), k.confrelid) \
    WHERE k.contype = 'f' AND k.conparentid = 0 AND c.relnamespace = 'public'::regnamespace \
      AND starts_with(c.relname::text, $1) ORDER BY 1, 2, k.conname";

const GRANT_RECORD: &str = "DO $$ BEGIN \
    EXECUTE format('GRANT SELECT (version, checksum, success) ON public.%I TO krishiv_platform_xorg', \
                   current_setting('krishiv.plugin_record')); END $$";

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

/// Why the database cannot be served with the plug-ins of `schemas`: a migration of theirs is not applied, or a table is
/// not as declared. Empty when it can. `conn` is the cross-organization role's or the owner's.
///
/// # Errors
/// The database refused the read.
pub async fn database_faults(
    conn: &mut PgConnection,
    schemas: &[PluginSchema],
) -> Result<Vec<String>, StoreError> {
    let mut faults = Vec::new();
    for schema in schemas {
        for fault in schema.schema_faults(conn).await? {
            faults.push(format!("the plug-in `{}`: {fault}", schema.name));
        }
    }
    Ok(faults)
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

    #[test]
    fn credentials_end_at_the_restore_and_the_release_does_not_touch_them() {
        const SUSPEND: TableRule = TableRule::new("ext_abc_a", Rule::Suspend);
        const END: &[&str] = &["UPDATE ext_abc_a SET ended = true"];
        const fn table(rule: TableRule) -> PluginTable {
            PluginTable {
                rule,
                purge: Purge::Keep,
            }
        }
        const AT_RESTORE: &[PluginTable] = &[table(SUSPEND.restore(END))];
        const AT_RELEASE: &[PluginTable] = &[table(SUSPEND.release(END))];
        const AT_BOTH: &[PluginTable] = &[table(SUSPEND.restore(END).release(END))];
        assert_eq!(faults("abc", AT_RESTORE), 0);
        assert_eq!(faults("abc", AT_RELEASE), 2);
        assert_eq!(faults("abc", AT_BOTH), 1);
        const DELETE_LATE: &[PluginTable] = &[table(
            TableRule::new("ext_abc_a", Rule::Delete).release(END),
        )];
        assert_eq!(faults("abc", DELETE_LATE), 1);
        const NEXT: &[PluginTable] = &[table(TableRule::new("ext_abc_a", Rule::Next).release(END))];
        assert_eq!(faults("abc", NEXT), 0);
    }

    #[test]
    fn a_foreign_key_never_stops_a_delete() {
        const DELETE: &[&str] = &["DELETE FROM ext_abc_tags"];
        const TABLES: &[PluginTable] = &[
            keep("ext_abc_kept"),
            PluginTable {
                rule: TableRule::new("ext_abc_tags", Rule::Delete).restore(DELETE),
                purge: Purge::Rows,
            },
            PluginTable {
                rule: TableRule::new("ext_abc_notes", Rule::Delete).restore(DELETE),
                purge: Purge::Rows,
            },
        ];
        let schema = PluginSchema {
            name: "abc",
            migrator: &NONE,
            tables: TABLES,
        };
        let found = ["ext_abc_tags", "ext_abc_notes", "ext_abc_kept"].map(|name| FoundTable {
            name: name.to_owned(),
            forced: true,
            keyed: true,
            of_workspace: true,
            of_organization: false,
            purgeable: true,
        });
        for (name, target, on_delete, faults) in [
            ("ext_abc_tags", "workspaces", "a", 0),
            ("ext_abc_tags", "organizations", "a", 0),
            ("ext_abc_tags", "ext_abc_notes", "a", 0),
            // The platform's, or another plug-in's.
            ("ext_abc_tags", "sessions", "a", 1),
            ("ext_abc_tags", "sessions", "c", 1),
            ("ext_abc_tags", "ext_xyz_notes", "a", 1),
            // Emptied after the table it names.
            ("ext_abc_notes", "ext_abc_tags", "a", 1),
            ("ext_abc_notes", "ext_abc_tags", "c", 0),
            ("ext_abc_notes", "ext_abc_notes", "a", 1),
            ("ext_abc_notes", "ext_abc_notes", "c", 0),
            // Kept, and tied to a row that goes.
            ("ext_abc_kept", "ext_abc_notes", "a", 1),
            ("ext_abc_kept", "ext_abc_notes", "c", 1),
            ("ext_abc_kept", "ext_abc_notes", "n", 0),
            ("ext_abc_kept", "ext_abc_notes", "d", 1),
        ] {
            let pairs: &[&str] = match target {
                "organizations" => &["org_id>id"],
                "workspaces" => &["org_id>org_id", "workspace_id>id"],
                _ => &["org_id>org_id", "workspace_id>workspace_id", "note>id"],
            };
            let cleared = if on_delete == "n" {
                vec!["note".to_owned()]
            } else {
                Vec::new()
            };
            let key = FoundKey {
                name: name.to_owned(),
                target: target.to_owned(),
                on_delete: on_delete.to_owned(),
                pairs: pairs.iter().map(|pair| (*pair).to_owned()).collect(),
                cleared,
                required: Vec::new(),
            };
            let found = schema.key_faults(&[key], &found);
            assert_eq!(
                found.len(),
                faults,
                "{name} {target} {on_delete}: {found:?}"
            );
        }
    }
}
