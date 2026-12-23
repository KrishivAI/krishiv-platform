// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Webhooks and feature flags.

use krishiv_platform_types::{PlatformId as _, WebhookId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Run, TestResult, leaves_its_records, stale, to, with};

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
        flag(run, ravi).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 7] = [
    "create_webhook",
    "delete_flag",
    "delete_flag_rule",
    "delete_webhook",
    "set_flag_rule",
    "update_flag",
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
