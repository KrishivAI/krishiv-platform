// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the role of a connection can do, read from the database's catalogs. No statement here reads a row of the
//! customer's tables, nor a column of the statistics that holds values of them.
//!
//! The statements run in one read-only transaction with its own statement timeout. A `SET` on the session would
//! outlive the task on the server connection of a transaction pooler, which other clients of the customer share.

use std::pin::pin;
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio_postgres::{Client, SimpleQueryMessage, SimpleQueryRow};

use crate::reason::Reason;

const SERVER: &str =
    "SELECT current_setting('server_version'), current_setting('wal_level'), pg_is_in_recovery()";
const IDENTITY: &str = "SELECT system_identifier FROM pg_control_system()";
const ROLE: &str = "SELECT r.rolsuper, r.rolreplication OR EXISTS ( \
    SELECT 1 FROM pg_roles g WHERE g.rolname = 'rds_replication' AND pg_has_role(current_user, g.oid, 'MEMBER')) \
    FROM pg_roles r WHERE r.rolname = current_user";
const ACCESS: &str = "WITH s AS ( \
      SELECT oid FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'), \
    t AS ( \
      SELECT c.oid FROM pg_class c JOIN s ON s.oid = c.relnamespace \
      WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND has_schema_privilege(s.oid, 'USAGE')) \
    SELECT EXISTS (SELECT 1 FROM s WHERE has_schema_privilege(oid, 'USAGE')), \
      EXISTS (SELECT 1 FROM t WHERE has_any_column_privilege(oid, 'SELECT')), \
      EXISTS (SELECT 1 FROM t WHERE has_any_column_privilege(oid, 'INSERT') \
        OR has_any_column_privilege(oid, 'UPDATE') OR has_table_privilege(oid, 'DELETE')), \
      has_database_privilege(current_database(), 'CREATE') \
        OR EXISTS (SELECT 1 FROM s WHERE has_schema_privilege(oid, 'CREATE'))";
/// Signs of a managed service: functions, roles and setting prefixes only it has.
const SERVICE: &str = "SELECT CASE \
    WHEN EXISTS (SELECT 1 FROM pg_proc WHERE proname = 'aurora_version') THEN 'aurora' \
    WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rds_superuser') THEN 'rds' \
    WHEN EXISTS (SELECT 1 FROM pg_settings WHERE name LIKE 'alloydb.%') THEN 'alloydb' \
    WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'cloudsqlsuperuser') THEN 'cloud_sql' \
    WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'azure_pg_admin') THEN 'azure' \
    WHEN EXISTS (SELECT 1 FROM pg_settings WHERE name LIKE 'neon.%') THEN 'neon' \
    WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'supabase_admin') THEN 'supabase' \
    WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'databricks_superuser') THEN 'lakebase' \
    ELSE 'self_run' END";

/// Why `can_sync` is not known with one session.
const POOLER_NOT_CHECKED: &str = "not checked: the connection's cap left one session";

/// One thing the connection may be used for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capability {
    /// `None` when it was not checked.
    pub ok: Option<bool>,
    /// Why not, or why not known.
    pub reason: Option<&'static str>,
    /// What the database's owner does about it.
    pub fix: Option<&'static str>,
}

impl Capability {
    const YES: Self = Self {
        ok: Some(true),
        reason: None,
        fix: None,
    };

    const fn no(reason: &'static str, fix: &'static str) -> Self {
        Self {
            ok: Some(false),
            reason: Some(reason),
            fix: Some(fix),
        }
    }
}

/// What the statements read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// As the server says it.
    pub server_version: String,
    /// The managed service recognised, or `self_run`. Shown, and decides nothing.
    pub service: String,
    /// The server's `wal_level`.
    pub wal_level: String,
    /// Whether the server is a replica.
    pub is_replica: bool,
    /// `None` when the role may not read it: the database is then known by its address.
    pub system_identifier: Option<String>,
    /// Whether the role is a superuser.
    pub superuser: bool,
    /// Whether the role may replicate.
    pub replication: bool,
    /// `USAGE` on a schema of the customer's.
    pub usage: bool,
    /// `SELECT` on a table of the customer's.
    pub select: bool,
    /// `INSERT`, `UPDATE` or `DELETE` on a table of the customer's.
    pub write: bool,
    /// `CREATE` on the database or a schema.
    pub create: bool,
}

/// What the connection can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// What was read.
    pub facts: Facts,
    /// Read tables.
    pub can_query: Capability,
    /// Stream changes.
    pub can_replicate: Capability,
    /// Read with changes applied; a pipeline has to keep a change log besides.
    pub can_fresh_read: Capability,
    /// Write tables back.
    pub can_sync: Capability,
    /// What the owner should know although nothing fails.
    pub warnings: Vec<&'static str>,
}

/// Judges what was read.
#[must_use]
pub fn assess(facts: Facts) -> Check {
    let can_query = if !facts.usage {
        Capability::no(
            "no schema may be used",
            "GRANT USAGE ON SCHEMA <schema> TO <role>",
        )
    } else if !facts.select {
        Capability::no(
            "no table may be read",
            "GRANT SELECT ON ALL TABLES IN SCHEMA <schema> TO <role>",
        )
    } else {
        Capability::YES
    };
    let can_replicate = if facts.is_replica {
        Capability::no("the server is a replica", "register the primary")
    } else if facts.wal_level != "logical" {
        Capability::no(
            "wal_level is not logical",
            "set wal_level = logical and restart the server",
        )
    } else if !facts.replication && !facts.superuser {
        Capability::no(
            "the role may not replicate",
            "ALTER ROLE <role> REPLICATION (on Amazon RDS: GRANT rds_replication TO <role>)",
        )
    } else {
        Capability::YES
    };
    let can_sync = if facts.is_replica {
        Capability::no("the server is a replica", "register the primary")
    } else if !facts.create && !facts.write {
        Capability::no(
            "the role may create nothing and write no table",
            "GRANT CREATE ON DATABASE <database> TO <role>",
        )
    } else {
        Capability {
            ok: None,
            reason: Some(POOLER_NOT_CHECKED),
            fix: None,
        }
    };
    let mut warnings = Vec::new();
    if facts.superuser {
        warnings.push("the role is a superuser: use one with only the rights the connection needs");
    } else if facts.write {
        warnings
            .push("the role can write tables: a connection meant for reads needs no such right");
    }
    Check {
        can_fresh_read: can_replicate.clone(),
        facts,
        can_query,
        can_replicate,
        can_sync,
        warnings,
    }
}

/// Runs the statements on `client`, whose [`crate::Driver`] the caller has spawned, and judges the answers. Each
/// statement may take `statement_timeout`.
///
/// # Errors
/// The [`Reason`] of the statement that failed.
pub async fn check(client: &Client, statement_timeout: Duration) -> Result<Check, Reason> {
    run(client, &begin(statement_timeout)).await?;
    let server = row(client, SERVER).await?;
    let role = row(client, ROLE).await?;
    let access = row(client, ACCESS).await?;
    let service = row(client, SERVICE).await?;
    // A service may keep this function from its roles; the savepoint keeps the refusal from ending the transaction.
    run(client, "SAVEPOINT identity").await?;
    let system_identifier = match row(client, IDENTITY).await {
        Ok(identity) => Some(text(&identity, 0)?),
        Err(Reason::PermissionDenied) => {
            run(client, "ROLLBACK TO SAVEPOINT identity").await?;
            None
        }
        Err(other) => return Err(other),
    };
    run(client, "COMMIT").await?;
    Ok(assess(Facts {
        server_version: text(&server, 0)?,
        wal_level: text(&server, 1)?,
        is_replica: flag(&server, 2)?,
        superuser: flag(&role, 0)?,
        replication: flag(&role, 1)?,
        usage: flag(&access, 0)?,
        select: flag(&access, 1)?,
        write: flag(&access, 2)?,
        create: flag(&access, 3)?,
        service: text(&service, 0)?,
        system_identifier,
    }))
}

/// Opens the transaction the statements run in. The search path is pinned, so that no function, operator or relation
/// of the customer's stands in for one the statements name; `pg_temp` comes first unless it is named.
pub(crate) fn begin(statement_timeout: Duration) -> String {
    // Zero would be no limit.
    let millis = statement_timeout.as_millis().clamp(1, 2_147_483_647);
    format!(
        "BEGIN TRANSACTION READ ONLY; SET LOCAL statement_timeout = {millis}; \
         SET LOCAL search_path = pg_catalog, pg_temp"
    )
}

pub(crate) async fn run(client: &Client, sql: &str) -> Result<(), Reason> {
    client
        .batch_execute(sql)
        .await
        .map_err(|e| Reason::of_query(&e))
}

/// The one row of `sql`, by the simple protocol: it leaves no prepared statement on a pooler.
async fn row(client: &Client, sql: &str) -> Result<SimpleQueryRow, Reason> {
    let mut messages = pin!(
        client
            .simple_query_raw(sql)
            .await
            .map_err(|e| Reason::of_query(&e))?
    );
    // The answer is read to its end for a late error; only the first row is kept.
    let mut first = None;
    while let Some(message) = messages.next().await {
        if let SimpleQueryMessage::Row(row) = message.map_err(|e| Reason::of_query(&e))? {
            first.get_or_insert(row);
        }
    }
    first.ok_or_else(broken)
}

/// An answer that is not the one the statement has.
pub(crate) fn broken() -> Reason {
    Reason::ServerError("08P01".to_owned())
}

fn text(row: &SimpleQueryRow, column: usize) -> Result<String, Reason> {
    let value = row.try_get(column).map_err(|_| broken())?;
    value.map(str::to_owned).ok_or_else(broken)
}

fn flag(row: &SimpleQueryRow, column: usize) -> Result<bool, Reason> {
    match text(row, column)?.as_str() {
        "t" => Ok(true),
        "f" => Ok(false),
        _ => Err(broken()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_statement_names_a_place_that_holds_values() {
        for sql in [SERVER, IDENTITY, ROLE, ACCESS, SERVICE] {
            let sql = sql.to_ascii_lowercase();
            for name in [
                "most_common_vals",
                "most_common_elems",
                "most_common_freqs",
                "histogram_bounds",
                "elem_count_histogram",
                "pg_stats.*",
                "column_default",
                "check_clause",
            ] {
                assert!(!sql.contains(name), "{name}: {sql}");
            }
        }
    }

    fn facts() -> Facts {
        Facts {
            wal_level: "logical".to_owned(),
            replication: true,
            usage: true,
            select: true,
            ..Facts::default()
        }
    }

    #[test]
    fn a_reader_that_replicates_can_do_all_but_sync() {
        let check = assess(facts());
        assert_eq!(check.can_query.ok, Some(true));
        assert_eq!(check.can_replicate.ok, Some(true));
        assert_eq!(check.can_fresh_read.ok, Some(true));
        assert_eq!(check.can_sync.ok, Some(false));
        assert!(check.warnings.is_empty());
    }

    #[test]
    fn each_no_says_why_and_a_writer_is_warned() {
        let check = assess(Facts {
            usage: false,
            is_replica: true,
            write: true,
            ..facts()
        });
        for capability in [&check.can_query, &check.can_replicate, &check.can_sync] {
            assert_eq!(capability.ok, Some(false));
            assert!(capability.reason.is_some() && capability.fix.is_some());
        }
        assert_eq!(check.warnings.len(), 1);
        let writer = assess(Facts {
            create: true,
            ..facts()
        });
        assert_eq!(writer.can_sync.ok, None);
        assert_eq!(writer.can_sync.reason, Some(POOLER_NOT_CHECKED));
    }
}
