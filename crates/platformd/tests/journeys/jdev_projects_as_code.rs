// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J-DEV: a developer keeps a project as code and deploys it: init, dev, test, plan, deploy, rollback, then the same on a branch. The branch steps wait for CR-2. Checkpoint: Sat 01-16.
//! The numbered steps are the command line's. The test without a number runs what those commands will call that
//! `platformd serve` answers today: the upload of a bundle, a plan of it and the reads of the target and its
//! deployments. No route deploys yet, so there is no deployment to read, and no module brings a kind of object, so
//! the plan declares no resource.

use axum::http::{Method, StatusCode};
use krishiv_platform_projects::bundles::hash;
use krishiv_platform_projects::reads::version_text;
use serde_json::json;

use super::common::{Install, Step, pending};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_uploaded_project_is_planned_and_read_back() -> Step {
    let install = Install::start().await?;
    let projects = format!("/api/v1/w/{}/projects", install.ws);
    let sales = format!("{projects}/sales");
    let bundle = b"the tar of a project";
    let version = version_text(&hash(bundle));
    install
        .put_bytes(
            &install.admin,
            // `:` in a path's last segment starts an action, so a client sends it encoded.
            &format!("{sales}/bundles/{}", version.replace(':', "%3A")),
            "application/x-tar",
            bundle,
        )
        .await?
        .expect(StatusCode::NO_CONTENT)?;

    let target = format!("{sales}/targets/prod");
    let plan = install
        .admin(
            Method::POST,
            &format!("{target}/deployments:plan"),
            Some(&json!({ "bundle": version, "params": {}, "resources": [] })),
        )
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(plan["version"], version);
    assert_eq!(plan["base"], json!(null));
    assert_eq!(plan["changes"], json!([]));

    let listed = install
        .admin(Method::GET, &projects, None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(listed["items"][0]["project"], "sales", "{listed}");
    assert_eq!(listed["items"][0]["target"], "prod", "{listed}");
    let read = install
        .admin(Method::GET, &target, None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(read["current"], json!(null), "{read}");
    let deployments = install
        .admin(Method::GET, &format!("{target}/deployments"), None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(deployments["items"], json!([]), "{deployments}");
    install.stop().await
}

#[test]
#[ignore = "cli"]
fn s01_init_writes_a_project() -> Step {
    pending(
        "cli",
        "`krishiv init` writes a project with krishiv.yaml and a sample test",
    )
}

#[test]
#[ignore = "cli"]
fn s02_dev_runs_the_project_locally() -> Step {
    pending(
        "cli",
        "`krishiv dev` runs the project against a local engine and answers its sample query",
    )
}

#[test]
#[ignore = "cli"]
fn s03_test_passes_and_fails_as_it_should() -> Step {
    pending(
        "cli",
        "`krishiv test` passes the sample test and fails a broken one with the failing statement named",
    )
}

#[test]
#[ignore = "cli"]
fn s04_plan_lists_what_deploy_would_create() -> Step {
    pending(
        "cli",
        "`krishiv plan -t <target>` against an empty target lists every object it would create",
    )
}

#[test]
#[ignore = "cli, JB-1"]
fn s05_deploy_creates_the_job() -> Step {
    pending(
        "cli, JB-1",
        "`krishiv deploy -t <target>` creates the project's job; the job exists in the API",
    )
}

#[test]
#[ignore = "cli, DB-1"]
fn s06_deploy_creates_the_dashboard() -> Step {
    pending(
        "cli, DB-1",
        "the same deploy creates the dashboard declared in krishiv.yaml",
    )
}

#[test]
#[ignore = "cli"]
fn s07_a_second_plan_is_empty() -> Step {
    pending("cli", "a second plan shows no change")
}

#[test]
#[ignore = "JP-1"]
fn s08_the_console_shows_the_deployed_jobs_run() -> Step {
    pending(
        "JP-1",
        "the console's run view shows the deployed job's run",
    )
}

#[test]
#[ignore = "cli"]
fn s09_rollback_restores_the_previous_deploy() -> Step {
    pending(
        "cli",
        "after a change and a deploy, `krishiv rollback` restores the previous definition",
    )
}

#[test]
#[ignore = "cli branches"]
fn s10_dev_and_test_run_on_a_branch() -> Step {
    pending(
        "cli branches",
        "`krishiv dev` and `krishiv test` on a branch change nothing in main and the branch is deleted after",
    )
}
