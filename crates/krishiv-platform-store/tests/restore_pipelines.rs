// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pipelines that wait after a restore, over a real Postgres: who may start again, and what stays as it is.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::restore::pipelines::{marked, start};
use krishiv_platform_store::restore::{self, Restored};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Two workspaces with one marked pipeline each, and an ended run of the first whose ask is not closed. The ask went to
/// a compute with one stopped member.
struct Rig {
    db: TestDb,
    admin: PgConnection,
    owner: PgConnection,
    /// The pipeline of the first workspace, whose organization, workspace, compute and member have this id too.
    first: Uuid,
    second: Uuid,
}

impl Rig {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut admin = db.connect_admin().await?;
        // References are not checked, so a row needs no others.
        sqlx::query("SET session_replication_role = replica")
            .execute(&mut admin)
            .await?;
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        for (id, name) in [(first, "one"), (second, "two")] {
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key) VALUES ($1, $1, $2, $2)",
            )
            .bind(id)
            .bind(name)
            .execute(&mut admin)
            .await?;
            sqlx::query(
                "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                 current_version_id, created_by, update_generation, writer_unproven, takeover_update_id) \
                 VALUES ($1, $1, $1, 'sales', 'sales', $1, $1::text, $1, $1, 7, true, $1)",
            )
            .bind(id)
            .execute(&mut admin)
            .await?;
        }
        let mut rig = Self {
            owner: db.connect(Role::Owner).await?,
            db,
            admin,
            first,
            second,
        };
        for statement in [
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, \
             requested_by, request_id, engine_run_id, asked_at, ended_at) \
             VALUES ($1, $1, $1, $1, $1, 'cancelled', 'manual', $1, $1, 'r1', now(), now())",
            "INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id, \
             compute_generation, outcome, engine_run_id) \
             SELECT $1, $1, $1, $1, $1, 7, $1, (extract(epoch FROM now()) * 1000000)::bigint, 'started', 'r1'",
        ] {
            rig.sql(statement).await?;
        }
        rig.member().await?;
        Ok(rig)
    }

    /// The compute `etl` and its stopped member, with only the columns that have no default.
    async fn member(&mut self) -> TestResult {
        for (table, own) in [
            ("computes", "'name', 'etl'"),
            (
                "compute_members",
                "'compute_id', $1::uuid, 'state', 'stopped', 'created_at', now() - interval '1 hour'",
            ),
        ] {
            seed(&mut self.admin, table, own, self.first).await?;
        }
        Ok(())
    }

    /// Runs `statement` with the first pipeline's id.
    async fn sql(&mut self, statement: &'static str) -> TestResult {
        let done = sqlx::query(statement)
            .bind(self.first)
            .execute(&mut self.admin)
            .await?;
        assert!(done.rows_affected() > 0, "{statement}");
        Ok(())
    }

    /// Mark, takeover, token and the outcomes of the asks of `pipeline`.
    async fn state(&mut self, pipeline: Uuid) -> Result<String, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT concat_ws(' ', writer_unproven, takeover_update_id IS NOT NULL, update_generation, \
             (SELECT string_agg(outcome || ':' || (closed_at IS NOT NULL), ',') FROM update_asks a \
              WHERE a.pipeline_id = p.id)) FROM pipelines p WHERE id = $1",
        )
        .bind(pipeline)
        .fetch_one(&mut self.admin)
        .await
    }

    async fn records(&mut self) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT concat_ws(' ', workspace_id, action, object_name, outcome, client, details->>'via', \
             details->>'asks_closed') FROM audit_records ORDER BY at",
        )
        .fetch_all(&mut self.admin)
        .await
    }

    /// The first pipeline is refused with `why`, and nothing changed.
    async fn refused(&mut self, why: &str) -> TestResult {
        let before = self.state(self.first).await?;
        let answer = start(&mut self.owner, self.first).await;
        assert!(
            matches!(&answer, Err(StoreError::Refused(text)) if text.contains(why)),
            "{why}: {answer:?}"
        );
        assert_eq!(self.state(self.first).await?, before);
        assert!(self.records().await?.is_empty());
        self.forced().await
    }

    /// The policies are in force for the owner.
    async fn forced(&mut self) -> TestResult {
        let unforced: Vec<String> = sqlx::query_scalar(
            "SELECT relname::text FROM pg_class WHERE relnamespace = 'public'::regnamespace \
             AND relrowsecurity AND NOT relforcerowsecurity",
        )
        .fetch_all(&mut self.admin)
        .await?;
        assert_eq!(unforced, Vec::<String>::new());
        Ok(())
    }
}

/// A row of `table` whose columns without a default have `id` or a word that fits, except the ones named in `own`
/// (pairs of a `jsonb_build_object`, where `$1` is `id`).
async fn seed(admin: &mut PgConnection, table: &str, own: &str, id: Uuid) -> TestResult {
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name::text, data_type::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = $1 AND is_nullable = 'NO' AND column_default IS NULL",
    )
    .bind(table)
    .fetch_all(&mut *admin)
    .await?;
    let mut fill = serde_json::Map::new();
    for (column, kind) in columns {
        let value = match kind.as_str() {
            "uuid" => id.to_string().into(),
            "boolean" => false.into(),
            "bigint" | "integer" | "smallint" => 1.into(),
            "jsonb" => serde_json::json!({}),
            "timestamp with time zone" => Timestamp::now().to_string().into(),
            _ => "x".into(),
        };
        fill.insert(column, value);
    }
    let names: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT jsonb_object_keys($2::text::jsonb || jsonb_build_object({own})) WHERE $1::uuid IS NOT NULL"
    )))
    .bind(id)
    .bind(serde_json::Value::Object(fill.clone()).to_string())
    .fetch_all(&mut *admin)
    .await?;
    let names = names.join(", ");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {table} ({names}) SELECT {names} FROM jsonb_populate_record(NULL::{table}, \
         $2::text::jsonb || jsonb_build_object({own})) WHERE $1::uuid IS NOT NULL"
    )))
    .bind(id)
    .bind(serde_json::Value::Object(fill).to_string())
    .execute(admin)
    .await
    .map_err(|e| format!("{table}: {e}"))?;
    Ok(())
}

#[tokio::test]
async fn one_pipeline_starts_again_and_its_neighbour_still_waits() -> TestResult {
    let mut rig = Rig::new().await?;
    let names: Vec<String> = marked(&mut rig.owner)
        .await?
        .into_iter()
        .map(|pipeline| pipeline.name)
        .collect();
    assert_eq!(names, ["one.sales", "two.sales"]);

    assert!(start(&mut rig.owner, rig.first).await?);
    // The token stays: it never falls, and the next run takes a higher one.
    assert_eq!(rig.state(rig.first).await?, "f f 7 stopped:true");
    assert_eq!(rig.state(rig.second).await?, "t t 7");
    let record = format!(
        "{} pipeline.confirm_stopped sales allowed cli platformd restore 1",
        rig.first
    );
    assert_eq!(rig.records().await?, [record]);
    rig.forced().await?;

    assert!(!start(&mut rig.owner, rig.first).await?, "it waits no more");
    assert!(!start(&mut rig.owner, Uuid::now_v7()).await?, "no such one");
    assert_eq!(rig.records().await?.len(), 1);
    let left = marked(&mut rig.owner).await?;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, rig.second);
    rig.forced().await
}

#[tokio::test]
async fn nothing_starts_while_the_install_is_held() -> TestResult {
    let mut rig = Rig::new().await?;
    let now = Timestamp::now();
    restore::begin(
        &mut rig.owner,
        Restored {
            taken_at: now,
            restored_at: now,
            keep_tokens: false,
        },
    )
    .await?;
    rig.refused("restore release").await?;
    sqlx::query("UPDATE restore_epoch SET released_at = now()")
        .execute(&mut rig.admin)
        .await?;
    assert!(start(&mut rig.owner, rig.first).await?);
    Ok(())
}

#[tokio::test]
async fn a_run_that_may_be_alive_refuses_the_start() -> TestResult {
    let mut rig = Rig::new().await?;
    rig.sql("UPDATE updates SET ended_at = NULL, state = 'running' WHERE id = $1")
        .await?;
    rig.refused("under way").await?;
    rig.sql("UPDATE updates SET ended_at = now(), state = 'cancelled' WHERE id = $1")
        .await?;

    for (alive, over) in [
        (
            "UPDATE compute_members SET state = 'running' WHERE id = $1",
            "UPDATE compute_members SET state = 'stopped' WHERE id = $1",
        ),
        (
            "UPDATE compute_members SET backend_ref = 'pid-1' WHERE id = $1",
            "UPDATE compute_members SET backend_ref = NULL WHERE id = $1",
        ),
    ] {
        rig.sql(alive).await?;
        rig.refused("the compute etl").await?;
        // A run of an older version has no ask and names its compute itself.
        rig.sql(
            "UPDATE update_asks SET closed_at = now(), outcome = 'ended' WHERE pipeline_id = $1",
        )
        .await?;
        rig.sql(
            "UPDATE updates SET compute_id = $1, \
             compute_generation = (extract(epoch FROM now()) * 1000000)::bigint WHERE id = $1",
        )
        .await?;
        rig.refused("the compute etl").await?;
        rig.sql(
            "UPDATE update_asks SET closed_at = NULL, outcome = 'started' WHERE pipeline_id = $1",
        )
        .await?;
        rig.sql("UPDATE updates SET compute_id = NULL WHERE id = $1")
            .await?;
        rig.sql(over).await?;
    }

    // A member that was made after the ask cannot have got it.
    rig.sql(
        "UPDATE compute_members SET state = 'running', created_at = now() + interval '1 hour' WHERE id = $1",
    )
    .await?;
    assert!(start(&mut rig.owner, rig.first).await?);
    Ok(())
}

/// The object of a stopped member that could not be deleted may still run, until the sweep says that it is gone.
#[tokio::test]
async fn an_object_that_was_not_removed_refuses_the_start() -> TestResult {
    let mut rig = Rig::new().await?;
    let first = rig.first;
    seed(
        &mut rig.admin,
        "compute_events",
        "'member_id', $1::uuid, 'reason', 'MemberObjectOrphaned'",
        first,
    )
    .await?;
    rig.refused("the compute etl").await?;
    rig.sql("UPDATE compute_events SET reason = 'MemberOrphanRemoved' WHERE member_id = $1")
        .await?;
    assert!(start(&mut rig.owner, rig.first).await?);
    Ok(())
}

#[tokio::test]
async fn two_commands_at_once_start_it_once() -> TestResult {
    let mut rig = Rig::new().await?;
    let mut other = rig.db.connect(Role::Owner).await?;
    let first = rig.first;
    let (one, two) = tokio::join!(start(&mut rig.owner, first), start(&mut other, first));
    assert_ne!(one?, two?, "one of them finds it marked");
    assert_eq!(rig.records().await?.len(), 1);
    rig.forced().await
}
