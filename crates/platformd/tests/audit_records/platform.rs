// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Webhooks, feature flags and backups.

use krishiv_platform_store::roles::Role;
use krishiv_platform_types::{PlatformId as _, WebhookId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Call, Run, TestResult, leaves_its_records, stale, to, with};

pub(crate) const AREA: Area = Area {
    name: "platform",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        let (ravi, _) = run.w.ravi().await?;
        webhook(run, ravi).await?;
        lineage_export(run).await?;
        flag(run, ravi).await?;
        backups(run).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 11] = [
    "create_backup",
    "create_webhook",
    "delete_flag",
    "delete_flag_rule",
    "delete_webhook",
    "set_flag_rule",
    "test_lineage_export",
    "update_backup_schedule",
    "update_flag",
    "update_lineage_export",
    "update_webhook",
];

/// No allowed call here, and why.
const WITHOUT_ALLOWED: [&str; 4] = [
    // `503` until the install has a secrets store; `platformd`'s `webhook_routes` tests make one over a double.
    "create_webhook",
    // The build declares no flag, so the three flag writes answer `404`; `flag_routes` tests them over its own.
    "delete_flag_rule",
    "set_flag_rule",
    "update_flag",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 3] = [
    // As under `WITHOUT_ALLOWED`: no declared flag.
    "delete_flag_rule",
    "set_flag_rule",
    // As under `WITHOUT_ALLOWED`: no declared flag.
    "update_flag",
];

/// A webhook, put in as the create would: the server here has no secrets store to make its secret.
async fn webhook(run: &mut Run<'_>, ravi: Uuid) -> TestResult {
    let webhook = Uuid::now_v7();
    let mut tx = run.w.db.store.workspace(run.w.org, run.w.ws).await?;
    sqlx::query(
        "INSERT INTO webhook_endpoints \
             (org_id, workspace_id, id, name, name_key, url, event_types, secret_ref, position, owner_id) \
         VALUES ($1, $2, $3, 'hook', 'hook', 'https://hooks.example.com/', '{a.b}', 'none', 0, $4)",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(webhook)
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let webhook = WebhookId::from_uuid(webhook).to_string();
    run.fails(
        "create_webhook",
        with(
            "",
            json!({"name": "other", "url": "http://hooks.example.com/", "events": ["a.b"]}),
        ),
    )
    .await?;
    run.made("update_webhook", with(&webhook, json!({"state": "paused"})))
        .await?;
    run.fails(
        "update_webhook",
        stale(&webhook, json!({"state": "active"})),
    )
    .await?;
    run.fails("delete_webhook", stale(&webhook, Value::Null))
        .await?;
    run.made("delete_webhook", to(&webhook)).await?;
    Ok(())
}

/// The lineage export: its setting, and a test of an address that no request may reach.
async fn lineage_export(run: &mut Run<'_>) -> TestResult {
    let setting = |namespace: &str| json!({"enabled": false, "namespace": namespace, "include_sql": false, "include_personal": false});
    run.fails("test_lineage_export", Call::default()).await?;
    run.made("update_lineage_export", with("", setting("krishiv://one")))
        .await?;
    run.fails("update_lineage_export", stale("", setting("krishiv://two")))
        .await?;
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query("UPDATE lineage_exports SET url = 'https://127.0.0.1:1/'")
        .execute(&mut admin)
        .await?;
    // Recorded before it is sent, whatever the receiver does.
    run.made("test_lineage_export", Call::default()).await?;
    Ok(())
}

/// A flag an earlier release declared.
async fn flag(run: &mut Run<'_>, ravi: Uuid) -> TestResult {
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query("INSERT INTO flags (org_id, key, owner_id) VALUES ($1, 'old.flag', $2)")
        .bind(run.w.org)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    run.fails("delete_flag", stale("old.flag", Value::Null))
        .await?;
    run.made("delete_flag", to("old.flag")).await?;
    Ok(())
}

/// The schedule of the backups, and a backup asked for before and after the host is ready for one.
async fn backups(run: &mut Run<'_>) -> TestResult {
    let nightly = || json!({"enabled": false, "cron": "0 2 * * *", "timezone": "UTC", "keep": 7, "target": "nas"});
    let as_read = Call {
        extra: "If-Match: \"1\"\r\n",
        ..with("", nightly())
    };
    run.made("update_backup_schedule", as_read).await?;
    run.fails("update_backup_schedule", stale("", nightly()))
        .await?;
    run.fails("create_backup", Call::default()).await?;
    // As the host's `backup init` and the running worker leave the database.
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query("INSERT INTO install_settings (key, value) VALUES ($1, 'f')")
        .bind(platformd::backup::db::KEYS_FINGERPRINT_KEY)
        .execute(&mut admin)
        .await?;
    let mut worker =
        platformd::backup::db::Ledger::connect(&run.w.db.options(Role::CrossOrg)).await?;
    assert!(worker.lock().await?);
    run.made("create_backup", Call::default()).await?;
    drop(worker);
    Ok(())
}
