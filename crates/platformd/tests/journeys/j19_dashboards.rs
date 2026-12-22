// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J19 Dashboards: dashboards as code and in the console, with history and an alert. Checkpoint: Sat 01-16.

use axum::http::{Method, StatusCode, header};
use serde_json::json;

use super::common::{Install, Step, pending};

/// Makes a dashboard titled "Sales" and retitles it "Revenue"; answers its path.
async fn edited(install: &Install) -> Result<String, Box<dyn std::error::Error>> {
    let all = format!("/api/v1/w/{}/dashboards", install.ws);
    let made = install
        .admin(
            Method::POST,
            &all,
            Some(&json!({
                "name": "sales",
                "document": { "version": 1, "title": "Sales", "panels": [] }
            })),
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let id = made["id"].as_str().ok_or("a dashboard id")?;
    let one = format!("{all}/{id}");
    let read = install.admin(Method::GET, &one, None).await?;
    let tag = read
        .headers
        .get(header::ETAG)
        .ok_or("an entity tag")?
        .to_str()?
        .to_owned();
    install.age_history().await?;
    install
        .call(
            &install.admin,
            Method::PATCH,
            &one,
            Some(&json!({ "document": { "version": 1, "title": "Revenue", "panels": [] } })),
            Some(&tag),
        )
        .await?
        .expect(StatusCode::OK)?;
    Ok(one)
}

#[test]
#[ignore = "DB-1"]
fn s01_a_dashboard_as_code_is_created() -> Step {
    pending(
        "DB-1",
        "a dashboard declared in krishiv.yaml is created by a deploy and listed",
    )
}

#[test]
#[ignore = "DB-2"]
fn s02_the_dashboard_renders_its_panels() -> Step {
    pending(
        "DB-2",
        "the dashboard renders its panels from their queries",
    )
}

#[test]
#[ignore = "DB-2"]
fn s03_a_variable_changes_the_panels() -> Step {
    pending(
        "DB-2",
        "a time range and a variable change every panel that uses them",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s04_an_edit_makes_a_version() -> Step {
    let install = Install::start().await?;
    let dashboard = edited(&install).await?;
    let list = install
        .admin(Method::GET, &format!("{dashboard}/versions"), None)
        .await?
        .expect(StatusCode::OK)?;
    let versions = list["items"].as_array().ok_or("a list of versions")?;
    assert_eq!(versions.len(), 2, "{list}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s05_the_diff_shows_the_change() -> Step {
    let install = Install::start().await?;
    let dashboard = edited(&install).await?;
    let diff = install
        .admin(Method::GET, &format!("{dashboard}/diff?from=1&to=2"), None)
        .await?
        .expect(StatusCode::OK)?;
    let text = diff.to_string();
    assert!(text.contains("Sales") && text.contains("Revenue"), "{text}");
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s06_restore_brings_the_old_version_back() -> Step {
    let install = Install::start().await?;
    let dashboard = edited(&install).await?;
    let restored = install
        .admin(
            Method::POST,
            &format!("{dashboard}:restore"),
            Some(&json!({ "number": 1 })),
        )
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(restored["document"]["title"], "Sales", "{restored}");
    let list = install
        .admin(Method::GET, &format!("{dashboard}/versions"), None)
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(3), "{list}");
    install.stop().await
}

#[test]
#[ignore = "DB-1"]
fn s07_an_alert_fires() -> Step {
    pending(
        "DB-1",
        "an alert on a query result fires when the result crosses its line",
    )
}

#[test]
#[ignore = "JB-2: notification channels"]
fn s08_the_alert_posts_to_its_webhook() -> Step {
    pending("JB-2", "the fired alert posts to its webhook")
}

#[test]
#[ignore = "DB-2"]
fn s09_history_is_on_every_editable_object() -> Step {
    pending(
        "DB-2",
        "the History panel is on a dashboard, a query and an alert",
    )
}

#[test]
#[ignore = "DB-1"]
fn s10_grafana_reads_through_flight_sql() -> Step {
    pending(
        "DB-1",
        "Grafana reads the platform through its Flight SQL data source",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s11_no_access_is_not_found() -> Step {
    let install = Install::start().await?;
    let dashboard = edited(&install).await?;
    let (_, stranger) = install.service_principal("stranger").await?;
    install
        .call(&stranger, Method::GET, &dashboard, None, None)
        .await?
        .expect(StatusCode::NOT_FOUND)?;
    install.stop().await
}
