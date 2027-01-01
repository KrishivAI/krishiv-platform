// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Datasets that read a database or a Kafka cluster through a connection, with the grants of the database.

use std::error::Error;

use krishiv_platform_pipelines::seams::{DatasetClass, DatasetKind, Member, Source};
use krishiv_platform_pipelines::slot_seams::ChangeRead;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use super::{TestResult, UNSUPPORTED, World, dataset, refusal_of};

impl World {
    /// A world whose caller and pipeline owner are members of the workspace, without a grant.
    async fn with_people() -> Result<Self, Box<dyn Error>> {
        let world = Self::new().await?;
        let people = [world.caller.principal_id, world.subject.owner];
        world.team(&people).await?;
        let mut tx = world.tx().await?;
        for who in people {
            sqlx::query(
                "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
                 VALUES ($1, $2, $3, $3)",
            )
            .bind(world.subject.org_id)
            .bind(world.subject.workspace_id)
            .bind(who)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(world)
    }

    /// A connection `name` of someone else.
    async fn connection(&self, name: &str, kind: &str) -> Result<Uuid, Box<dyn Error>> {
        let (id, maker) = (Uuid::new_v4(), Uuid::new_v4());
        self.team(&[maker]).await?;
        let mut tx = self.tx().await?;
        sqlx::query(
            "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, owner_id, \
                                      database_identity, created_by) \
             VALUES ($1, $2, $3, $4, $4, $5, '{}', $6, $4, $6)",
        )
        .bind(self.subject.org_id)
        .bind(self.subject.workspace_id)
        .bind(id)
        .bind(name)
        .bind(kind)
        .bind(maker)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn let_use(&self, who: Uuid, connection: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'connection', $3, 'USE', '', $4, $4)",
        )
        .bind(self.subject.org_id)
        .bind(self.subject.workspace_id)
        .bind(connection.to_string())
        .bind(who)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Changes the one connection `id` with `sql`, which has it as `$1`.
    async fn change(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        let done = sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        assert_eq!(done.rows_affected(), 1, "{sql}");
        Ok(())
    }

    async fn not_held(&self, sources: &[Source]) -> Result<ApiError, Box<dyn Error>> {
        refusal_of(self.hold(sources).await?)
    }
}

/// The dataset `main.sales.out`, which reads through `connection`.
fn through(connection: &str) -> Member {
    Member {
        kind: DatasetKind::StreamingTable,
        connections: vec![connection.to_owned()],
        ..dataset("main.sales.out", &[])
    }
}

/// The same, which follows the changes of a table.
fn following(connection: &str) -> Member {
    Member {
        changes: vec![ChangeRead {
            connection: connection.to_owned(),
            object: "public.orders".to_owned(),
            mode: "snapshot_then_changes".to_owned(),
            publication: None,
        }],
        ..through(connection)
    }
}

#[tokio::test]
async fn a_connection_is_a_source_once_for_a_caller_who_may_use_it() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("shop", "postgres").await?;
    world.let_use(world.caller.principal_id, id).await?;
    let found = world.resolve(vec![following("shop")]).await?;
    let [source] = found.as_slice() else {
        return Err(format!("one source, not {found:?}").into());
    };
    assert_eq!(source.connection_id, Some(id));
    assert_eq!(source.table_id, None);
    assert_eq!(source.path, None);
    assert_eq!(
        (source.dataset.as_str(), source.name.as_str()),
        ("main.sales.out", "shop")
    );

    // The engine may name only the change read, and may list the connection among the reads as well.
    let bare = Member {
        connections: Vec::new(),
        ..following("shop")
    };
    assert_eq!(world.resolve(vec![bare]).await?, found);
    let listed = Member {
        reads: vec!["shop".to_owned()],
        ..following("shop")
    };
    assert_eq!(world.resolve(vec![listed]).await?, found);
    Ok(())
}

#[tokio::test]
async fn a_connection_without_a_grant_looks_like_one_that_is_not_there() -> TestResult {
    let world = World::with_people().await?;
    world.connection("shop", "postgres").await?;
    let hidden = world.refused_run(vec![following("shop")]).await?;
    assert_eq!(hidden.code(), ErrorCode::NotFound);
    assert_eq!(hidden.message(), "The connection `shop` was not found.");
    let absent = world.refused_run(vec![following("gone")]).await?;
    assert_eq!(absent.code(), ErrorCode::NotFound);
    assert_eq!(absent.message(), "The connection `gone` was not found.");
    assert_eq!(absent.class(), hidden.class());
    Ok(())
}

#[tokio::test]
async fn an_organization_admin_does_not_read_through_a_connection_by_that_role() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("shop", "postgres").await?;
    let me = world.caller.principal_id;
    let mut tx = world.db.store.organization(world.subject.org_id).await?;
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(world.subject.org_id)
    .bind(me)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let error = world.refused_run(vec![following("shop")]).await?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    // With the grant that anyone needs, the same person may.
    world.let_use(me, id).await?;
    assert_eq!(world.resolve(vec![following("shop")]).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn the_pipelines_owner_needs_the_connection_too() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("shop", "postgres").await?;
    world.let_use(world.caller.principal_id, id).await?;
    let sources = world.resolve(vec![following("shop")]).await?;
    let error = world.not_held(&sources).await?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    world.let_use(world.subject.owner, id).await?;
    world.hold(&sources).await??;
    Ok(())
}

#[tokio::test]
async fn a_connection_that_went_or_was_replaced_since_the_plan_is_not_held() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("shop", "postgres").await?;
    for who in [world.caller.principal_id, world.subject.owner] {
        world.let_use(who, id).await?;
    }
    let sources = world.resolve(vec![following("shop")]).await?;
    world.hold(&sources).await??;

    // Another connection has the name now, which the owner may use as well.
    world
        .change(
            "UPDATE connections SET name = 'old', name_key = 'old' WHERE id = $1",
            id,
        )
        .await?;
    let other = world.connection("shop", "postgres").await?;
    world.let_use(world.subject.owner, other).await?;
    let error = world.not_held(&sources).await?;
    assert_eq!(error.code(), ErrorCode::NotFound);

    for gone in [id, other] {
        world
            .change("DELETE FROM connections WHERE id = $1", gone)
            .await?;
    }
    let error = world.not_held(&sources).await?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    Ok(())
}

#[tokio::test]
async fn kafka_is_read_but_has_no_changes_to_follow_and_a_store_is_no_source() -> TestResult {
    let world = World::with_people().await?;
    let me = world.caller.principal_id;
    for (name, kind) in [("bus", "kafka"), ("files", "s3")] {
        let id = world.connection(name, kind).await?;
        world.let_use(me, id).await?;
    }
    assert_eq!(world.resolve(vec![through("bus")]).await?.len(), 1);
    for member in [following("bus"), through("files")] {
        let error = world.refused_run(vec![member]).await?;
        assert_eq!(error.code(), ErrorCode::InvalidRequest);
        assert_eq!(error.class(), Some(UNSUPPORTED));
    }
    Ok(())
}

#[tokio::test]
async fn a_sink_that_writes_through_a_connection_is_refused() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("bus", "kafka").await?;
    world.let_use(world.caller.principal_id, id).await?;
    let sink = Member {
        kind: DatasetKind::Sink,
        ..through("bus")
    };
    let error = world.refused_run(vec![sink]).await?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert_eq!(error.class(), Some(UNSUPPORTED));
    Ok(())
}

#[tokio::test]
async fn a_connection_named_like_a_table_hides_no_table() -> TestResult {
    let world = World::with_people().await?;
    let id = world.connection("main.sales.raw", "postgres").await?;
    world.let_use(world.caller.principal_id, id).await?;
    let member = Member {
        reads: vec!["main.sales.raw".to_owned()],
        ..through("main.sales.raw")
    };
    // There is no such table, and the connection does not stand in for it.
    let error = world.refused_run(vec![member.clone()]).await?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    assert_eq!(error.message(), "`main.sales.raw` was not found.");
    let table = world.table("main.sales.raw", Uuid::new_v4()).await?;
    let found = world.resolve(vec![member]).await?;
    assert!(found.iter().any(|s| s.table_id == Some(table)), "{found:?}");
    assert!(
        found.iter().any(|s| s.connection_id == Some(id)),
        "{found:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_removed_dataset_needs_its_connection_no_more() -> TestResult {
    let world = World::with_people().await?;
    world.connection("shop", "postgres").await?;
    let removed = Member {
        class: DatasetClass::Removed,
        ..following("shop")
    };
    assert_eq!(world.resolve(vec![removed]).await?, []);
    Ok(())
}
