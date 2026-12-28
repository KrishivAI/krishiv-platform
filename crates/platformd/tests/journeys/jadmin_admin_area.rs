// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J-ADMIN Admin area: an organization admin lands on Admin > Overview, invites a person, adds a team and turns a flag on for one workspace; a non-admin gets not found on /org. Checkpoint: Sat 01-23.

use axum::http::{Method, StatusCode, header};
use serde_json::{Value, json};

use super::common::{Install, Step, pending};

#[test]
#[ignore = "A3"]
fn s01_the_overview_answers_for_an_admin() -> Step {
    pending(
        "A3",
        "GET /api/v1/org/overview answers for an admin with the install's counts",
    )
}

#[test]
#[ignore = "A2"]
fn s02_an_admin_lands_on_the_overview() -> Step {
    pending("A2", "an admin lands on Admin > Overview from the menu")
}

#[test]
#[ignore = "A2"]
fn s03_the_entry_is_absent_for_a_person() -> Step {
    pending("A2", "the Admin entry is absent for a non-admin")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "A2: the console half; the API half runs"]
async fn s04_a_person_at_org_gets_not_found() -> Step {
    let install = Install::start().await?;
    let (_, plain) = install.service_principal("plain").await?;
    install
        .call(&plain, Method::GET, "/api/v1/org/people", None, None)
        .await?
        // The API refuses; "not found" is what the console's `/org` page shows.
        .expect(StatusCode::FORBIDDEN)?;
    install.stop().await
}

/// The request the People page sends for one line of "Add people". The page itself, with the link it shows once, is
/// `ui/apps/console/tests/people.spec.ts`, against stubbed answers.
async fn invite_bo(install: &Install) -> Result<String, Box<dyn std::error::Error>> {
    let made = install
        .console(
            Method::POST,
            "/api/v1/org/people",
            Some(&json!({ "name": "Bo Lee", "email": "bo@example.com" })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let link = made["invitation"]["url"].as_str().ok_or("a link")?;
    assert!(!link.is_empty(), "the invitation link is empty");
    Ok(made["person"]["id"].as_str().ok_or("a person id")?.into())
}

/// The item of a list answer with this `id`.
fn item<'a>(list: &'a Value, id: &str) -> Option<&'a Value> {
    list["items"].as_array()?.iter().find(|i| i["id"] == id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s05_an_admin_invites_a_person() -> Step {
    let install = Install::start().await?;
    let bo = invite_bo(&install).await?;
    let people = install
        .admin(Method::GET, "/api/v1/org/people", None)
        .await?
        .expect(StatusCode::OK)?;
    let listed = item(&people, &bo).ok_or("the invited person is listed")?;
    assert_eq!(listed["email"], "bo@example.com", "{listed}");
    assert_eq!(listed["state"], "pending", "{listed}");
    install.stop().await
}

/// The Teams page's half is `ui/apps/console/tests/teams.spec.ts`, against stubbed answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s06_an_admin_adds_a_team() -> Step {
    let install = Install::start().await?;
    let bo = invite_bo(&install).await?;
    let team = install
        .console(
            Method::POST,
            "/api/v1/org/teams",
            Some(&json!({ "name": "analysts" })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let members = format!(
        "/api/v1/org/teams/{}/members",
        team["id"].as_str().ok_or("a team id")?
    );
    install
        .console(
            Method::POST,
            &members,
            Some(&json!({ "principal": bo })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let listed = install
        .admin(Method::GET, &members, None)
        .await?
        .expect(StatusCode::OK)?;
    assert!(item(&listed, &bo).is_some(), "{listed}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "A4: the console half; the API half runs"]
async fn s07_workspaces_and_settings_work() -> Step {
    let install = Install::start().await?;
    let made = install
        .console(
            Method::POST,
            "/api/v1/org/workspaces",
            Some(&json!({ "name": "finance" })),
            None,
        )
        .await?;
    // An install without the enterprise features holds one workspace.
    assert_eq!(made.status, StatusCode::CONFLICT, "{}", made.body);
    let list = install
        .admin(Method::GET, "/api/v1/org/workspaces", None)
        .await?
        .expect(StatusCode::OK)?;
    assert!(!list.to_string().contains("finance"), "{list}");
    let org = install.admin(Method::GET, "/api/v1/org", None).await?;
    let tag = org
        .headers
        .get(header::ETAG)
        .ok_or("an entity tag")?
        .to_str()?
        .to_owned();
    let renamed = install
        .console(
            Method::PATCH,
            "/api/v1/org",
            Some(&json!({ "name": "Acme Data" })),
            Some(&tag),
        )
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(renamed["name"], "Acme Data", "{renamed}");
    install.stop().await
}

#[test]
#[ignore = "PG-2"]
fn s08_a_flag_is_turned_on_for_one_workspace() -> Step {
    pending(
        "PG-2",
        "Admin > Feature flags turns a flag on for one workspace only",
    )
}

#[test]
#[ignore = "A3"]
fn s09_the_cli_matches_the_overview() -> Step {
    pending(
        "A3",
        "krishiv admin status prints the same counts as the overview",
    )
}

#[test]
#[ignore = "OP-1"]
fn s10_admin_actions_are_audited() -> Step {
    pending(
        "OP-1",
        "every admin action is in the audit log with its actor",
    )
}
