// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The listing against a real Postgres: the one `KRISHIV_PLATFORM_TEST_DATABASE_URL` names, on this machine. Each test
//! makes a database and a role of its own there and drops them at the end.

mod common;

use std::time::Duration;

use common::{LIMIT, TestResult, session, session_as};
use krishiv_platform_external_postgres::listing::{
    Schema, TABLES_PER_SCHEMA, Table, TableKind, list,
};
use krishiv_platform_external_postgres::{Client, ConnectError};

/// A database of the test and a role that may only sign in to it. Both have the same name.
struct Shop {
    name: String,
    /// The server's superuser, in the new database.
    owner: Client,
}

const PASSWORD: &str = "a-password-of-the-test";

impl Shop {
    async fn new(test: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let name = format!("krishiv_listing_{test}_{}", std::process::id());
        let server = session().await?;
        // One statement each: neither runs inside a transaction.
        for statement in [
            format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
            format!("DROP ROLE IF EXISTS {name}"),
            format!("CREATE DATABASE {name}"),
            format!("CREATE ROLE {name} LOGIN PASSWORD '{PASSWORD}'"),
        ] {
            server.batch_execute(&statement).await?;
        }
        let owner = session_as(None, Some(&name)).await?;
        Ok(Self { name, owner })
    }

    async fn reader(&self) -> Result<Client, Box<dyn std::error::Error>> {
        session_as(Some((&self.name, PASSWORD)), Some(&self.name)).await
    }

    async fn drop(self) -> TestResult {
        let server = session().await?;
        for statement in [
            format!("DROP DATABASE {} WITH (FORCE)", self.name),
            format!("DROP ROLE {}", self.name),
        ] {
            server.batch_execute(&statement).await?;
        }
        Ok(())
    }
}

fn table<'a>(schemas: &'a [Schema], schema: &str, name: &str) -> Option<&'a Table> {
    schemas
        .iter()
        .find(|s| s.name == schema)?
        .tables
        .iter()
        .find(|t| t.name == name)
}

#[tokio::test]
async fn lists_what_the_role_may_read_and_nothing_else() -> TestResult {
    let shop = Shop::new("rights").await?;
    let role = &shop.name;
    shop.owner
        .batch_execute(&format!(
            "CREATE SCHEMA sales; COMMENT ON SCHEMA sales IS 'What we sell'; \
             CREATE TABLE sales.\"Orders\" (note text, id int NOT NULL, line int NOT NULL, price numeric(10,2), \
               PRIMARY KEY (line, id)); \
             COMMENT ON TABLE sales.\"Orders\" IS 'One row per line'; \
             COMMENT ON COLUMN sales.\"Orders\".price IS 'With tax'; \
             INSERT INTO sales.\"Orders\" SELECT 'a-value', n, 1, 2 FROM generate_series(1, 50) n; \
             ANALYZE sales.\"Orders\"; \
             CREATE VIEW sales.big AS SELECT id FROM sales.\"Orders\"; \
             CREATE MATERIALIZED VIEW sales.daily AS SELECT id FROM sales.\"Orders\"; \
             CREATE TABLE sales.events (at date) PARTITION BY RANGE (at); \
             CREATE TABLE sales.people (id int PRIMARY KEY, email text); \
             CREATE TABLE sales.salaries (id int); \
             CREATE SCHEMA closed; CREATE TABLE closed.plans (id int); \
             GRANT USAGE ON SCHEMA sales TO {role}; \
             GRANT SELECT ON sales.\"Orders\", sales.big, sales.daily, sales.events TO {role}; \
             GRANT SELECT (email) ON sales.people TO {role}; \
             GRANT SELECT ON closed.plans TO {role}"
        ))
        .await?;
    let found = list(&shop.reader().await?, LIMIT).await;
    shop.drop().await?;
    let found = found?;

    let shown = format!("{found:?}");
    for hidden in ["salaries", "plans", "closed", "a-value", "pg_catalog"] {
        assert!(!shown.contains(hidden), "{hidden} in {shown}");
    }
    let sales = found
        .iter()
        .find(|s| s.name == "sales")
        .ok_or("no schema sales")?;
    assert_eq!(sales.comment.as_deref(), Some("What we sell"));
    assert!(!sales.truncated);
    let kinds: Vec<_> = sales
        .tables
        .iter()
        .map(|t| (t.name.as_str(), t.kind))
        .collect();
    for expected in [
        ("Orders", TableKind::Table),
        ("big", TableKind::View),
        ("daily", TableKind::MaterializedView),
        ("events", TableKind::Partitioned),
        ("people", TableKind::Table),
    ] {
        assert!(kinds.contains(&expected), "{expected:?} not in {kinds:?}");
    }
    assert_eq!(kinds.len(), 5, "{kinds:?}");

    let orders = table(&found, "sales", "Orders").ok_or("no table Orders")?;
    assert_eq!(orders.comment.as_deref(), Some("One row per line"));
    assert_eq!(orders.estimated_rows, Some(50));
    assert_eq!(orders.primary_key, ["line", "id"]);
    let columns: Vec<_> = orders
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str(), c.nullable))
        .collect();
    assert_eq!(
        columns,
        [
            ("note", "text", true),
            ("id", "integer", false),
            ("line", "integer", false),
            ("price", "numeric(10,2)", true),
        ]
    );
    assert_eq!(orders.columns[3].comment.as_deref(), Some("With tax"));

    // The role reads one column of two, and not the key's.
    let people = table(&found, "sales", "people").ok_or("no table people")?;
    assert_eq!(people.columns.len(), 1);
    assert_eq!(people.columns[0].name, "email");
    assert!(people.primary_key.is_empty());
    assert_eq!(people.estimated_rows, None, "never analyzed");
    Ok(())
}

#[tokio::test]
async fn a_schema_with_more_tables_than_a_listing_reads_says_so() -> TestResult {
    let shop = Shop::new("many").await?;
    let role = &shop.name;
    let last = TABLES_PER_SCHEMA + 1;
    shop.owner
        .batch_execute(&format!(
            "CREATE SCHEMA few; CREATE TABLE few.one (id int); CREATE SCHEMA many; \
             GRANT USAGE ON SCHEMA few, many TO {role}; GRANT SELECT ON few.one TO {role}; \
             ALTER DEFAULT PRIVILEGES IN SCHEMA many GRANT SELECT ON TABLES TO {role}"
        ))
        .await?;
    // One transaction would hold more locks than the server has room for.
    shop.owner
        .batch_execute(&format!(
            "DO $$ BEGIN FOR n IN 1..{last} LOOP \
               EXECUTE format('CREATE TABLE many.t%s (id int)', lpad(n::text, 6, '0')); \
               IF n % 500 = 0 THEN COMMIT; END IF; END LOOP; END $$"
        ))
        .await?;
    let found = list(&shop.reader().await?, Duration::from_secs(60)).await;
    shop.drop().await?;
    let found = found?;
    let cut = |name: &str| {
        found
            .iter()
            .find(|s| s.name == name)
            .map(|s| (s.truncated, s.tables.len()))
    };
    assert_eq!(cut("many"), Some((true, TABLES_PER_SCHEMA)));
    assert_eq!(cut("few"), Some((false, 1)));
    let left_out = format!("t{last:06}");
    assert!(table(&found, "many", &left_out).is_none());
    Ok(())
}

#[tokio::test]
async fn a_wrong_password_a_slow_server_and_a_lost_session_each_give_their_reason() -> TestResult {
    let shop = Shop::new("lost").await?;
    let wrong = session_as(Some((&shop.name, "another-password")), Some(&shop.name)).await;
    let wrong = wrong.err().ok_or("a wrong password signed in")?;
    let wrong = wrong
        .downcast_ref::<ConnectError>()
        .map(|e| krishiv_platform_external_postgres::Reason::of(e).to_string());

    // While the owner holds this lock, a listing waits for its first row.
    shop.owner
        .batch_execute("BEGIN; LOCK TABLE pg_namespace IN ACCESS EXCLUSIVE MODE")
        .await?;
    let slow = list(&shop.reader().await?, Duration::from_millis(200)).await;
    let reader = shop.reader().await?;
    let listing = tokio::spawn(async move { list(&reader, LIMIT).await });
    let server = session().await?;
    let mut ended = 0;
    for _ in 0..600 {
        // A listing that is over waits for no lock: there is nothing to end.
        if ended > 0 || listing.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        ended = server
            .query(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE usename = $1 AND wait_event_type = 'Lock'",
                &[&shop.name],
            )
            .await?
            .len();
    }
    shop.owner.batch_execute("ROLLBACK").await?;
    let lost = listing.await?;
    shop.drop().await?;
    assert_eq!(ended, 1, "no listing waited for the lock: {lost:?}");

    assert_eq!(wrong.as_deref(), Some("auth_failed"));
    let reason = |found: Result<Vec<Schema>, _>| {
        found
            .err()
            .map(|r: krishiv_platform_external_postgres::Reason| r.to_string())
    };
    assert_eq!(reason(slow).as_deref(), Some("server_error(57014)"));
    assert_eq!(reason(lost).as_deref(), Some("server_error(57P01)"));
    Ok(())
}
