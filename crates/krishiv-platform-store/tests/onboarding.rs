// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The onboarding state (AO1-2): each step turns done only when its record is written, a caller sees only their
//! own MCP steps, and another workspace's records are invisible; `data_connected` is the workspace's
//! `installed` sample (AO1-5).

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_store::onboarding::{OnboardingState, StepName, onboarding_state, setup_done};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ME: &str = "prn_me";
const OTHER: &str = "prn_other";

/// An organization with two workspaces.
async fn organization(store: &Store) -> Result<(Uuid, Uuid, Uuid), Box<dyn Error>> {
    let (org, a, b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for ws in [a, b] {
        // A router name is one workspace's in a region, so each fixture draws its own.
        let label = format!("w{}", ws.simple());
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok((org, a, b))
}

/// Writes one audit record as the application role in the workspace and returns its time.
async fn record(
    store: &Store,
    (org, ws): (Uuid, Uuid),
    principal: &str,
    action: &str,
    outcome: &str,
    state: Option<&str>,
) -> Result<Timestamp, Box<dyn Error>> {
    let mut tx = store.workspace(org, ws).await?;
    let details = state.map(|s| format!(r#"{{"state": "{s}"}}"#));
    let us: i64 = sqlx::query_scalar(
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, action, outcome, \
         reason_class, details) \
         VALUES ($1, $2, clock_timestamp(), gen_random_uuid(), 'platform', $3, $4, $5, \
         CASE WHEN $5 = 'failed' THEN 'INTERNAL' END, $6::text::jsonb) \
         RETURNING (extract(epoch FROM at) * 1000000)::bigint",
    )
    .bind(org)
    .bind(ws)
    .bind(principal)
    .bind(action)
    .bind(outcome)
    .bind(details)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Timestamp::from_microsecond(us)?)
}

async fn state(
    store: &Store,
    (org, ws): (Uuid, Uuid),
    principal: &str,
) -> Result<OnboardingState, Box<dyn Error>> {
    let mut tx = store.workspace(org, ws).await?;
    let state = onboarding_state(&mut tx, principal).await?;
    tx.rollback().await?;
    Ok(state)
}

/// The time of one step, `None` while it is not done.
fn at(state: &OnboardingState, step: StepName) -> Option<Timestamp> {
    let found = state.steps.iter().find(|s| s.step == step);
    assert!(found.is_some(), "{} is a step", step.as_str());
    found.and_then(|s| s.at)
}

#[tokio::test]
async fn each_step_turns_done_only_when_its_record_is_written() -> TestResult {
    let db = TestDb::new().await?;
    let (org, a, _) = organization(&db.store).await?;
    let ws = (org, a);

    let s = state(&db.store, ws, ME).await?;
    assert_eq!(s.workspace_id, a);
    assert_eq!(
        s.steps.iter().map(|s| s.step.as_str()).collect::<Vec<_>>(),
        [
            "installed",
            "organization",
            "mcp_connected",
            "data_connected",
            "first_query"
        ]
    );
    assert_eq!(
        s.steps.iter().map(|s| s.done()).collect::<Vec<_>>(),
        [false, true, false, false, false],
        "a fresh workspace: only the organization row exists"
    );

    // installed: init's identity row (I11), at its set_at.
    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, org, None, None).await?;
    tx.commit().await?;
    let s = state(&db.store, ws, ME).await?;
    let mut admin = db.connect_admin().await?;
    let set_at: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM set_at) * 1000000)::bigint FROM install_settings WHERE key = 'org_id'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        at(&s, StepName::Installed),
        Some(Timestamp::from_microsecond(set_at)?)
    );

    // mcp_connected: a denied issue, and another person's, leave it not done; the caller's turns it done.
    record(&db.store, ws, ME, "mcp_token.issue", "denied", None).await?;
    record(&db.store, ws, OTHER, "mcp_token.issue", "allowed", None).await?;
    record(&db.store, ws, ME, "mcp_token.revoke", "allowed", None).await?;
    assert_eq!(
        at(&state(&db.store, ws, ME).await?, StepName::McpConnected),
        None
    );
    let issued = record(&db.store, ws, ME, "mcp_token.issue", "allowed", None).await?;
    record(&db.store, ws, ME, "mcp_token.issue", "allowed", None).await?;
    let s = state(&db.store, ws, ME).await?;
    assert_eq!(
        at(&s, StepName::McpConnected),
        Some(issued),
        "the earliest issue"
    );
    assert_eq!(at(&s, StepName::FirstQuery), None);

    // first_query: a failed statement, one not finished and another person's leave it not done.
    record(
        &db.store,
        ws,
        ME,
        "mcp_statement.run",
        "failed",
        Some("failed"),
    )
    .await?;
    record(
        &db.store,
        ws,
        ME,
        "mcp_statement.run",
        "allowed",
        Some("cancelled"),
    )
    .await?;
    record(&db.store, ws, ME, "mcp_statement.run", "allowed", None).await?;
    record(
        &db.store,
        ws,
        OTHER,
        "mcp_statement.run",
        "allowed",
        Some("finished"),
    )
    .await?;
    assert_eq!(
        at(&state(&db.store, ws, ME).await?, StepName::FirstQuery),
        None
    );
    let ran = record(
        &db.store,
        ws,
        ME,
        "mcp_statement.run",
        "allowed",
        Some("finished"),
    )
    .await?;
    record(
        &db.store,
        ws,
        ME,
        "mcp_statement.run",
        "allowed",
        Some("finished"),
    )
    .await?;
    let s = state(&db.store, ws, ME).await?;
    assert_eq!(
        at(&s, StepName::FirstQuery),
        Some(ran),
        "the earliest finished statement"
    );
    assert_eq!(
        at(&s, StepName::DataConnected),
        None,
        "no sample install or connection"
    );

    // The other person sees their own steps, not the caller's.
    let other = state(&db.store, ws, OTHER).await?;
    assert!(at(&other, StepName::McpConnected).is_some_and(|t| t < issued));
    assert!(at(&other, StepName::FirstQuery).is_some_and(|t| t < ran));
    let nobody = state(&db.store, ws, "prn_nobody").await?;
    assert_eq!(
        nobody.steps.iter().map(|s| s.done()).collect::<Vec<_>>(),
        [true, true, false, false, false]
    );
    Ok(())
}

/// Writes the workspace's sample install row in `state` (the install's own writer is the catalog's; here only the
/// row the step reads) and returns its `finished_at`. An `installed` row names a catalog, a schema and one live
/// table made here.
async fn sample(
    store: &Store,
    (org, ws): (Uuid, Uuid),
    state: &str,
) -> Result<Option<Timestamp>, Box<dyn Error>> {
    let mut tx = store.workspace(org, ws).await?;
    let made: Option<(Uuid, Uuid, Uuid)> = if state == "installed" {
        Some(
            sqlx::query_as(
                "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, \
                 created_by) VALUES ($1, $2, gen_random_uuid(), 'samples', 'samples', 'managed', $1, $1) \
                 RETURNING id), \
                 s AS (INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, \
                 created_by) SELECT $1, $2, gen_random_uuid(), id, 'tpch', 'tpch', $1, $1 FROM c RETURNING id) \
                 INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                 created_by) SELECT $1, $2, gen_random_uuid(), s.id, 'table', 'relation', 'nation', 'nation', $1, $1 \
                 FROM s RETURNING (SELECT id FROM c), schema_id, id",
            )
            .bind(org)
            .bind(ws)
            .fetch_one(&mut *tx)
            .await?,
        )
    } else {
        None
    };
    let us: Option<i64> = sqlx::query_scalar(
        "INSERT INTO sample_installs (org_id, workspace_id, state, operation_id, created_by, catalog_id, schema_id, \
         table_ids, error_class, finished_at) \
         VALUES ($1, $2, $3, gen_random_uuid(), gen_random_uuid(), $4, $5, $6, \
         CASE WHEN $3 = 'failed' THEN 'KRISHIV_SAMPLE_INSTALL_FAILED' END, \
         CASE WHEN $3 <> 'installing' THEN clock_timestamp() END) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET state = excluded.state, catalog_id = excluded.catalog_id, \
         schema_id = excluded.schema_id, table_ids = excluded.table_ids, error_class = excluded.error_class, \
         finished_at = excluded.finished_at \
         RETURNING (extract(epoch FROM finished_at) * 1000000)::bigint",
    )
    .bind(org)
    .bind(ws)
    .bind(state)
    .bind(made.map(|m| m.0))
    .bind(made.map(|m| m.1))
    .bind(made.map(|m| vec![m.2]).unwrap_or_default())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(us.map(Timestamp::from_microsecond).transpose()?)
}

#[tokio::test]
async fn data_connected_is_the_workspaces_installed_sample() -> TestResult {
    let db = TestDb::new().await?;
    let (org, a, b) = organization(&db.store).await?;
    for st in ["installing", "failed"] {
        sample(&db.store, (org, a), st).await?;
        let s = state(&db.store, (org, a), ME).await?;
        assert_eq!(at(&s, StepName::DataConnected), None, "a sample {st}");
    }
    let done = sample(&db.store, (org, a), "installed").await?;
    assert!(done.is_some());
    let s = state(&db.store, (org, a), ME).await?;
    assert_eq!(at(&s, StepName::DataConnected), done, "the install's end");
    let s = state(&db.store, (org, a), OTHER).await?;
    assert_eq!(
        at(&s, StepName::DataConnected),
        done,
        "the workspace's step, whoever clicked"
    );
    let s = state(&db.store, (org, b), ME).await?;
    assert_eq!(
        at(&s, StepName::DataConnected),
        None,
        "another workspace's sample"
    );

    // A person dropped the sample's tables: the sample is absent again, and so is the step.
    let mut tx = db.store.workspace(org, a).await?;
    sqlx::query(
        "UPDATE objects SET deleted_at = now(), purge_after = now() \
         WHERE id IN (SELECT unnest(table_ids) FROM sample_installs)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let s = state(&db.store, (org, a), ME).await?;
    assert_eq!(at(&s, StepName::DataConnected), None, "no live table");
    Ok(())
}

#[tokio::test]
async fn another_workspaces_records_are_invisible() -> TestResult {
    let db = TestDb::new().await?;
    let (org, a, b) = organization(&db.store).await?;
    record(&db.store, (org, b), ME, "mcp_token.issue", "allowed", None).await?;
    record(
        &db.store,
        (org, b),
        ME,
        "mcp_statement.run",
        "allowed",
        Some("finished"),
    )
    .await?;
    let s = state(&db.store, (org, a), ME).await?;
    assert_eq!(at(&s, StepName::McpConnected), None);
    assert_eq!(at(&s, StepName::FirstQuery), None);
    let s = state(&db.store, (org, b), ME).await?;
    assert!(at(&s, StepName::McpConnected).is_some());
    assert!(at(&s, StepName::FirstQuery).is_some());

    // Another organization's workspace sees neither this organization's row nor its records.
    let (other_org, c, _) = organization(&db.store).await?;
    let s = state(&db.store, (other_org, c), ME).await?;
    assert_eq!(at(&s, StepName::McpConnected), None);
    assert!(at(&s, StepName::Organization).is_some(), "its own row");
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE organizations SET deleted_at = now() WHERE id = $1")
        .bind(other_org)
        .execute(&mut admin)
        .await?;
    let s = state(&db.store, (other_org, c), ME).await?;
    assert_eq!(
        at(&s, StepName::Organization),
        None,
        "a deleted organization"
    );
    Ok(())
}

#[tokio::test]
async fn an_organization_transaction_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _, _) = organization(&db.store).await?;
    let mut tx = db.store.organization(org).await?;
    let refused = onboarding_state(&mut tx, ME).await;
    assert!(
        matches!(&refused, Err(StoreError::Refused(m)) if m.contains("workspace transaction")),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn setup_is_done_only_once_the_installs_organization_row_exists() -> TestResult {
    let db = TestDb::new().await?;
    assert!(!setup_done(&db.store).await?, "a fresh install");
    // `init` names the organization before the setup page is submitted: still pending.
    let org = Uuid::new_v4();
    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, org, None, None).await?;
    tx.commit().await?;
    assert!(!setup_done(&db.store).await?, "init alone");
    // Another organization's row is not this install's.
    organization(&db.store).await?;
    assert!(!setup_done(&db.store).await?, "another organization");
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'mine', 'mine')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(setup_done(&db.store).await?, "the redeem made the row");
    let mut tx = db.store.organization(org).await?;
    sqlx::query("UPDATE organizations SET deleted_at = now() WHERE id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert!(!setup_done(&db.store).await?, "a deleted organization");
    Ok(())
}
