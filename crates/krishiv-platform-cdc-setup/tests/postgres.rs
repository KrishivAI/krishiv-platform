// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The script and the check against a real server: what the script makes is what the check wants to see, and the
//! statement reads each fact right when it is asked by the stream's own role.
//!
//! The server's own settings (`wal_level` and the like) differ between the machines this runs on, so their verdicts
//! are tested without a server, in `src/check.rs`.

use std::error::Error;

use krishiv_platform_cdc_setup::{
    Code, Facts, Identifier, Ownership, Report, Setup, TableName, check, facts, script,
};
use krishiv_platform_testkit::TestDb;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, Executor, PgConnection};

type Outcome<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// Only this test's role has it, on a server for tests.
const PASSWORD: &str = "not-a-secret";
/// A name that breaks a statement which does not quote it.
const SCHEMA: &str = "sa\"les's";

const TABLES: &str = r#"
CREATE SCHEMA "sa""les's";
SET search_path = "sa""les's";
CREATE TABLE "Orders" (id int PRIMARY KEY);
CREATE TABLE whole_row (id int);
ALTER TABLE whole_row REPLICA IDENTITY FULL;
CREATE TABLE by_day (id int, day int, PRIMARY KEY (id, day)) PARTITION BY RANGE (day);
CREATE TABLE by_day_1 PARTITION OF by_day FOR VALUES FROM (0) TO (10);
CREATE TABLE late (id int PRIMARY KEY);
CREATE TABLE no_key (id int);
CREATE TABLE deferred (id int PRIMARY KEY DEFERRABLE);
CREATE TABLE guarded (id int PRIMARY KEY);
ALTER TABLE guarded ENABLE ROW LEVEL SECURITY;
CREATE TABLE unreadable (id int PRIMARY KEY);
CREATE TABLE filtered (id int PRIMARY KEY);
CREATE UNLOGGED TABLE scratch (id int PRIMARY KEY);
CREATE VIEW a_view AS SELECT 1 AS id;
"#;

fn stream(role: &str, tables: &[&str]) -> Outcome<Setup> {
    let tables: Result<Vec<_>, _> = tables.iter().map(|t| TableName::new(SCHEMA, *t)).collect();
    Ok(Setup::new(
        Identifier::new(role)?,
        Identifier::new("the \"stream\"")?,
        tables?,
    )?)
}

async fn run(admin: &PgConnectOptions, sql: String) -> Outcome {
    let mut conn = PgConnection::connect_with(admin).await?;
    conn.execute(AssertSqlSafe(sql)).await?;
    conn.close().await?;
    Ok(())
}

/// Asks as the stream's role, the way a caller does.
async fn ask(admin: &PgConnectOptions, setup: &Setup) -> Outcome<Report> {
    let options = admin
        .clone()
        .username(setup.role.as_str())
        .password(PASSWORD);
    let mut conn = PgConnection::connect_with(&options).await?;
    conn.execute(facts::BEGIN).await?;
    let (publication, schemas, tables) = facts::params(setup);
    let answer: String = sqlx::query_scalar(facts::QUERY)
        .bind(publication)
        .bind(schemas)
        .bind(tables)
        .fetch_one(&mut conn)
        .await?;
    conn.execute("ROLLBACK").await?;
    conn.close().await?;
    Ok(check(setup, &Facts::parse(setup, &answer)?))
}

/// What was found about the role, the publication and the tables; the server's settings are left out.
fn found(report: &Report) -> Vec<(Option<&str>, Code)> {
    report
        .findings
        .iter()
        .filter(|f| {
            f.table.is_some()
                || matches!(
                    f.code,
                    Code::RoleCannotReplicate
                        | Code::PublicationMissing
                        | Code::PublicationPartial
                        | Code::PublicationNoTruncate
                        | Code::CannotCreatePublication
                )
        })
        .map(|f| (f.table.as_ref().map(|t| t.table.as_str()), f.code))
        .collect()
}

/// A database with [`TABLES`] and a role of the test's own, which belongs to the whole server: it is dropped however
/// the test ends.
async fn with_source<F, Fut>(test: F) -> Outcome
where
    F: FnOnce(PgConnectOptions, String) -> Fut,
    Fut: Future<Output = Outcome> + Send + 'static,
{
    let db = TestDb::empty().await?;
    let role = db.name.replace("krishiv_test_", "cdc-");
    let admin = db.admin_options();
    run(&admin, TABLES.to_owned()).await?;
    let ended = tokio::spawn(test(admin.clone(), role.clone())).await;
    let quoted = Identifier::new(&*role)?.quoted();
    if role_exists(&admin, &role).await? {
        run(
            &admin,
            format!("DROP OWNED BY {quoted} CASCADE; DROP ROLE {quoted}"),
        )
        .await?;
    }
    ended?
}

async fn role_exists(admin: &PgConnectOptions, role: &str) -> Outcome<bool> {
    let mut conn = PgConnection::connect_with(admin).await?;
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(role)
            .fetch_one(&mut conn)
            .await?,
    )
}

fn filled(script: &str) -> String {
    script.replace(script::PASSWORD_PLACE, &format!("'{PASSWORD}'"))
}

#[tokio::test]
async fn the_check_accepts_what_the_script_makes_and_names_the_rest() -> Outcome {
    with_source(|admin, role| async move {
        let published = ["Orders", "whole_row", "by_day"];
        let first = stream(&role, &published)?;
        run(&admin, filled(&script::setup(&first, true))).await?;
        assert_eq!(found(&ask(&admin, &first).await?), []);

        let quoted = first.role.quoted();
        run(
            &admin,
            format!(
                r#"SET search_path = "sa""les's";
                GRANT SELECT ON late, no_key, deferred, guarded, filtered, scratch, a_view TO {quoted};
                ALTER PUBLICATION "the ""stream""" ADD TABLE filtered WHERE (id > 0)"#
            ),
        )
        .await?;
        let all = stream(
            &role,
            &[
                "Orders",
                "late",
                "no_key",
                "deferred",
                "guarded",
                "unreadable",
                "filtered",
                "scratch",
                "a_view",
                "orders",
            ],
        )?;
        let report = ask(&admin, &all).await?;
        assert_eq!(
            found(&report),
            [
                (Some("late"), Code::NotPublished),
                (Some("no_key"), Code::NoReplicaIdentity),
                (Some("no_key"), Code::NotPublished),
                (Some("deferred"), Code::NoReplicaIdentity),
                (Some("deferred"), Code::NotPublished),
                (Some("guarded"), Code::RowSecurity),
                (Some("guarded"), Code::NotPublished),
                (Some("unreadable"), Code::NotReadable),
                (Some("unreadable"), Code::NotPublished),
                (Some("filtered"), Code::PartlyPublished),
                (Some("scratch"), Code::NotATable),
                (Some("a_view"), Code::NotATable),
                (Some("orders"), Code::TableMissing),
            ]
        );

        // The statements in the report mend what they can, and name nothing else.
        run(&admin, report.add_tables.ok_or("no statements")?).await?;
        let mended = stream(&role, &["Orders", "late", "unreadable"])?;
        assert_eq!(found(&ask(&admin, &mended).await?), []);
        let left = ask(&admin, &all).await?;
        assert_eq!(left.add_tables, None);

        run(
            &admin,
            r#"ALTER PUBLICATION "the ""stream""" SET (publish_via_partition_root = false, publish = 'insert')"#
                .to_owned(),
        )
        .await?;
        assert_eq!(
            found(&ask(&admin, &first).await?),
            [
                (None, Code::PublicationPartial),
                (Some("by_day"), Code::PartitionNames)
            ]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_script_that_stops_leaves_nothing_behind() -> Outcome {
    with_source(|admin, role| async move {
        let good = stream(&role, &["Orders"])?;
        let as_it_stands = run(&admin, script::setup(&good, true)).await;
        assert!(as_it_stands.is_err(), "the password is not filled in");
        assert!(!role_exists(&admin, &role).await?);

        for table in ["no_key", "deferred"] {
            let bad = stream(&role, &["Orders", table])?;
            let stopped = run(&admin, filled(&script::setup(&bad, true))).await;
            let said = stopped.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(
                said.contains("no primary key or replica identity"),
                "{said}"
            );
            assert!(said.contains(table) && !said.contains("Orders"), "{said}");
            assert!(!role_exists(&admin, &role).await?);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_role_that_makes_its_own_publication_is_told_what_it_lacks() -> Outcome {
    with_source(|admin, role| async move {
        let mut managed = stream(&role, &["Orders"])?;
        run(
            &admin,
            format!(
                "CREATE ROLE {} LOGIN PASSWORD '{PASSWORD}'",
                managed.role.quoted()
            ),
        )
        .await?;
        let database = admin.get_database().ok_or("no database")?;
        managed.ownership = Ownership::Managed {
            database: Identifier::new(database)?,
        };
        assert_eq!(
            found(&ask(&admin, &managed).await?),
            [
                (None, Code::RoleCannotReplicate),
                (None, Code::CannotCreatePublication),
                (Some("Orders"), Code::NotReadable),
                (Some("Orders"), Code::NotOwned),
            ]
        );
        run(&admin, script::setup(&managed, false)).await?;
        let role = managed.role.quoted();
        run(
            &admin,
            format!(
                r#"ALTER ROLE {role} REPLICATION; ALTER TABLE "sa""les's"."Orders" OWNER TO {role}"#
            ),
        )
        .await?;
        assert_eq!(found(&ask(&admin, &managed).await?), []);
        Ok(())
    })
    .await
}
