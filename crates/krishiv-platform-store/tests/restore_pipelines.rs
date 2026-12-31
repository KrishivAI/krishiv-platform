// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pipelines that wait after a restore, over a real Postgres: who may start again, and what stays as it is.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::restore::pipelines::{Marked, marked, start};
use krishiv_platform_store::restore::{self, Restored};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The pipeline `id` of the workspace that has the same id.
fn of(id: Uuid) -> Marked {
    Marked {
        org: id,
        workspace: id,
        id,
        name: String::new(),
    }
}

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
        // A table that a command left locked fails the test and does not hang it.
        sqlx::query("SET lock_timeout = '20s'")
            .execute(&mut admin)
            .await?;
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        for (id, name) in [(first, "one"), (second, "two")] {
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ($1, $1, $2, $2, $2, 'local')",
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
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $1, $1, 'etl', 'etl', repeat('a', 26), 'server', 's', 'p', 'local', '4.0', $1, $1)",
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, created_at) \
             VALUES ($1, $1, $1, $1, 's', 'stopped', 'start', true, now() - interval '1 hour')",
        ] {
            rig.sql(statement).await?;
        }
        Ok(rig)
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
        let answer = start(&mut self.owner, &of(self.first)).await;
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

#[tokio::test]
async fn one_pipeline_starts_again_and_its_neighbour_still_waits() -> TestResult {
    let mut rig = Rig::new().await?;
    let names: Vec<String> = marked(&mut rig.owner)
        .await?
        .into_iter()
        .map(|pipeline| pipeline.name)
        .collect();
    assert_eq!(names, ["one.sales", "two.sales"]);

    assert!(start(&mut rig.owner, &of(rig.first)).await?);
    // The token stays: it never falls, and the next run takes a higher one.
    assert_eq!(rig.state(rig.first).await?, "f f 7 stopped:true");
    assert_eq!(rig.state(rig.second).await?, "t t 7");
    let record = format!(
        "{} pipeline.confirm_stopped sales allowed cli platformd restore 1",
        rig.first
    );
    assert_eq!(rig.records().await?, [record]);
    rig.forced().await?;

    assert!(
        !start(&mut rig.owner, &of(rig.first)).await?,
        "it waits no more"
    );
    assert!(
        !start(&mut rig.owner, &of(Uuid::now_v7())).await?,
        "no such one"
    );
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
    assert!(start(&mut rig.owner, &of(rig.first)).await?);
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
            "UPDATE compute_members SET backend_ref = '{}' WHERE id = $1",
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
    assert!(start(&mut rig.owner, &of(rig.first)).await?);
    Ok(())
}

/// The object of a stopped member that could not be deleted may still run, until the sweep says that it is gone.
#[tokio::test]
async fn an_object_that_was_not_removed_refuses_the_start() -> TestResult {
    let mut rig = Rig::new().await?;
    rig.sql(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
         message, actor, at) VALUES ($1, $1, $1, $1, 'etl', $1, 1, 'MemberObjectOrphaned', '', 'system', now())",
    )
    .await?;
    rig.refused("the compute etl").await?;
    // The sweep adds a record of its own. One about another member, or from before the failure, says nothing.
    rig.sql(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
         message, actor, at) VALUES \
         ($1, $1, gen_random_uuid(), $1, 'etl', gen_random_uuid(), 2, 'MemberOrphanRemoved', '', 'system', now()), \
         ($1, $1, gen_random_uuid(), $1, 'etl', $1, 3, 'MemberOrphanRemoved', '', 'system', now() - interval '1 day')",
    )
    .await?;
    rig.refused("the compute etl").await?;
    rig.sql(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
         message, actor, at) \
         VALUES ($1, $1, gen_random_uuid(), $1, 'etl', $1, 4, 'MemberOrphanRemoved', '', 'system', now())",
    )
    .await?;
    assert!(start(&mut rig.owner, &of(rig.first)).await?);
    Ok(())
}

/// How many runs of the first pipeline are not settled, and how many datasets they hold.
const LEFT: &str = "SELECT concat_ws(' ', (SELECT count(*) FROM updates WHERE pipeline_id = $1 AND settled_at IS NULL), \
     (SELECT count(*) FROM dataset_holds h JOIN updates u ON u.id = h.update_id WHERE u.pipeline_id = $1))";

/// A run that took its datasets and was ended by the restore before it asked the engine for anything.
#[tokio::test]
async fn a_run_that_never_asked_holds_nothing_after_the_start() -> TestResult {
    let mut rig = Rig::new().await?;
    rig.sql("DELETE FROM update_asks WHERE pipeline_id = $1")
        .await?;
    rig.sql("UPDATE updates SET asked_at = NULL, engine_run_id = NULL WHERE id = $1")
        .await?;
    rig.sql("INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) VALUES ($1, $1, $1, $1)")
        .await?;
    assert!(start(&mut rig.owner, &of(rig.first)).await?);
    let left: String = sqlx::query_scalar(LEFT)
        .bind(rig.first)
        .fetch_one(&mut rig.admin)
        .await?;
    assert_eq!(left, "0 0");
    rig.forced().await
}

/// A start of an older version that got no answer: no ask, no run of the engine and no compute is stored.
#[tokio::test]
async fn an_unanswered_start_of_an_older_version_is_settled() -> TestResult {
    let mut rig = Rig::new().await?;
    rig.sql("DELETE FROM update_asks WHERE pipeline_id = $1")
        .await?;
    rig.sql("UPDATE updates SET engine_run_id = NULL WHERE id = $1")
        .await?;
    // It may be on any compute that was up then.
    rig.sql("UPDATE compute_members SET state = 'running' WHERE id = $1")
        .await?;
    rig.refused("the compute etl").await?;
    // One that came up later cannot have got it.
    rig.sql("UPDATE compute_members SET created_at = now() + interval '1 hour' WHERE id = $1")
        .await?;
    assert!(start(&mut rig.owner, &of(rig.first)).await?);
    let left: String = sqlx::query_scalar(LEFT)
        .bind(rig.first)
        .fetch_one(&mut rig.admin)
        .await?;
    assert_eq!(left, "0 0");
    Ok(())
}

/// The id of a pipeline is unique only in its workspace: the word for one says nothing about the other.
#[tokio::test]
async fn a_pipeline_of_another_workspace_with_the_same_id_still_waits() -> TestResult {
    let mut rig = Rig::new().await?;
    // The second workspace's pipeline, its run and the run's ask have the first one's id.
    let (first, second) = (rig.first, rig.second);
    for statement in [
        "UPDATE pipelines SET id = $1 WHERE id = $2",
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, requested_by, \
         request_id, engine_run_id, asked_at, ended_at) \
         VALUES ($2, $2, $1, $1, $1, 'cancelled', 'manual', $1, $1, 'r1', now(), now())",
        "INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id, \
         compute_generation, outcome, engine_run_id) VALUES ($2, $2, $1, $1, $1, 7, $1, 1, 'started', 'r1')",
        "INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id) VALUES ($2, $2, $1, $1)",
    ] {
        sqlx::query(statement)
            .bind(first)
            .bind(second)
            .execute(&mut rig.admin)
            .await?;
    }
    assert!(start(&mut rig.owner, &of(first)).await?);
    let left = marked(&mut rig.owner).await?;
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].workspace, left[0].id), (second, first));
    let untouched: bool = sqlx::query_scalar(
        "SELECT (SELECT settled_at IS NULL FROM updates WHERE org_id = $1) \
         AND (SELECT closed_at IS NULL FROM update_asks WHERE org_id = $1) \
         AND EXISTS (SELECT 1 FROM dataset_holds WHERE org_id = $1)",
    )
    .bind(second)
    .fetch_one(&mut rig.admin)
    .await?;
    assert!(untouched);
    assert_eq!(rig.records().await?.len(), 1);
    assert!(start(&mut rig.owner, &left[0]).await?);
    assert_eq!(rig.records().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn two_commands_at_once_start_it_once() -> TestResult {
    let mut rig = Rig::new().await?;
    let mut other = rig.db.connect(Role::Owner).await?;
    let first = of(rig.first);
    let (one, two) = tokio::join!(start(&mut rig.owner, &first), start(&mut other, &first));
    assert_ne!(one?, two?, "one of them finds it marked");
    assert_eq!(rig.records().await?.len(), 1);
    rig.forced().await
}
