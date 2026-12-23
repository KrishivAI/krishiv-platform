// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `analytics.events` switch against a real database (FA-1 E1): off unless the organization set it `on`.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_api::analytics_switch::{ANALYTICS_EVENTS, AnalyticsSwitch};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn organization(db: &TestDb) -> Result<Uuid, Box<dyn Error>> {
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(org.to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(org)
}

/// Writes the setting as the settings route does: the value is JSON text.
async fn set(db: &TestDb, org: Uuid, value: &str) -> TestResult {
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (org_id, key) DO UPDATE SET value = excluded.value",
    )
    .bind(org)
    .bind(ANALYTICS_EVENTS)
    .bind(value)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn off_unless_the_organization_set_it_on() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let other = organization(&db).await?;
    let switch = AnalyticsSwitch::new(db.store.clone(), Duration::ZERO);
    assert!(!switch.on(org).await, "unset is off");
    set(&db, org, "\"on\"").await?;
    assert!(switch.on(org).await);
    assert!(
        !switch.on(other).await,
        "another organization's setting does not count"
    );
    for value in ["\"off\"", "\"ON\"", "true", "not json"] {
        set(&db, org, value).await?;
        assert!(!switch.on(org).await, "{value} is off");
    }
    Ok(())
}

#[tokio::test]
async fn an_answer_is_held_for_its_time_and_a_failed_read_is_not() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let switch = AnalyticsSwitch::new(db.store.clone(), Duration::from_secs(3600));
    set(&db, org, "not json").await?;
    assert!(!switch.on(org).await, "a read that fails is off");
    set(&db, org, "\"on\"").await?;
    assert!(switch.on(org).await, "the failure was not held");
    set(&db, org, "\"off\"").await?;
    assert!(switch.on(org).await, "the answer is held");
    Ok(())
}
