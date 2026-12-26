// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The daily audit digests on the test Postgres: which organizations and holders get one, what it covers, the chain
//! from day to day, and the route that reads a day.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_records::audit::{AuditTrail, audit_entries, mount_audit};
use krishiv_platform_records::digests::{AuditDigests, COLUMNS};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::records::audit::{AuditRecord, Outcome, RecordTable, write_record};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, WorkspaceId};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// An organization with one workspace, on `plan`, with one record in each trail.
async fn organization(db: &TestDb, plan: &str, name: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key, plan) VALUES ($1, $2, $2, $3)")
        .bind(org)
        .bind(name)
        .bind(plan)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', $1) ON CONFLICT DO NOTHING",
    )
    .bind(name)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for table in [RecordTable::Workspace, RecordTable::Organization] {
        let record = AuditRecord::new(Uuid::new_v4(), table, "workspace.rename", Outcome::Allowed);
        write_record(&mut tx, &record).await?;
    }
    tx.commit().await?;
    Ok((org, ws))
}

/// Runs the job at `now` until it is done, as the housekeeping loop does.
async fn run(db: &TestDb, now: Timestamp) -> TestResult {
    let job = AuditDigests::new(db.store.clone());
    job.begin();
    for _ in 0..100 {
        let mut tx = db.store.cross_organization().await?;
        let step = job.run(&mut tx, now).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(());
        }
    }
    Err("the job does not end".into())
}

/// `(holder, day, rows, digest, previous)`, by day and holder.
type Row = (String, String, i64, Vec<u8>, Option<Vec<u8>>);

async fn digests(db: &TestDb, org: Uuid) -> Result<Vec<Row>, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let rows = sqlx::query_as(
        "SELECT holder, day::text, row_count, sha256, previous_sha256 FROM audit_digests \
         WHERE org_id = $1 ORDER BY day, holder",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

/// Two o'clock of the UTC day `days` after today.
fn two_o_clock(days: i64) -> Result<Timestamp, Box<dyn Error>> {
    let today = Timestamp::now().to_zoned(TimeZone::UTC).start_of_day()?;
    Ok(today
        .timestamp()
        .checked_add(SignedDuration::from_hours(24 * days + 2))?)
}

#[tokio::test]
async fn a_cloud_organization_gets_a_chain_of_digests_and_an_open_one_none() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = organization(&db, "pro", "cloud").await?;
    let (open, _) = organization(&db, "open", "open").await?;

    run(&db, two_o_clock(1)?).await?;
    let first = digests(&db, org).await?;
    let [workspace, root] = first.as_slice() else {
        return Err(format!("{first:?}").into());
    };
    let (workspace, root) = if workspace.0 == "org" {
        (root, workspace)
    } else {
        (workspace, root)
    };
    assert_eq!(workspace.0, ws.to_string());
    assert_eq!((workspace.2, root.2), (1, 1));
    assert_eq!((&workspace.4, &root.4), (&None, &None));
    assert_eq!(digests(&db, open).await?, []);

    // A second run of the same day writes nothing.
    run(&db, two_o_clock(1)?).await?;
    assert_eq!(digests(&db, org).await?, first);

    // Two days without records: each is digested, and the organization's digest covers the workspace's and the day
    // before.
    run(&db, two_o_clock(3)?).await?;
    let all = digests(&db, org).await?;
    assert_eq!(all.len(), 6);
    let empty = Sha256::digest([]).to_vec();
    let mut previous = root.3.clone();
    for day in all[2..].chunks(2) {
        let (workspace, root): (Vec<&Row>, Vec<&Row>) = day.iter().partition(|r| r.0 != "org");
        let ([workspace], [root]) = (workspace.as_slice(), root.as_slice()) else {
            return Err(format!("{day:?}").into());
        };
        assert_eq!((workspace.2, &workspace.3), (0, &empty));
        assert_eq!((root.2, &root.4), (0, &Some(previous.clone())));
        let chained = [workspace.3.as_slice(), &previous].concat();
        assert_eq!(root.3, Sha256::digest(chained).to_vec());
        previous = root.3.clone();
    }
    Ok(())
}

#[tokio::test]
async fn an_organization_that_fails_holds_no_other_back() -> TestResult {
    let db = TestDb::new().await?;
    let (a, _) = organization(&db, "pro", "one").await?;
    let (b, _) = organization(&db, "pro", "two").await?;
    let (bad, good) = (a.min(b), a.max(b));
    // The last day a date can name: the job cannot name the one after it.
    let mut tx = db.store.organization(bad).await?;
    sqlx::query(
        "INSERT INTO audit_digests (org_id, holder, day, row_count, sha256) \
         VALUES ($1, 'org', '9999-12-31', 0, $2)",
    )
    .bind(bad)
    .bind(Sha256::digest([]).to_vec())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let Err(failed) = run(&db, two_o_clock(1)?).await else {
        return Err("the run does not report the failed organization".into());
    };
    assert!(failed.to_string().contains(&bad.to_string()), "{failed}");
    assert_eq!(digests(&db, good).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_line_has_every_column_of_a_record_but_its_position() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.organization(Uuid::new_v4()).await?;
    for (table, more) in [
        ("audit_records", &["workspace_id"][..]),
        ("org_audit_records", &[][..]),
    ] {
        let columns: BTreeSet<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_name = $1 AND column_name NOT IN ('insert_order', 'position', 'positioned_at')",
        )
        .bind(table)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
        let lines: BTreeSet<String> = COLUMNS
            .iter()
            .chain(more)
            .map(|c| (*c).to_owned())
            .collect();
        assert_eq!(lines, columns, "{table}");
    }
    Ok(())
}

fn app(db: &TestDb, org: Uuid) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(audit_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        }));
    let trail = AuditTrail::new(db.store.clone(), Arc::new(Allow));
    Ok(mount_audit(router, &trail)?.finish((), FrameConfig::default())?)
}

async fn get(app: &Router, day: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder()
        .uri(format!("/api/v1/org/audit/digests/{day}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body)?))
}

#[tokio::test]
async fn a_day_is_read_by_its_organization_only() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = organization(&db, "pro", "cloud").await?;
    let (other, _) = organization(&db, "open", "open").await?;
    run(&db, two_o_clock(1)?).await?;
    let day = two_o_clock(0)?.to_zoned(TimeZone::UTC).date().to_string();

    let (status, body) = get(&app(&db, org)?, &day).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["day"], json!(day));
    assert_eq!(body["organization"]["row_count"], 1);
    assert_eq!(body["previous_sha256"], Value::Null);
    assert_eq!(
        body["workspaces"][0]["workspace_id"],
        json!(WorkspaceId::from_uuid(ws).to_string())
    );
    assert_eq!(
        body["workspaces"][0]["sha256"].as_str().map(str::len),
        Some(64)
    );

    assert_eq!(get(&app(&db, other)?, &day).await?.0, StatusCode::NOT_FOUND);
    assert_eq!(
        get(&app(&db, org)?, "2020-01-01").await?.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&app(&db, org)?, "today").await?.0,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}
