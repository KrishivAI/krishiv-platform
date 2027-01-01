// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The organization, its settings, identity providers, workspaces, people, teams and service principals.

use krishiv_platform_types::{PersonId, PlatformId as _};
use serde_json::{Value, json};

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "organization",
    operations: &OPERATIONS,
    without_allowed: &WITHOUT_ALLOWED,
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, async |run| {
        let home = run.w.home();
        settings(run, &home).await?;
        people(run).await?;
        last(run, &home).await
    })
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 40] = [
    "add_person",
    "add_team_member",
    "cancel_org_operation",
    "create_oidc_provider",
    "create_service_principal",
    "create_service_token",
    "create_team",
    "create_trust_rule",
    "create_workspace",
    "deactivate_person",
    "deactivate_service_principal",
    "delete_oidc_provider",
    "delete_org_mail",
    "delete_service_principal",
    "delete_service_token",
    "delete_team",
    "delete_trust_rule",
    "delete_workspace",
    "reactivate_person",
    "reactivate_service_principal",
    "reinvite_person",
    "remove_team_member",
    "reset_person_credentials",
    "reset_person_second_step",
    "restore_workspace",
    "retry_workspace",
    "revoke_person_sessions",
    "set_org_mail",
    "set_org_setting",
    "set_organization_quotas",
    "set_workspace_quota",
    "set_workspace_setting",
    "test_oidc_provider",
    "test_org_mail",
    "update_oidc_provider",
    "update_organization",
    "update_person",
    "update_service_principal",
    "update_team",
    "update_workspace",
];

/// No allowed call here: they need an operation that can be cancelled and a workspace that could not be made. The
/// tests of their crates make them.
const WITHOUT_ALLOWED: [&str; 2] = ["cancel_org_operation", "retry_workspace"];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 8] = [
    // `404` for a service principal that is not there; else only an error of ours.
    "deactivate_service_principal",
    // `404` for a token that is not the service principal's; else only an error of ours.
    "delete_service_token",
    // `404` for a rule that is not the service principal's; else only an error of ours.
    "delete_trust_rule",
    // As `deactivate_service_principal`.
    "reactivate_service_principal",
    // `404` for a principal that is no member; else only an error of ours.
    "remove_team_member",
    // `404` for a person who is not there; else only an error of ours.
    "revoke_person_sessions",
    // `404` for a provider that is not there; else only an error of ours: a check that does not pass is its answer.
    "test_oidc_provider",
    // As `test_oidc_provider`: an email that is not sent is its answer.
    "test_org_mail",
];

/// The organization, its identity providers and its workspaces.
async fn settings(run: &mut Run<'_>, home: &str) -> TestResult {
    run.made("update_organization", with("", json!({"name": "Acme Two"})))
        .await?;
    run.fails("update_organization", stale("", json!({"name": "Acme"})))
        .await?;
    run.made(
        "set_org_setting",
        with("session.idle_minutes", json!({"value": 60})),
    )
    .await?;
    run.fails(
        "set_org_setting",
        stale("session.idle_minutes", json!({"value": 30})),
    )
    .await?;
    // No request may reach this address, so the test email is not sent, and no name is looked up.
    let mail = || {
        json!({"host": "127.0.0.1", "port": 587, "encryption": "starttls",
               "from_address": "krishiv@example.com"})
    };
    run.made("set_org_mail", with("", mail())).await?;
    run.fails("set_org_mail", stale("", mail())).await?;
    run.made("test_org_mail", to("")).await?;
    run.fails("delete_org_mail", stale("", Value::Null)).await?;
    run.made("delete_org_mail", to("")).await?;
    run.made(
        "set_organization_quotas",
        with("", json!({"compute_vcpus": 64})),
    )
    .await?;
    run.fails(
        "set_organization_quotas",
        stale("", json!({"compute_vcpus": 8})),
    )
    .await?;
    // Nothing answers at a name under `.invalid`, so the test's checks do not pass.
    let idp = || {
        json!({"name": "Okta", "issuer": "https://idp.invalid", "client_id": "krishiv",
               "client_secret_ref": "env:OIDC", "owns_email_domains": false})
    };
    let provider = run.made("create_oidc_provider", with("", idp())).await?;
    let provider = text(&provider, "id")?;
    run.fails("create_oidc_provider", with("", idp())).await?;
    run.made("test_oidc_provider", to(&provider)).await?;
    run.made(
        "update_oidc_provider",
        with(&provider, json!({"name": "Okta SSO"})),
    )
    .await?;
    run.fails(
        "update_oidc_provider",
        stale(&provider, json!({"name": "Okta"})),
    )
    .await?;
    run.fails("delete_oidc_provider", stale(&provider, Value::Null))
        .await?;
    run.made("delete_oidc_provider", to(&provider)).await?;
    run.made("update_workspace", with(home, json!({"name": "first"})))
        .await?;
    run.fails("update_workspace", stale(home, json!({"name": "second"})))
        .await?;
    run.fails("retry_workspace", to(home)).await?;
    run.made(
        "set_workspace_quota",
        with("personal_storage/default", json!({"limit": 1000})),
    )
    .await?;
    run.fails(
        "set_workspace_quota",
        stale("personal_storage/default", json!({"limit": 5})),
    )
    .await?;
    run.made(
        "set_workspace_setting",
        with("schema.personal_quota_bytes", json!({"value": 1000})),
    )
    .await?;
    run.fails(
        "set_workspace_setting",
        stale("schema.personal_quota_bytes", json!({"value": 2000})),
    )
    .await?;
    Ok(())
}

/// The people, the teams and the service principals.
async fn people(run: &mut Run<'_>) -> TestResult {
    let ben = json!({"name": "Ben", "email": "ben@example.com"});
    let added = run.made("add_person", with("", ben.clone())).await?;
    let person = text(&added["person"], "id")?;
    run.fails("add_person", with("", ben.clone())).await?;
    run.made("update_person", with(&person, json!({"name": "Ben Ito"})))
        .await?;
    run.fails("update_person", stale(&person, json!({"name": "Ben"})))
        .await?;
    run.made("reinvite_person", to(&person)).await?;
    run.made("revoke_person_sessions", to(&person)).await?;
    // The caller is active already, and the last admin.
    let caller = PersonId::from_uuid(run.w.person).to_string();
    run.fails("reinvite_person", to(&caller)).await?;
    run.fails("deactivate_person", with(&caller, json!({})))
        .await?;
    run.made("deactivate_person", with(&person, json!({})))
        .await?;
    run.made("reactivate_person", to(&person)).await?;
    // Only a person who has enrolled has credentials to reset, and nobody resets their own.
    let mut tx = run.w.db.store.organization(run.w.org).await?;
    sqlx::query("UPDATE principals SET state = 'active' WHERE org_id = $1 AND email_key = 'ben@example.com'")
        .bind(run.w.org)
        .execute(&mut *tx)
        .await?;
    // A reset of the second step needs a password to keep.
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         SELECT org_id, gen_random_uuid(), id, 'password', '\\x00' FROM principals \
         WHERE org_id = $1 AND email_key = 'ben@example.com'",
    )
    .bind(run.w.org)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    run.fails("reset_person_credentials", to(&caller)).await?;
    run.fails("reset_person_second_step", to(&caller)).await?;
    run.made("reset_person_second_step", to(&person)).await?;
    run.made("reset_person_credentials", to(&person)).await?;
    run.made("deactivate_person", with(&person, json!({})))
        .await?;
    // Another person has the address now.
    run.made("add_person", with("", ben)).await?;
    run.fails("reactivate_person", to(&person)).await?;

    let made = run
        .made("create_service_principal", with("", json!({"name": "ci"})))
        .await?;
    let robot = text(&made, "id")?;
    run.fails("create_service_principal", with("", json!({"name": ""})))
        .await?;
    run.made(
        "update_service_principal",
        with(&robot, json!({"name": "deploys"})),
    )
    .await?;
    run.fails(
        "update_service_principal",
        stale(&robot, json!({"name": "ci"})),
    )
    .await?;
    let made = run
        .made(
            "create_service_token",
            with(&robot, json!({"name": "ci", "scope": "read"})),
        )
        .await?;
    let late = json!({"name": "late", "scope": "read", "expires_at": "2001-01-01T00:00:00Z"});
    run.fails("create_service_token", with(&robot, late))
        .await?;
    let of_robot = format!("{robot}/{}", text(&made["token"], "id")?);
    run.made("delete_service_token", to(&of_robot)).await?;
    let github = json!({
        "provider": "github",
        "claims": {"repository_id": "1", "repository_owner_id": "2", "ref": "refs/heads/main"},
        "scope": "run",
    });
    let made = run
        .made("create_trust_rule", with(&robot, github.clone()))
        .await?;
    let mut endless = github;
    endless["expires_at"] = json!("2001-01-01T00:00:00Z");
    run.fails("create_trust_rule", with(&robot, endless))
        .await?;
    let rule = format!("{robot}/{}", text(&made["rule"], "id")?);
    run.made("delete_trust_rule", to(&rule)).await?;

    let made = run
        .made("create_team", with("", json!({"name": "Data"})))
        .await?;
    let team = text(&made, "id")?;
    run.fails("create_team", with("", json!({"name": "data"})))
        .await?;
    run.made("update_team", with(&team, json!({"name": "Data-people"})))
        .await?;
    run.fails("update_team", stale(&team, json!({"name": "Data"})))
        .await?;
    let member = json!({"principal": robot});
    run.made("add_team_member", with(&team, member.clone()))
        .await?;
    run.fails("add_team_member", with(&team, member)).await?;
    run.made("remove_team_member", to(&format!("{team}/{robot}")))
        .await?;
    run.fails("delete_team", stale(&team, Value::Null)).await?;
    run.made("delete_team", to(&team)).await?;

    run.made("deactivate_service_principal", to(&robot)).await?;
    run.made("reactivate_service_principal", to(&robot)).await?;
    run.fails("delete_service_principal", stale(&robot, Value::Null))
        .await?;
    run.made("delete_service_principal", to(&robot)).await?;
    Ok(())
}

/// The end of a workspace and its return. After the calls in it: a deleted workspace takes no other call.
async fn last(run: &mut Run<'_>, home: &str) -> TestResult {
    run.fails("delete_workspace", stale(home, Value::Null))
        .await?;
    run.made("delete_workspace", to(home)).await?;
    run.made("restore_workspace", to(home)).await?;
    // The open build holds one workspace: another is made only while none is live.
    run.made("delete_workspace", to(home)).await?;
    let making = run
        .made("create_workspace", with("", json!({"name": "sales"})))
        .await?;
    // The making of a workspace cannot be cancelled.
    run.fails("cancel_org_operation", to(&text(&making, "id")?))
        .await?;
    run.fails("create_workspace", with("", json!({"name": "Sales"})))
        .await?;
    // The old one cannot come back beside it.
    run.fails_with(409, "restore_workspace", to(home)).await?;
    Ok(())
}
