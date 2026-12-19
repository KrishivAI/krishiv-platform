// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Feature flags' rows (FA-1): a write against a stale version changes nothing, a workspace's rule wins over the
//! organization's until it expires, an archived flag is at its declared default, and one organization sees
//! nothing of another's.

use std::error::Error;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::flags::{self, FlagChange};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::flags::{Flag, FlagKind, FlagValue};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const EDITOR: Flag = Flag {
    key: "console.new_editor",
    description: "The new editor.",
    kind: FlagKind::Bool { default: false },
    client_visible: true,
};
const ON: FlagValue = FlagValue::Bool(true);
const OFF: FlagValue = FlagValue::Bool(false);

async fn organization(db: &TestDb, name: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, $3, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

async fn value(db: &TestDb, org: Uuid, ws: Uuid, now: Timestamp) -> Result<FlagValue, StoreError> {
    let mut tx = db.store.workspace(org, ws).await?;
    let mut all = flags::evaluate(&mut tx, &[EDITOR], ws, now).await?;
    tx.commit().await?;
    all.remove(EDITOR.key)
        .ok_or_else(|| StoreError::Refused("no such flag".to_owned()))
}

#[tokio::test]
async fn a_write_names_the_version_it_saw() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = organization(&db, "a").await?;
    let by = Uuid::new_v4();
    let on = FlagChange {
        default_value: Some(ON),
        ..FlagChange::default()
    };
    let mut tx = db.store.organization(org).await?;
    assert_eq!(
        flags::change(&mut tx, org, &EDITOR, &on, by, 0).await?,
        Some(1)
    );
    assert_eq!(
        flags::change(&mut tx, org, &EDITOR, &on, by, 0).await?,
        None
    );
    assert_eq!(
        flags::change(&mut tx, org, &EDITOR, &on, by, 1).await?,
        Some(2)
    );

    let first = flags::set_rule(&mut tx, org, &EDITOR, Some(ws), &OFF, None, by, 0).await?;
    assert_eq!(first, Some(1));
    let again = flags::set_rule(&mut tx, org, &EDITOR, Some(ws), &ON, None, by, 0).await?;
    assert_eq!(again, None);
    let moved = flags::set_rule(&mut tx, org, &EDITOR, Some(ws), &ON, None, by, 1).await?;
    assert_eq!(moved, Some(2));
    assert!(!flags::remove_rule(&mut tx, org, EDITOR.key, Some(ws), 1).await?);
    assert!(flags::remove_rule(&mut tx, org, EDITOR.key, Some(ws), 2).await?);
    assert!(flags::rules(&mut tx, Some(EDITOR.key)).await?.is_empty());

    let wrong = FlagValue::Variant("yes".to_owned());
    let refused = flags::set_rule(&mut tx, org, &EDITOR, None, &wrong, None, by, 0).await;
    assert!(matches!(refused, Err(StoreError::Refused(_))));
    Ok(())
}

#[tokio::test]
async fn the_workspace_rule_wins_until_it_expires() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = organization(&db, "a").await?;
    let (other, other_ws) = organization(&db, "b").await?;
    let by = Uuid::new_v4();
    let now = Timestamp::now();
    let later = now + SignedDuration::from_hours(1);
    assert_eq!(value(&db, org, ws, now).await?, OFF);

    let mut tx = db.store.organization(org).await?;
    flags::set_rule(&mut tx, org, &EDITOR, None, &OFF, None, by, 0).await?;
    flags::set_rule(&mut tx, org, &EDITOR, Some(ws), &ON, Some(later), by, 0).await?;
    tx.commit().await?;
    assert_eq!(value(&db, org, ws, now).await?, ON);
    assert_eq!(value(&db, org, ws, later).await?, OFF);
    assert_eq!(value(&db, other, other_ws, now).await?, OFF);
    let mut tx = db.store.organization(other).await?;
    assert!(flags::stored(&mut tx).await?.is_empty());
    assert!(flags::rules(&mut tx, None).await?.is_empty());
    drop(tx);

    let archive = FlagChange {
        archived: Some(true),
        ..FlagChange::default()
    };
    let mut tx = db.store.organization(org).await?;
    assert_eq!(
        flags::change(&mut tx, org, &EDITOR, &archive, by, 1).await?,
        Some(2)
    );
    tx.commit().await?;
    assert_eq!(value(&db, org, ws, now).await?, OFF);
    Ok(())
}
